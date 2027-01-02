//! Process-wide TLS policy: which certificate authorities to trust
//! ([`extra_roots`]) and which protocol version to use.
//!
//! Some networks run a middlebox that resets TLS 1.3 handshakes at the connection
//! layer (`os error 10054` / "connection reset" on Windows) while allowing TLS 1.2 —
//! observed in the wild against `*.atomgit.com`. rustls (our TLS backend) negotiates
//! TLS 1.3 by default, so the login / codingplan / provider clients get RST before any
//! HTTP is exchanged. Capping those clients at TLS 1.2 gets the handshake through.
//!
//! This module is pure (no reqwest): an explicit [`MAX_ENV`] override is global,
//! while automatic fallback is scoped to first-party endpoints and is only
//! latched after a TLS-1.2 retry succeeds.

use rustls::pki_types::{pem::PemObject, CertificateDer};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Env override: `ATOMCODE_TLS_MAX=1.2` caps outbound TLS at 1.2 from process start.
/// An escape hatch for users on a TLS-1.3-hostile network (works before any request)
/// and a way to skip the first-request reset+retry the auto-fallback would otherwise do.
pub const MAX_ENV: &str = "ATOMCODE_TLS_MAX";

/// Env: a PEM file of certificate authorities to trust besides the built-in and
/// system ones. Only AtomCode reads it; `SSL_CERT_FILE` is honored too, but it
/// takes the place of the system store and other programs follow it as well.
pub const CA_BUNDLE_ENV: &str = "ATOMCODE_CA_BUNDLE";

/// How long a reading of the system store is used: reading it is slow on macOS,
/// and clients are built in bursts.
const SYSTEM_ROOTS_AGE: Duration = Duration::from_secs(10);

static SYSTEM_ROOTS: Mutex<Option<(Instant, Vec<CertificateDer<'static>>)>> = Mutex::new(None);

/// The certificate authorities a client must trust on top of the ones built into
/// reqwest. Each has been checked, so none can fail the client's build.
pub fn extra_roots() -> Vec<CertificateDer<'static>> {
    let known = SYSTEM_ROOTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .filter(|(read, _)| read.elapsed() < SYSTEM_ROOTS_AGE)
        .map(|(_, roots)| roots.clone());
    let mut roots = known.unwrap_or_else(reread_system_roots);
    roots.extend(ca_bundle().unwrap_or_default());
    roots
}

/// Read the system store now, whatever the age of the last reading: a server's
/// certificate was refused, and the missing one may just have been added.
pub fn reread_system_roots() -> Vec<CertificateDer<'static>> {
    let roots = system_roots();
    *SYSTEM_ROOTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((Instant::now(), roots.clone()));
    roots
}

/// Why the file named by [`CA_BUNDLE_ENV`] is not in use, in the user's words;
/// `None` when it is, or when there is none.
pub fn ca_bundle_problem() -> Option<String> {
    ca_bundle().err().map(|problem| problem.message())
}

/// The system store, or what `SSL_CERT_FILE` / `SSL_CERT_DIR` put in its place.
/// Windows needs no list: reqwest uses SChannel there, which asks the store itself.
fn system_roots() -> Vec<CertificateDer<'static>> {
    if cfg!(target_os = "windows") {
        return Vec::new();
    }
    let found = rustls_native_certs::load_native_certs();
    for error in &found.errors {
        tracing::warn!("system certificate not loaded: {error}");
    }
    usable(found.certs)
}

#[derive(Debug)]
enum BundleProblem {
    Unreadable(PathBuf, std::io::Error),
    NoCertificate(PathBuf),
}

impl BundleProblem {
    fn message(&self) -> String {
        use crate::i18n::{t, Msg};
        match self {
            Self::Unreadable(path, error) => t(Msg::ConfigCaBundleUnreadable {
                path: &path.display().to_string(),
                error: &error.to_string(),
            }),
            Self::NoCertificate(path) => t(Msg::ConfigCaBundleEmpty {
                path: &path.display().to_string(),
            }),
        }
        .into_owned()
    }
}

fn ca_bundle() -> Result<Vec<CertificateDer<'static>>, BundleProblem> {
    match std::env::var_os(CA_BUNDLE_ENV).filter(|path| !path.is_empty()) {
        Some(path) => read_bundle(Path::new(&path)),
        None => Ok(Vec::new()),
    }
}

fn read_bundle(path: &Path) -> Result<Vec<CertificateDer<'static>>, BundleProblem> {
    let pem = std::fs::read(path).map_err(|error| BundleProblem::Unreadable(path.into(), error))?;
    let roots = usable(CertificateDer::pem_slice_iter(&pem).filter_map(Result::ok));
    if roots.is_empty() {
        return Err(BundleProblem::NoCertificate(path.into()));
    }
    Ok(roots)
}

/// Only the certificates rustls takes as a root. Old system stores hold some it
/// does not, and reqwest gives up on the whole client at the first (issue #514).
fn usable(
    found: impl IntoIterator<Item = CertificateDer<'static>>,
) -> Vec<CertificateDer<'static>> {
    let (kept, rejected): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|cert| rustls::RootCertStore::empty().add(cert.clone()).is_ok());
    if !rejected.is_empty() {
        tracing::warn!("skipped {} unusable root certificate(s)", rejected.len());
    }
    kept
}

/// Latched once [`latch_managed_tls12`] fires; never cleared for the process lifetime
/// (a TLS-1.3-hostile path does not heal mid-session, and re-probing 1.3 on every
/// managed-service client would re-incur the reset).
static MANAGED_TLS12: AtomicBool = AtomicBool::new(false);

/// Latch a TLS 1.2 ceiling for AtomGit-managed endpoints for the rest of the
/// process. Call only after a TLS-1.2 fallback request has succeeded.
pub fn latch_managed_tls12() {
    MANAGED_TLS12.store(true, Ordering::Relaxed);
}

/// Whether the user explicitly requested a process-wide TLS 1.2 ceiling.
pub fn env_forces_tls12() -> bool {
    std::env::var(MAX_ENV)
        .ok()
        .as_deref()
        .map(value_requests_tls12)
        .unwrap_or(false)
}

/// Whether a managed endpoint has already proven that TLS 1.2 is required.
pub fn managed_tls12_latched() -> bool {
    MANAGED_TLS12.load(Ordering::Relaxed)
}

/// Whether a client for `url` should start capped at TLS 1.2.
///
/// The explicit env override is intentionally global. Automatic state applies
/// only to HTTPS endpoints owned by the managed AtomGit/CodingPlan service.
pub fn should_cap_url(url: &str) -> bool {
    env_forces_tls12() || (managed_tls12_latched() && is_managed_https_url(url))
}

/// Whether a failed request is eligible for one TLS-1.2 fallback attempt.
///
/// `warrants_fallback` is the caller's judgement that THIS failure class is one
/// a TLS-1.2 downgrade could actually cure. Two shapes qualify, both owned by
/// the caller (this fn only adds the managed-and-uncapped gate):
///   - a connection-establishment failure (`is_connect()`) — a TLS-1.3-hostile
///     middlebox resetting the handshake;
///   - a post-handshake TLS record corruption (`BadRecordMac`/`DecryptError`) —
///     the same middlebox mangling records once the connection has run a while.
///     (Note this one has no `is_connect` requirement — it lands after the
///     handshake succeeds.)
pub fn should_try_fallback(url: &str, was_capped: bool, warrants_fallback: bool) -> bool {
    warrants_fallback && !was_capped && is_managed_https_url(url)
}

/// Match only HTTPS service hosts we operate. Delegates to the deployment's
/// trusted-domain set so a self-hosted backend gets the same fallback coverage
/// the vendor domain used to get; see [`crate::endpoints::is_managed_https_url`]
/// for the label-aware matching that rejects lookalike hosts.
pub fn is_managed_https_url(raw: &str) -> bool {
    crate::endpoints::is_managed_https_url(raw)
}

/// Whether an `ATOMCODE_TLS_MAX` value asks for a TLS 1.2 ceiling. Forgiving of
/// surrounding whitespace and the common spellings (`1.2`, `TLSv1.2`, `TLS1.2`).
fn value_requests_tls12(raw: &str) -> bool {
    let v = raw.trim();
    v == "1.2" || v.eq_ignore_ascii_case("tlsv1.2") || v.eq_ignore_ascii_case("tls1.2")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BAD_CERT: &str = "-----BEGIN CERTIFICATE-----\nZm9v\n-----END CERTIFICATE-----\n";
    const GOOD_CERT: &str = include_str!("../../atomcode-capabilities/tests/fixtures/tls/ca.pem");

    fn bundle(content: &str) -> Result<usize, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corp.pem");
        std::fs::write(&path, content).unwrap();
        read_bundle(&path)
            .map(|roots| roots.len())
            .map_err(|problem| problem.message())
    }

    #[test]
    fn a_bundle_keeps_its_good_certificates_and_drops_the_bad_ones() {
        // One that rustls rejects would make reqwest refuse the whole client.
        assert_eq!(bundle(&format!("{BAD_CERT}{GOOD_CERT}")), Ok(1));
    }

    #[test]
    fn a_bundle_with_nothing_to_trust_says_which_file_and_why() {
        for content in ["", "not a certificate", BAD_CERT] {
            assert!(bundle(content).unwrap_err().contains("corp.pem"));
        }
        let missing = read_bundle(Path::new("no/such/corp.pem")).unwrap_err();
        assert!(matches!(missing, BundleProblem::Unreadable(..)));
        assert!(missing.message().contains("corp.pem"));
    }

    #[test]
    fn value_1_2_requests_the_cap() {
        assert!(value_requests_tls12("1.2"));
    }

    #[test]
    fn value_is_trimmed() {
        assert!(value_requests_tls12("  1.2 "));
    }

    #[test]
    fn common_tls_spellings_accepted() {
        assert!(value_requests_tls12("TLSv1.2"));
        assert!(value_requests_tls12("tls1.2"));
    }

    #[test]
    fn other_values_do_not_request_the_cap() {
        assert!(!value_requests_tls12("1.3"));
        assert!(!value_requests_tls12(""));
        assert!(!value_requests_tls12("1.20"));
        assert!(!value_requests_tls12("on"));
    }

    #[test]
    fn managed_hosts_are_matched_label_safely() {
        // Derived from the configured set rather than naming a vendor: a build
        // whose `HOSTED_*` values were replaced must still hold this.
        let Some(domain) = crate::endpoints::tls_fallback_domains().first() else {
            return; // nothing configured — nothing to match
        };
        assert!(is_managed_https_url(&format!("https://{domain}")));
        assert!(is_managed_https_url(&format!(
            "https://sub.{domain}/some/path"
        )));
        assert!(!is_managed_https_url(&format!("https://evil{domain}")));
        assert!(!is_managed_https_url(&format!(
            "https://{domain}.evil.example"
        )));
    }

    #[test]
    fn non_https_and_custom_hosts_are_not_managed() {
        if let Some(domain) = crate::endpoints::tls_fallback_domains().first() {
            assert!(!is_managed_https_url(&format!("http://{domain}")));
        }
        assert!(!is_managed_https_url("https://api.openai.com/v1"));
        assert!(!is_managed_https_url("not a url"));
    }

    #[test]
    fn fallback_requires_managed_uncapped_connect_failure() {
        let Some(domain) = crate::endpoints::tls_fallback_domains().first() else {
            return; // nothing configured — the gate can never open
        };
        let managed = format!("https://{domain}/v1/chat/completions");
        let managed = managed.as_str();
        assert!(should_try_fallback(managed, false, true));
        assert!(!should_try_fallback(managed, true, true));
        assert!(!should_try_fallback(managed, false, false));
        assert!(!should_try_fallback(
            "https://api.openai.com/v1/chat/completions",
            false,
            true
        ));
    }

    #[test]
    fn fallback_gate_is_independent_of_which_failure_class_warrants_it() {
        // The managed-and-uncapped gate is the same whether the trigger is a
        // connect failure or a post-handshake corruption — the caller decides
        // the class, this fn only gates on endpoint + cap. A corruption trigger
        // (warrants_fallback=true) on a managed uncapped endpoint qualifies with
        // NO is_connect involved.
        let Some(domain) = crate::endpoints::tls_fallback_domains().first() else {
            return; // nothing configured — the gate can never open
        };
        let managed = format!("https://{domain}/v1/chat/completions");
        let managed = managed.as_str();
        assert!(should_try_fallback(managed, false, true));
        // Already capped at 1.2 → nothing lower to escalate to.
        assert!(!should_try_fallback(managed, true, true));
        // Never auto-downgrade a third-party endpoint we don't operate.
        assert!(!should_try_fallback(
            "https://api.openai.com/v1/chat/completions",
            false,
            true
        ));
    }
}

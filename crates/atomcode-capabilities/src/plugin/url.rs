use anyhow::{anyhow, bail, Result};
use atomcode_i18n::product::{t, Msg};
use url::Url;

/// Accept https / http / ssh / git@host: / file scheme. Reject everything else.
pub fn validate_git_url(url: &str) -> Result<()> {
    if url.is_empty() || url != url.trim() {
        bail!(t(Msg::CapMalformedGitUrl {
            url: &url.to_string()
        }));
    }

    if is_git_ssh_shorthand(url) {
        return Ok(());
    }

    let parsed = Url::parse(url).map_err(|_| {
        anyhow!(t(Msg::CapUnsupportedMalformedGitUrl {
            url: &url.to_string()
        }))
    })?;
    match parsed.scheme() {
        "http" | "https" | "ssh" => {
            if parsed.host_str().is_none() {
                bail!(t(Msg::CapGitUrlMissingHost {
                    url: &url.to_string()
                }));
            }
            if !has_repo_path(&parsed) {
                bail!(t(Msg::CapGitUrlMissingRepositoryPath {
                    url: &url.to_string()
                }));
            }
            Ok(())
        }
        "file" => {
            if !has_repo_path(&parsed) {
                bail!(t(Msg::CapGitUrlMissingRepositoryPath {
                    url: &url.to_string()
                }));
            }
            Ok(())
        }
        scheme => Err(anyhow!(t(Msg::CapUnsupportedGitUrlScheme {
            scheme: &scheme.to_string()
        }))),
    }
}

/// The address to clone for what a person gave as a marketplace. `owner/name` is
/// a repository on GitHub, which is how plugin authors write it in their install
/// instructions; anything else has to be a full git URL.
pub(super) fn resolve_marketplace_url(given: &str) -> Result<String> {
    if is_github_shorthand(given) {
        return expand_github_repo(given);
    }
    validate_git_url(given)?;
    Ok(given.to_string())
}

/// `owner/name` and nothing that could be a path or a host: a GitHub owner has no
/// dot in it, so `./plugins`, `/tmp/repo` and `gitcode.com/repo` are refused as
/// addresses instead of fetching somebody else's repository.
fn is_github_shorthand(given: &str) -> bool {
    let Some((owner, name)) = given.split_once('/') else {
        return false;
    };
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let segment = |s: &str| !s.is_empty() && !s.starts_with('-');
    segment(owner)
        && owner.chars().all(word)
        && segment(name)
        && name.chars().all(|c| word(c) || c == '.')
        && !name.starts_with('.')
        && !name.contains("..")
}

/// Expand a `github` shorthand (`owner/name`) into the canonical clone URL.
/// Reject anything that doesn't look like a single `owner/name` segment to
/// avoid command injection or path traversal in the resulting URL.
pub(super) fn expand_github_repo(repo: &str) -> Result<String> {
    let trimmed = repo.trim().trim_end_matches(".git").trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2 || parts.iter().any(|s| s.is_empty()) {
        bail!(t(Msg::CapGithubRepoOwnerNameFormGot {
            repo: &repo.to_string()
        }));
    }
    for seg in &parts {
        if !seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            || seg.contains("..")
        {
            bail!(t(Msg::CapGithubRepoContainsDisallowedCharacters {
                repo: &repo.to_string()
            }));
        }
        // Reject leading `-`: `git clone https://github.com/-x/foo.git`
        // (or any URL whose path component begins with `-`) lets git
        // interpret the segment as a flag — CVE-2017-1000117 family.
        if seg.starts_with('-') {
            bail!(t(Msg::CapGithubRepoSegmentNotStart {
                repo: &repo.to_string()
            }));
        }
    }
    Ok(format!("https://github.com/{}/{}.git", parts[0], parts[1]))
}

fn is_git_ssh_shorthand(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("git@") else {
        return false;
    };
    let Some((host, path)) = rest.split_once(':') else {
        return false;
    };
    !host.is_empty() && !host.contains('/') && !path.trim_matches('/').is_empty()
}

fn has_repo_path(url: &Url) -> bool {
    let path = url.path().trim_matches('/');
    !path.is_empty()
}

fn strip_git_suffix_once(url: &str) -> &str {
    url.strip_suffix(".git").unwrap_or(url)
}

fn normalize_name_source(url: &str) -> &str {
    strip_git_suffix_once(url.trim_end_matches('/'))
}

fn last_path_segment(url: &str) -> Option<&str> {
    url.rsplit(['/', ':']).next().filter(|s| !s.is_empty())
}

/// Extract the last path segment from a git URL, stripping `.git` suffix.
/// Examples:
///   https://gitcode.com/u/foo.git → foo
///   git@github.com:o/bar         → bar
///   file:///C:/Users/u/bar       → bar   (Windows)
pub fn infer_marketplace_name_from_url(url: &str) -> Result<String> {
    // Prefer the URL parser: it handles `file:///C:/...` (Windows),
    // `file:///tmp/foo` (Unix) and standard remote URLs correctly.
    // Fall back to text-level splitting for SSH shorthand (`git@host:o/r`).
    if let Ok(parsed) = url::Url::parse(url) {
        let path = parsed.path().trim_end_matches('/');
        let last = path.rsplit('/').find(|s| !s.is_empty()).ok_or_else(|| {
            anyhow!(t(Msg::CapCannotInferNameUrl {
                url: &url.to_string()
            }))
        })?;
        return Ok(strip_git_suffix_once(last).to_string());
    }
    // SSH shorthand fallback
    let trimmed = normalize_name_source(url);
    let last = last_path_segment(trimmed).ok_or_else(|| {
        anyhow!(t(Msg::CapCannotInferNameUrl {
            url: &url.to_string()
        }))
    })?;
    Ok(last.to_string())
}

/// True when `url`'s host is an AtomCode-platform git host we may inject the
/// stored login token into. NEVER widen without thought — the token must
/// never be sent to a third-party host. ssh shorthand / malformed → false.
pub(crate) fn host_is_trusted(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    atomcode_config::endpoints::is_trusted_host(host)
}

/// `scheme://host` prefix (no path), for scoping git's per-URL
/// `http.<base>.extraHeader` so an injected credential header can't leak on a
/// cross-host redirect. None for unparseable URLs / hostless (ssh shorthand).
pub(crate) fn scheme_host_prefix(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Some(format!("{}://{}", parsed.scheme(), host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_supported_schemes() {
        for u in [
            "https://x.com/r.git",
            "http://x.com/r",
            "ssh://git@x.com/r.git",
            "git@x.com:o/r.git",
            "file:///tmp/r",
        ] {
            assert!(validate_git_url(u).is_ok(), "{}", u);
        }
    }

    #[test]
    fn rejects_unsupported_schemes() {
        for u in ["ftp://x/r", "javascript:alert(1)", "../local"] {
            assert!(validate_git_url(u).is_err(), "{}", u);
        }
    }

    #[test]
    fn rejects_malformed_urls_with_supported_schemes() {
        for u in [
            "",
            " https://x.com/r.git",
            "https://",
            "https://x.com",
            "ssh://git@/r.git",
            "file:///",
        ] {
            assert!(validate_git_url(u).is_err(), "{}", u);
        }
    }

    #[test]
    fn a_marketplace_can_be_given_as_owner_and_name() {
        for (given, url) in [
            (
                "Lum1104/Understand-Anything",
                "https://github.com/Lum1104/Understand-Anything.git",
            ),
            ("o/my.plugin_2", "https://github.com/o/my.plugin_2.git"),
            ("o/r.git", "https://github.com/o/r.git"),
            ("https://x.com/o/r", "https://x.com/o/r"),
            ("git@x.com:o/r.git", "git@x.com:o/r.git"),
            ("file:///tmp/r", "file:///tmp/r"),
        ] {
            assert_eq!(resolve_marketplace_url(given).unwrap(), url, "{given}");
        }
    }

    /// A mistyped path or host must not turn into somebody's GitHub repository.
    #[test]
    fn a_path_or_a_host_is_not_taken_for_a_github_repository() {
        for given in [
            "",
            "name",
            "./plugins",
            "../plugins",
            "~/plugins",
            "/tmp/repo",
            "a/b/c",
            "o/r/",
            "o/",
            "o/..",
            "o/.git",
            "gitcode.com/repo",
            "C:/repo",
            "-x/repo",
            "o/-x",
            "$(id)/x",
            "o/r --upload-pack=x",
        ] {
            assert!(resolve_marketplace_url(given).is_err(), "{given}");
        }
    }

    #[test]
    fn expand_github_repo_basic() {
        assert_eq!(
            expand_github_repo("anthropic/claude").unwrap(),
            "https://github.com/anthropic/claude.git"
        );
        assert_eq!(
            expand_github_repo("anthropic/claude.git").unwrap(),
            "https://github.com/anthropic/claude.git"
        );
        assert!(expand_github_repo("just-name").is_err());
        assert!(expand_github_repo("a/b/c").is_err());
        assert!(expand_github_repo("../etc/passwd").is_err());
        assert!(expand_github_repo("a/..").is_err());
        assert!(expand_github_repo("$(rm -rf)/x").is_err());
        // CVE-2017-1000117 family: `-x` would be treated as a git flag.
        assert!(expand_github_repo("-x/repo").is_err());
        assert!(expand_github_repo("repo/-x").is_err());
    }

    #[test]
    fn rejects_malformed_ssh_shorthand() {
        for u in [
            "git@",
            "git@github.com",
            "git@github.com:",
            "git@:owner/repo.git",
            "git@github.com:/",
        ] {
            assert!(validate_git_url(u).is_err(), "{}", u);
        }
    }

    #[test]
    fn infers_name_from_https() {
        assert_eq!(
            infer_marketplace_name_from_url("https://gitcode.com/u/foo.git").unwrap(),
            "foo"
        );
    }

    #[test]
    fn infers_name_from_ssh_shorthand() {
        assert_eq!(
            infer_marketplace_name_from_url("git@github.com:o/bar.git").unwrap(),
            "bar"
        );
    }

    #[test]
    fn infers_name_without_dot_git() {
        assert_eq!(
            infer_marketplace_name_from_url("https://x.com/u/baz").unwrap(),
            "baz"
        );
    }

    #[test]
    fn strips_only_one_dot_git_suffix_when_inferring_name() {
        assert_eq!(
            infer_marketplace_name_from_url("https://x.com/u/foo.git.git").unwrap(),
            "foo.git"
        );
    }
}

#[cfg(test)]
mod trusted_host_tests {
    use super::{host_is_trusted, scheme_host_prefix};

    /// Derived from the configured set rather than naming a vendor: a build
    /// whose trusted domains were replaced must still honour the same rules.
    #[test]
    fn trusted_hosts_and_subdomains() {
        for domain in atomcode_config::endpoints::trusted_domains() {
            assert!(
                host_is_trusted(&format!("https://{domain}/o/r")),
                "{domain}"
            );
            assert!(
                host_is_trusted(&format!("https://www.{domain}/o/r")),
                "{domain}"
            );
        }
    }

    #[test]
    fn untrusted_or_malformed_is_false() {
        // Never trusted under any configuration.
        assert!(!host_is_trusted("https://github.com/o/r"));
        assert!(!host_is_trusted("not a url"));
        for domain in atomcode_config::endpoints::trusted_domains() {
            // Suffix-position lookalike.
            assert!(
                !host_is_trusted(&format!("https://{domain}.evil.com/o/r")),
                "{domain}"
            );
            // ssh shorthand is not a parseable URL host.
            assert!(!host_is_trusted(&format!("git@{domain}:o/r")), "{domain}");
        }
    }

    #[test]
    fn scheme_host_prefix_strips_path() {
        assert_eq!(
            scheme_host_prefix("https://gitcode.com/owner/repo.git").as_deref(),
            Some("https://gitcode.com")
        );
        assert_eq!(scheme_host_prefix("git@gitcode.com:o/r"), None);
    }
}

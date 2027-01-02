//! Makes a client trust the certificate authorities of the operating system and
//! of `ATOMCODE_CA_BUNDLE` besides the built-in ones. A client that may leave
//! this machine and skips this fails behind a company proxy that re-signs TLS.

pub fn apply_async(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    roots().fold(builder, reqwest::ClientBuilder::add_root_certificate)
}

pub fn apply_blocking(
    builder: reqwest::blocking::ClientBuilder,
) -> reqwest::blocking::ClientBuilder {
    roots().fold(
        builder,
        reqwest::blocking::ClientBuilder::add_root_certificate,
    )
}

/// Whether the server was reached and its certificate refused: not trusted,
/// expired, or for another name.
/// rustls says so in English, Windows in the language of the system.
pub fn certificate_refused(err: &reqwest::Error) -> bool {
    err.is_connect()
        && std::iter::successors(std::error::Error::source(err), |cause| cause.source()).any(
            |cause| {
                let said = cause.to_string();
                // i18n-exempt: what the system says, classified not shown
                said.contains("certificate") || said.contains("证书")
            },
        )
}

fn roots() -> impl Iterator<Item = reqwest::Certificate> {
    atomcode_config::tls::extra_roots()
        .into_iter()
        .filter_map(|der| reqwest::Certificate::from_der(&der).ok())
}

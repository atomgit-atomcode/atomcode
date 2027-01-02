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

fn roots() -> impl Iterator<Item = reqwest::Certificate> {
    atomcode_config::tls::extra_roots().filter_map(|der| reqwest::Certificate::from_der(der).ok())
}

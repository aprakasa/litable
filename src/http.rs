//! How Litable connects to the internet.

use std::time::Duration;

use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

/// D1 stops a query after 30 seconds, so a longer wait means something is wrong.
const TIMEOUT: Duration = Duration::from_secs(60);

pub fn agent() -> Agent {
    let provider = if cfg!(target_os = "linux") {
        TlsProvider::Rustls
    } else {
        TlsProvider::NativeTls
    };
    Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        // Cloudflare explains errors in the body.
        .http_status_as_error(false)
        // A redirect could send a token somewhere else.
        .max_redirects(0)
        .user_agent(concat!("litable/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            TlsConfig::builder()
                .provider(provider)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .new_agent()
}

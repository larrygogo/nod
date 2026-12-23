//! HTTP client for REST forges and model APIs, including self-hosted endpoints.

use std::sync::OnceLock;

/// Keep the public roots even when the system store is empty. Internal CAs come
/// from the system store, loaded once per process along with the connection pool.
pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| builder().build())
}

/// Native Gemini uses a custom key header. Do not forward it on redirects.
pub fn direct_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| builder().redirects(0).build())
}

fn builder() -> ureq::AgentBuilder {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    ureq::AgentBuilder::new()
        .tls_config(tls.into())
        .max_idle_connections_per_host(4)
}

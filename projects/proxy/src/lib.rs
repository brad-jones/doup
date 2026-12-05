//! The proxy every doup plugin reaches the network through. Plugins never see a secret, only a placeholder that the
//! proxy swaps for the real value in the headers of requests to the secret's hosts. On top of that it enforces a
//! plugin's allow & deny rules, keeps a shared HTTP response cache & mints short lived credentials with OIDC.
//!
//! It's used in two ways:
//!
//! - **In process**, by the plugin host for the `wasi:http` requests of WASM plugins. The host already holds each
//!   request in plain text, so it simply hands it to `session::Session::send`.
//! - **As a sidecar**, the `doup-proxy` binary (the `server` feature), run in a container beside every container a
//!   plugin runs. It's given its [`spec::ProxyConfig`] over stdin & intercepts HTTPS with a throwaway CA, so the
//!   requests within can be treated exactly as the in process ones.
//!
//! Both share the same request pipeline & the same on disk response cache.
//!
//! # Features
//!
//! - none: only [`rules`] & [`spec`], enough to validate config.
//! - `client`: the request pipeline, see `session`.
//! - `server`: the MITM proxy server & the `doup-proxy` binary.

pub mod rules;
pub mod spec;

#[cfg(feature = "client")]
pub mod cache;
#[cfg(feature = "client")]
pub mod fetch;
#[cfg(feature = "client")]
pub mod oidc;
#[cfg(feature = "client")]
pub mod policy;
#[cfg(feature = "client")]
pub mod secrets;
#[cfg(feature = "client")]
pub mod session;
#[cfg(feature = "client")]
pub mod upstream;
#[cfg(feature = "client")]
mod util;

#[cfg(feature = "server")]
pub mod ca;
#[cfg(feature = "server")]
pub mod server;

/// The version of this crate, which is also the tag of the proxy's image.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The port the proxy listens on.
pub const PROXY_PORT: u16 = 3128;

/// The name a plugin container reaches its proxy by.
pub const PROXY_ALIAS: &str = "doup-proxy";

/// Where the sidecar proxy keeps its response cache, the host's cache dir is mounted here.
pub const CACHE_DIR: &str = "/cache";

/// Where the proxy's CA certificate is put in the containers behind it.
pub const CA_CERT_PATH: &str = "/etc/doup/ca.pem";

/// Every placeholder starts with this, followed by 40 hex chars.
pub const PLACEHOLDER_PREFIX: &str = "doup_";

/// Points a container behind the proxy at it & its CA. Only the generic variables are set (curl & git being near
/// universal), a plugin passes on whatever else the tools it runs need, eg: `CARGO_HTTP_CAINFO`.
pub fn proxy_env() -> Vec<(&'static str, String)> {
  let url = format!("http://{PROXY_ALIAS}:{PROXY_PORT}");
  vec![
    ("HTTP_PROXY", url.clone()),
    ("HTTPS_PROXY", url.clone()),
    ("http_proxy", url.clone()),
    ("https_proxy", url),
    ("NO_PROXY", String::new()),
    ("no_proxy", String::new()),
    ("SSL_CERT_FILE", CA_CERT_PATH.to_string()),
    ("NODE_EXTRA_CA_CERTS", CA_CERT_PATH.to_string()),
    ("CURL_CA_BUNDLE", CA_CERT_PATH.to_string()),
    ("GIT_SSL_CAINFO", CA_CERT_PATH.to_string()),
    ("REQUESTS_CA_BUNDLE", CA_CERT_PATH.to_string()),
  ]
}

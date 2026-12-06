//! What the proxy is told & what it tells: the serde types shared by the host, the in process proxy & the sidecar.
//!
//! The sidecar reads one [`ProxyConfig`] as a line of JSON from stdin, then writes [`ProxyEvent`]s as lines of JSON
//! to stdout: [`ProxyEvent::Ready`] once it's listening, then a [`ProxyEvent::Log`] for every request. It stops once
//! stdin is closed, so it never outlives the host.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;

/// How the proxy mints a short lived credential from an OIDC ID token, the same providers as Dependabot's proxy.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum OidcCredential {
  /// An Azure DevOps access token, via Entra ID workload identity federation.
  Azure { tenant_id: String, client_id: String },

  /// A JFrog Platform access token.
  Jfrog {
    /// The JFrog Platform, eg: `https://acme.jfrog.io`.
    url: String,
    provider_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity_mapping_name: Option<String>,
  },

  /// An AWS CodeArtifact authorization token, via `AssumeRoleWithWebIdentity`.
  Aws {
    region: String,
    account_id: String,
    role_name: String,
    domain: String,
    domain_owner: String,
    /// Defaults to `sts.amazonaws.com`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience: Option<String>,
  },

  /// A Cloudsmith API token.
  Cloudsmith {
    namespace: String,
    service_slug: String,
    audience: String,
    /// Defaults to `api.cloudsmith.io`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_host: Option<String>,
  },

  /// A Google Cloud access token, via workload identity federation.
  Gcp {
    /// eg: `projects/123/locations/global/workloadIdentityPools/my-pool/providers/my-provider`.
    workload_identity_provider: String,
    /// The service account to impersonate, omit to use the federated token directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service_account: Option<String>,
    /// Defaults to `//iam.googleapis.com/<workload_identity_provider>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience: Option<String>,
  },
}

impl OidcCredential {
  /// The provider's name, eg: `azure`.
  pub fn provider(&self) -> &'static str {
    match self {
      Self::Azure { .. } => "azure",
      Self::Jfrog { .. } => "jfrog",
      Self::Aws { .. } => "aws",
      Self::Cloudsmith { .. } => "cloudsmith",
      Self::Gcp { .. } => "gcp",
    }
  }
}

/// Where the real value of a secret comes from.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretSource {
  /// The secret itself.
  Value(String),

  /// Minted by the proxy on first use, see [`OidcCredential`].
  Oidc(OidcCredential),
}

impl fmt::Debug for SecretSource {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::Value(_) => f.write_str("Value(<redacted>)"),
      Self::Oidc(credential) => f.debug_tuple("Oidc").field(credential).finish(),
    }
  }
}

/// A secret a plugin may use but never see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSecret {
  /// The secret's name, as the config references it: `${secret:NAME}`.
  pub name: String,

  /// What the plugin sees instead of the secret, replaced by the proxy in the headers of requests to `hosts`.
  pub placeholder: String,

  /// The only destinations the secret is sent to, see [`crate::rules`]. Requests carrying it anywhere else are blocked.
  pub hosts: Vec<String>,

  #[serde(flatten)]
  pub source: SecretSource,
}

impl SessionSecret {
  /// Whether the secret is minted with OIDC.
  pub fn is_oidc(&self) -> bool {
    matches!(self.source, SecretSource::Oidc(_))
  }
}

/// One plugin's view of the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpec {
  /// Identifies the session in logs.
  pub id: String,

  /// Empty allows every public destination, see [`crate::rules`].
  #[serde(default)]
  pub allow: Vec<String>,

  /// Always wins over `allow`.
  #[serde(default)]
  pub deny: Vec<String>,

  /// The bot config's allow list: when not empty, a destination must match it as well as `allow`. A ceiling that
  /// `allow` can't widen.
  #[serde(default)]
  pub bot_allow: Vec<String>,

  /// Whether the session's requests may be answered from & stored in the response cache.
  #[serde(default)]
  pub cache: bool,

  #[serde(default)]
  pub secrets: Vec<SessionSecret>,
}

/// Bounds the response cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheOptions {
  /// The most the cache may hold, in bytes.
  pub max_size: u64,

  /// Responses larger than this are not cached, in bytes.
  pub max_entry_size: u64,
}

impl Default for CacheOptions {
  fn default() -> Self {
    Self { max_size: 1024 * 1024 * 1024, max_entry_size: 100 * 1024 * 1024 }
  }
}

/// How many responses a cache holds & their total size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStats {
  pub entries: u64,
  /// In bytes.
  pub size: u64,
}

/// Where GitHub Actions hands out OIDC ID tokens, see <https://docs.github.com/en/actions/reference/security/oidc>.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubIdToken {
  /// `ACTIONS_ID_TOKEN_REQUEST_URL`.
  pub request_url: String,

  /// `ACTIONS_ID_TOKEN_REQUEST_TOKEN`.
  pub request_token: String,
}

impl GithubIdToken {
  /// Read from `ACTIONS_ID_TOKEN_REQUEST_URL` & `ACTIONS_ID_TOKEN_REQUEST_TOKEN`, `None` unless both are set, ie:
  /// when not in GitHub Actions or without the `id-token: write` permission.
  pub fn from_env() -> Option<Self> {
    let var = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    Some(Self {
      request_url: var("ACTIONS_ID_TOKEN_REQUEST_URL")?,
      request_token: var("ACTIONS_ID_TOKEN_REQUEST_TOKEN")?,
    })
  }
}

impl fmt::Debug for GithubIdToken {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("GithubIdToken").field("request_url", &self.request_url).finish_non_exhaustive()
  }
}

/// What the sidecar proxy reads from stdin, as one line of JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
  /// The only address the proxy listens on, its address on the plugin's network. So it can't be used from any other
  /// network it's on.
  pub listen_address: IpAddr,

  #[serde(default = "default_port")]
  pub port: u16,

  pub session: SessionSpec,

  /// `None` turns the response cache off, otherwise it's kept in [`crate::CACHE_DIR`].
  #[serde(default)]
  pub cache: Option<CacheOptions>,

  /// For OIDC secrets, `None` when there's nowhere to get an ID token from.
  #[serde(default)]
  pub id_token: Option<GithubIdToken>,
}

fn default_port() -> u16 {
  crate::PROXY_PORT
}

/// What the sidecar proxy writes to stdout, one line of JSON each.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyEvent {
  /// The proxy is listening.
  Ready {
    version: String,
    /// The proxy's throwaway CA, which plugins must trust. Its private key never leaves the proxy.
    ca_cert_pem: String,
  },

  /// A request a plugin made.
  Log(LogEntry),

  /// The proxy could not start.
  Error { message: String },
}

/// Whether a request was sent on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
  Allowed,
  Denied,
  Error,
}

/// How the response cache took part in a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheStatus {
  /// Answered from the cache.
  Hit,
  /// Answered from the cache, after the upstream confirmed it is still valid.
  Revalidated,
  /// Could have been answered from the cache, but wasn't in it.
  Miss,
  /// The cache wasn't used.
  Bypass,
}

/// One request a plugin made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
  pub session_id: String,
  pub request_id: String,
  /// RFC 3339.
  pub time: String,
  pub method: String,
  /// The URL that was requested, it never contains a secret.
  pub url: String,
  /// The status the plugin received, `None` if it received none.
  pub status: Option<u16>,
  pub decision: Decision,
  /// Why the request was denied or failed.
  pub reason: Option<String>,
  pub cache: CacheStatus,
  /// Until the response's headers were received.
  pub duration_ms: f64,
  /// The names of the secrets that were injected into the request.
  pub secrets_used: Vec<String>,
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn secrets_are_flat_and_redacted_in_debug() {
    let secret: SessionSecret = serde_json::from_value(json!({
      "name": "token", "placeholder": "doup_0123456789abcdef", "hosts": ["api.github.com"], "value": "hunter2",
    }))
    .unwrap();
    assert_eq!(secret.source, SecretSource::Value("hunter2".into()));
    assert!(!format!("{secret:?}").contains("hunter2"));

    let oidc: SessionSecret = serde_json::from_value(json!({
      "name": "jfrog", "placeholder": "doup_0123456789abcdef", "hosts": ["acme.jfrog.io"],
      "oidc": { "provider": "jfrog", "url": "https://acme.jfrog.io", "provider_name": "github" },
    }))
    .unwrap();
    assert!(matches!(oidc.source, SecretSource::Oidc(OidcCredential::Jfrog { .. })));
  }

  #[test]
  fn unknown_oidc_fields_are_rejected() {
    let err = serde_json::from_value::<OidcCredential>(
      json!({ "provider": "azure", "tenant_id": "t", "client_id": "c", "x": 1 }),
    );
    assert!(err.is_err());
  }

  #[test]
  fn events_round_trip() {
    let event = ProxyEvent::Ready { version: "1".into(), ca_cert_pem: "pem".into() };
    let text = serde_json::to_string(&event).unwrap();
    assert_eq!(text, r#"{"ready":{"version":"1","ca_cert_pem":"pem"}}"#);
    assert_eq!(serde_json::from_str::<ProxyEvent>(&text).unwrap(), event);
  }
}

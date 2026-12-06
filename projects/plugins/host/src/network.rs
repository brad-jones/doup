//! How plugins reach the network: through doup's proxy, see [`doup_proxy`], unless the bot config disables it.
//!
//! - A plugin's own `wasi:http` requests go through an in process [`Session`].
//! - The containers it runs reach the network only through a sidecar proxy, run beside each of them on a network of
//!   their own, see [doup-proxy's README](https://github.com/brad-jones/doup/tree/master/projects/proxy#the-sidecar).
//!
//! Both get the same [`SessionSpec`], so the plugin sees the same placeholders, rules & cache either way. The secrets
//! a plugin's config references are only ever known to the proxy. With the proxy disabled
//! ([`NetworkAccess::Direct`]) there's neither: requests & containers reach the network directly & plugins have the
//! real secrets.

use crate::error::PluginError;
use crate::host::{ContainerNetwork, HttpPolicy, Sidecar};
use doup_config::resolve::{NetworkAccess, ResolvedPlugin};
use doup_proxy::cache::{self, ResponseCache};
use doup_proxy::fetch::{DirectFetch, Fetch};
use doup_proxy::oidc::{GithubActions, IdTokenSource};
use doup_proxy::session::{Session, SessionOptions, trace};
use doup_proxy::spec::{CacheOptions, GithubIdToken, LogEntry, SessionSpec};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tracing::warn;

/// The proxy's image, matching this version of doup.
pub const DEFAULT_PROXY_IMAGE: &str = concat!("ghcr.io/brad-jones/doup/proxy:", env!("CARGO_PKG_VERSION"));

/// What every plugin's proxy shares: the sidecar's image, the response cache & where OIDC ID tokens come from.
pub struct ProxySettings {
  image: String,
  cache_options: Option<CacheOptions>,
  cache_dir: Option<PathBuf>,
  /// Opened on first use, so nothing is created on disk until a plugin needs it.
  cache: OnceLock<Option<ResponseCache>>,
  id_token: Option<GithubIdToken>,
  fetch: Arc<dyn Fetch>,
}

impl fmt::Debug for ProxySettings {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("ProxySettings")
      .field("image", &self.image)
      .field("cache_options", &self.cache_options)
      .field("cache_dir", &self.cache_dir)
      .finish_non_exhaustive()
  }
}

impl Default for ProxySettings {
  fn default() -> Self {
    Self::new(None, Some(CacheOptions::default()))
  }
}

impl ProxySettings {
  /// `image` defaults to [`DEFAULT_PROXY_IMAGE`], `cache` `None` turns the response cache off. The cache is kept in
  /// [`cache::default_dir`], OIDC ID tokens come from GitHub Actions when available.
  pub fn new(image: Option<String>, cache: Option<CacheOptions>) -> Self {
    Self {
      image: image.unwrap_or_else(|| DEFAULT_PROXY_IMAGE.to_string()),
      cache_options: cache,
      cache_dir: cache::default_dir(),
      cache: OnceLock::new(),
      id_token: GithubIdToken::from_env(),
      fetch: Arc::new(DirectFetch::default()),
    }
  }

  /// Keeps the response cache in `dir` rather than the default.
  pub fn with_cache_dir(mut self, dir: PathBuf) -> Self {
    self.cache_dir = Some(dir);
    self
  }

  /// The shared response cache, `None` when it's off or can't be used.
  fn cache(&self) -> Option<&ResponseCache> {
    self
      .cache
      .get_or_init(|| {
        let (options, dir) = (self.cache_options?, self.cache_dir.as_ref()?);
        match ResponseCache::open(dir, options) {
          Ok(cache) => Some(cache),
          Err(err) => {
            warn!(dir = %dir.display(), error = &err as &dyn std::error::Error, "the response cache is off");
            None
          }
        }
      })
      .as_ref()
  }
}

/// A plugin's view of the network, cheap to clone. See the [module docs](self).
#[derive(Debug, Clone, Default)]
pub struct PluginNetwork {
  http: HttpPolicy,
  containers: ContainerNetwork,
}

impl PluginNetwork {
  /// No network at all: requests are denied & containers have no network.
  pub fn none() -> Self {
    Self::default()
  }

  /// The network of `plugin`, named `name` in logs, as its config resolved to.
  ///
  /// # Errors
  ///
  /// [`PluginError::Network`] when a rule or secret is invalid.
  pub fn new(name: &str, plugin: &ResolvedPlugin, settings: &ProxySettings) -> Result<Self, PluginError> {
    let network = match &plugin.network {
      NetworkAccess::None => return Ok(Self::none()),
      NetworkAccess::Direct => return Ok(Self { http: HttpPolicy::Direct, containers: ContainerNetwork::Direct }),
      NetworkAccess::Proxied(network) => network,
    };
    let spec = SessionSpec {
      id: format!(
        "{name}-{}",
        doup_config::resolve::new_placeholder().trim_start_matches(doup_proxy::PLACEHOLDER_PREFIX)
      ),
      allow: network.allow.clone(),
      deny: network.deny.clone(),
      bot_allow: network.bot_allow.clone(),
      cache: network.cache,
      secrets: plugin.secrets.clone(),
    };

    let plugin_name = name.to_string();
    let options = SessionOptions {
      cache: settings.cache().cloned(),
      id_tokens: settings
        .id_token
        .clone()
        .map(|id_token| Arc::new(GithubActions::new(id_token, settings.fetch.clone())) as Arc<dyn IdTokenSource>),
      fetch: settings.fetch.clone(),
      log: Arc::new(move |entry: LogEntry| trace(&plugin_name, &entry)),
      ..SessionOptions::default()
    };
    let session = Session::new(spec.clone(), options)
      .map_err(|source| PluginError::Network { plugin: plugin.plugin.plugin.clone(), source })?;

    let sidecar = Sidecar {
      plugin: name.to_string(),
      image: settings.image.clone(),
      session: spec,
      cache: settings.cache().and(settings.cache_dir.clone()).zip(settings.cache_options),
      id_token: settings.id_token.clone().filter(|_| plugin.secrets.iter().any(|secret| secret.is_oidc())),
    };
    Ok(Self { http: HttpPolicy::Proxied(Arc::new(session)), containers: ContainerNetwork::Proxied(Arc::new(sidecar)) })
  }

  /// How the plugin's own `wasi:http` requests are sent.
  pub(crate) fn http(&self) -> HttpPolicy {
    self.http.clone()
  }

  /// How the containers the plugin runs reach the network.
  pub(crate) fn containers(&self) -> ContainerNetwork {
    self.containers.clone()
  }
}

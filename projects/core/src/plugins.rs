//! The plugins doup drives, behind traits so that something other than WASM plugins (eg: fakes in tests)
//! can stand in for them.
//!
//! [`WasmPlugins`] loads the real thing: [`PlatformPlugin`]s & [`EcosystemPlugin`]s.

use doup_config::lock::{DoupLockFile, LOCK_FILE_NAME};
use doup_config::resolve::ResolvedPlugin;
use doup_plugin_host::ecosystem_plugin::{Dependency, ReleaseNote, Versions};
use doup_plugin_host::platform_plugin::{PullRequest, PullRequestContent, RemoteBranches};
use doup_plugin_host::wkg::PackageClient;
use doup_plugin_host::{EcosystemPlugin, ModuleResolver, PlatformPlugin, PluginError, PluginNetwork, ProxySettings};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A hosting platform, where pull requests are opened. See the `platform` world in the WIT for the contract.
pub trait Platform: Send + Sync + 'static {
  /// The digest of the plugin's wasm module, eg: `sha256:<hex>`, see [`crate::fingerprint`].
  fn digest(&self) -> &str;

  /// Opens a new pull request from `head_branch`, which must already have been pushed.
  fn create_pr(
    &self,
    head_branch: &str,
    content: &PullRequestContent,
  ) -> impl Future<Output = Result<PullRequest, PluginError>> + Send;

  /// Replaces the base branch, title, body, version & fingerprint of the open pull request `number`.
  fn update_pr(
    &self,
    number: i64,
    content: &PullRequestContent,
  ) -> impl Future<Output = Result<PullRequest, PluginError>> + Send;

  /// Closes the pull request `number` without merging it, first posting `comment` to it when given.
  fn close_pr(
    &self,
    number: i64,
    comment: Option<&str>,
  ) -> impl Future<Output = Result<PullRequest, PluginError>> + Send;

  /// Lists every open pull request whose head branch starts with `head_branch_prefix`.
  fn list_open_prs(
    &self,
    head_branch_prefix: &str,
  ) -> impl Future<Output = Result<Vec<PullRequest>, PluginError>> + Send;

  /// Lists every closed (not merged) pull request whose head branch is one of `head_branches`.
  fn list_closed_prs(
    &self,
    head_branches: &[String],
  ) -> impl Future<Output = Result<Vec<PullRequest>, PluginError>> + Send;

  /// Lists every branch starting with `head_branch_prefix`, with its tip & how it differs from the default branch.
  ///
  /// Optional: `None` when the platform does not implement it, the default, & doup inspects the branches with git.
  fn inspect_branches(
    &self,
    head_branch_prefix: &str,
  ) -> impl Future<Output = Result<Option<RemoteBranches>, PluginError>> + Send {
    let _ = head_branch_prefix;
    async { Ok(None) }
  }
}

/// A package ecosystem, whose dependencies doup updates. See the `ecosystem` world in the WIT for the contract.
pub trait Ecosystem: Send + Sync + 'static {
  /// The digest of the plugin's wasm module, eg: `sha256:<hex>`, see [`crate::fingerprint`].
  fn digest(&self) -> &str;

  /// Lists the dependencies found in `workspace_dir`.
  fn discover_deps(&self, workspace_dir: &Path) -> impl Future<Output = Result<Vec<Dependency>, PluginError>> + Send;

  /// Looks up the versions `dependency` may be updated to, `None` when it is up to date.
  fn lookup_versions(
    &self,
    dependency: &Dependency,
  ) -> impl Future<Output = Result<Option<Versions>, PluginError>> + Send;

  /// Fetches the release notes of every version of `dependency` up to `to`.
  fn fetch_release_notes(
    &self,
    dependency: &Dependency,
    to: &str,
  ) -> impl Future<Output = Result<Vec<ReleaseNote>, PluginError>> + Send;

  /// Updates every occurrence of `dependency` in `workspace_dir` to version `to`.
  fn apply_updates(
    &self,
    workspace_dir: &Path,
    dependency: &Dependency,
    to: &str,
  ) -> impl Future<Output = Result<(), PluginError>> + Send;
}

/// Where a repo's plugins are found.
#[derive(Debug, Clone)]
pub struct LoadContext {
  /// Dirs a relative module path is looked for in, after the current dir.
  pub search_dirs: Vec<PathBuf>,

  /// The repo's lock file, which pins every package plugin.
  pub lock: Arc<DoupLockFile>,

  /// Where the lock file is (or would be), for errors.
  pub lock_file: PathBuf,
}

impl LoadContext {
  /// A context with an empty lock file, so only module paths can be loaded.
  pub fn new(search_dirs: Vec<PathBuf>) -> Self {
    Self { search_dirs, lock: Arc::default(), lock_file: PathBuf::from(LOCK_FILE_NAME) }
  }
}

/// Loads the plugins a repo's config asks for.
pub trait PluginLoader: Send + Sync + 'static {
  type Platform: Platform;
  type Ecosystem: Ecosystem;

  /// Loads `plugin` (its `with` holding placeholders rather than secrets, see [`doup_config::resolve`]), finding its
  /// module as described by `context`.
  fn load_platform(
    &self,
    plugin: &ResolvedPlugin,
    context: &LoadContext,
  ) -> impl Future<Output = Result<Self::Platform, PluginError>> + Send;

  /// Loads `plugin` (its `with` holding placeholders rather than secrets, see [`doup_config::resolve`]), finding its
  /// module as described by `context`.
  fn load_ecosystem(
    &self,
    plugin: &ResolvedPlugin,
    context: &LoadContext,
  ) -> impl Future<Output = Result<Self::Ecosystem, PluginError>> + Send;
}

/// Loads real WASM plugins, see [`PlatformPlugin::load`] & [`EcosystemPlugin::load`].
///
/// Package plugins are downloaded with one shared [`PackageClient`], so a package many repos use is downloaded once.
/// Every plugin reaches the network through doup's proxy, sharing one [`ProxySettings`], see
/// [`doup_plugin_host::network`].
#[derive(Debug, Clone, Default)]
pub struct WasmPlugins {
  packages: PackageClient,
  proxy: Arc<ProxySettings>,
}

impl WasmPlugins {
  /// Loads plugins, downloading packages with `packages`.
  pub fn new(packages: PackageClient) -> Self {
    Self { packages, proxy: Arc::default() }
  }

  /// Plugins reach the network through a proxy set up as `proxy`, rather than the default.
  pub fn with_proxy(mut self, proxy: ProxySettings) -> Self {
    self.proxy = Arc::new(proxy);
    self
  }

  fn network(&self, plugin: &ResolvedPlugin) -> Result<PluginNetwork, PluginError> {
    PluginNetwork::new(&plugin.plugin.name(), plugin, &self.proxy)
  }

  fn resolver(&self, context: &LoadContext) -> ModuleResolver {
    ModuleResolver::new(self.packages.clone(), context.search_dirs.clone())
      .with_lock(context.lock.clone(), context.lock_file.clone())
  }
}

impl PluginLoader for WasmPlugins {
  type Platform = PlatformPlugin;
  type Ecosystem = EcosystemPlugin;

  async fn load_platform(&self, plugin: &ResolvedPlugin, context: &LoadContext) -> Result<PlatformPlugin, PluginError> {
    PlatformPlugin::load(&plugin.plugin, &self.resolver(context), self.network(plugin)?).await
  }

  async fn load_ecosystem(
    &self,
    plugin: &ResolvedPlugin,
    context: &LoadContext,
  ) -> Result<EcosystemPlugin, PluginError> {
    EcosystemPlugin::load(&plugin.plugin, &self.resolver(context), self.network(plugin)?).await
  }
}

impl Platform for PlatformPlugin {
  fn digest(&self) -> &str {
    PlatformPlugin::digest(self)
  }

  async fn create_pr(&self, head_branch: &str, content: &PullRequestContent) -> Result<PullRequest, PluginError> {
    PlatformPlugin::create_pr(self, head_branch, content).await
  }

  async fn update_pr(&self, number: i64, content: &PullRequestContent) -> Result<PullRequest, PluginError> {
    PlatformPlugin::update_pr(self, number, content).await
  }

  async fn close_pr(&self, number: i64, comment: Option<&str>) -> Result<PullRequest, PluginError> {
    PlatformPlugin::close_pr(self, number, comment).await
  }

  async fn list_open_prs(&self, head_branch_prefix: &str) -> Result<Vec<PullRequest>, PluginError> {
    PlatformPlugin::list_open_prs(self, head_branch_prefix).await
  }

  async fn list_closed_prs(&self, head_branches: &[String]) -> Result<Vec<PullRequest>, PluginError> {
    PlatformPlugin::list_closed_prs(self, head_branches).await
  }

  async fn inspect_branches(&self, head_branch_prefix: &str) -> Result<Option<RemoteBranches>, PluginError> {
    match PlatformPlugin::inspect_branches(self, head_branch_prefix).await {
      Ok(branches) => Ok(Some(branches)),
      Err(err) if err.is_unsupported() => Ok(None),
      Err(err) => Err(err),
    }
  }
}

impl Ecosystem for EcosystemPlugin {
  fn digest(&self) -> &str {
    EcosystemPlugin::digest(self)
  }

  async fn discover_deps(&self, workspace_dir: &Path) -> Result<Vec<Dependency>, PluginError> {
    EcosystemPlugin::discover_deps(self, workspace_dir).await
  }

  async fn lookup_versions(&self, dependency: &Dependency) -> Result<Option<Versions>, PluginError> {
    EcosystemPlugin::lookup_versions(self, dependency).await
  }

  async fn fetch_release_notes(&self, dependency: &Dependency, to: &str) -> Result<Vec<ReleaseNote>, PluginError> {
    EcosystemPlugin::fetch_release_notes(self, dependency, to).await
  }

  async fn apply_updates(&self, workspace_dir: &Path, dependency: &Dependency, to: &str) -> Result<(), PluginError> {
    EcosystemPlugin::apply_updates(self, workspace_dir, dependency, to).await
  }
}

impl<T: Platform> Platform for Arc<T> {
  fn digest(&self) -> &str {
    T::digest(self)
  }

  fn create_pr(
    &self,
    head_branch: &str,
    content: &PullRequestContent,
  ) -> impl Future<Output = Result<PullRequest, PluginError>> + Send {
    T::create_pr(self, head_branch, content)
  }

  fn update_pr(
    &self,
    number: i64,
    content: &PullRequestContent,
  ) -> impl Future<Output = Result<PullRequest, PluginError>> + Send {
    T::update_pr(self, number, content)
  }

  fn close_pr(
    &self,
    number: i64,
    comment: Option<&str>,
  ) -> impl Future<Output = Result<PullRequest, PluginError>> + Send {
    T::close_pr(self, number, comment)
  }

  fn list_open_prs(
    &self,
    head_branch_prefix: &str,
  ) -> impl Future<Output = Result<Vec<PullRequest>, PluginError>> + Send {
    T::list_open_prs(self, head_branch_prefix)
  }

  fn list_closed_prs(
    &self,
    head_branches: &[String],
  ) -> impl Future<Output = Result<Vec<PullRequest>, PluginError>> + Send {
    T::list_closed_prs(self, head_branches)
  }

  fn inspect_branches(
    &self,
    head_branch_prefix: &str,
  ) -> impl Future<Output = Result<Option<RemoteBranches>, PluginError>> + Send {
    T::inspect_branches(self, head_branch_prefix)
  }
}

impl<T: Ecosystem> Ecosystem for Arc<T> {
  fn digest(&self) -> &str {
    T::digest(self)
  }

  fn discover_deps(&self, workspace_dir: &Path) -> impl Future<Output = Result<Vec<Dependency>, PluginError>> + Send {
    T::discover_deps(self, workspace_dir)
  }

  fn lookup_versions(
    &self,
    dependency: &Dependency,
  ) -> impl Future<Output = Result<Option<Versions>, PluginError>> + Send {
    T::lookup_versions(self, dependency)
  }

  fn fetch_release_notes(
    &self,
    dependency: &Dependency,
    to: &str,
  ) -> impl Future<Output = Result<Vec<ReleaseNote>, PluginError>> + Send {
    T::fetch_release_notes(self, dependency, to)
  }

  fn apply_updates(
    &self,
    workspace_dir: &Path,
    dependency: &Dependency,
    to: &str,
  ) -> impl Future<Output = Result<(), PluginError>> + Send {
    T::apply_updates(self, workspace_dir, dependency, to)
  }
}

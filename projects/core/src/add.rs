//! Adds ecosystem plugins to a repo's doup config & locks them, see [`add`].
//!
//! ```no_run
//! use doup_core::add::{AddRequest, add};
//! use doup_core::lock::PackageClient;
//!
//! # async fn run() -> Result<(), doup_core::add::AddError> {
//! let report = add(None, &AddRequest::new(["cargo"]), &PackageClient::new()).await?;
//! for plugin in report.plugins() {
//!   println!("{} {:?}", plugin.plugin(), plugin.status());
//! }
//! # Ok(())
//! # }
//! ```

use crate::lock::{self, LockError, LockReport, PackageClient};
use doup_config::ConfigError;
use doup_config::file::ConfigFile;
use doup_config::repo::{DoupRepoConfigFile, DoupRepoPlugin, PluginRef};
use doup_plugin_host::PluginError;
use futures::future::try_join_all;
use semver::Version;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::info;

/// The namespace of the official doup plugins.
const OFFICIAL_NAMESPACE: &str = "doup";

/// What the package names of the official ecosystem & platform plugins start with.
const ECOSYSTEM_PREFIX: &str = "ecosystem-plugin-";
const PLATFORM_PREFIX: &str = "platform-plugin-";

/// Why plugins could not be added.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AddError {
  #[error("no plugins to add were given")]
  NoPlugins,

  #[error("no doup config file found in '{}' or its parents, `doup init` creates one", dir.display())]
  NoConfig { dir: PathBuf },

  #[error(transparent)]
  Config(ConfigError),

  #[error("'{plugin}' is a wasm module, only published plugins can be added, add it to the doup config by hand")]
  ModulePath { plugin: String },

  #[error("'{plugin}' is a platform plugin, only ecosystem plugins can be added")]
  PlatformPlugin { plugin: String },

  #[error("failed to add plugin '{plugin}'")]
  Plugin { plugin: String, source: Box<PluginError> },

  #[error("added the plugins to '{}' but failed to update its lock file, `doup lock` retries", config_file.display())]
  Lock { config_file: PathBuf, source: Box<LockError> },
}

/// What [`add`] should add & how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddRequest {
  plugins: Vec<String>,
  registry: Option<String>,
  dry_run: bool,
}

impl AddRequest {
  /// Adds `plugins`, each a wkg package reference (`namespace:package[@requirement]`) or the short name of an official
  /// ecosystem plugin (`name[@requirement]`, eg: `cargo` for `doup:ecosystem-plugin-cargo`).
  pub fn new(plugins: impl IntoIterator<Item = impl Into<String>>) -> Self {
    Self { plugins: plugins.into_iter().map(Into::into).collect(), ..Self::default() }
  }

  /// Where every plugin added is downloaded from, see [`DoupRepoPlugin::registry`].
  pub fn registry(mut self, registry: Option<String>) -> Self {
    self.registry = registry;
    self
  }

  /// Resolves the plugins but writes nothing.
  pub fn dry_run(mut self, dry_run: bool) -> Self {
    self.dry_run = dry_run;
    self
  }
}

/// Whether a plugin was added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AddStatus {
  /// It's new to the config (or would be, in a dry run).
  Added,

  /// An ecosystem plugin of the same name (see [`DoupRepoPlugin::name`]) is already in the config, so it was left
  /// alone, whatever its version.
  AlreadyPresent,
}

/// A plugin [`add`] was asked for & what came of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedPlugin {
  requested: String,
  name: String,
  plugin: String,
  version: Option<Version>,
  status: AddStatus,
}

impl AddedPlugin {
  /// The plugin as it was asked for, eg: `cargo`.
  pub fn requested(&self) -> &str {
    &self.requested
  }

  /// Its short name, see [`DoupRepoPlugin::name`].
  pub fn name(&self) -> &str {
    &self.name
  }

  /// Its `use` in the config, eg: `doup:ecosystem-plugin-cargo@0.1.7`.
  /// For a plugin already present it's the existing one's.
  pub fn plugin(&self) -> &str {
    &self.plugin
  }

  /// The highest published version it resolved to, `None` when it was already present.
  pub fn version(&self) -> Option<&Version> {
    self.version.as_ref()
  }

  pub fn status(&self) -> AddStatus {
    self.status
  }
}

/// What [`add`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddReport {
  config_file: PathBuf,
  plugins: Vec<AddedPlugin>,
  written: bool,
  lock: Option<LockReport>,
}

impl AddReport {
  /// Where the config is.
  pub fn config_file(&self) -> &Path {
    &self.config_file
  }

  /// Every plugin asked for, in the order asked.
  pub fn plugins(&self) -> &[AddedPlugin] {
    &self.plugins
  }

  /// Whether the config was written, it's left alone in a dry run or when every plugin was already present.
  pub fn written(&self) -> bool {
    self.written
  }

  /// What locking the config did after it was written.
  pub fn lock(&self) -> Option<&LockReport> {
    self.lock.as_ref()
  }
}

/// Adds the ecosystem plugins of `request` to the doup config found in `start_dir` (default: the current dir) or its
/// parents, like `cargo add`, then locks them into `doup.lock` like [`lock::lock`].
///
/// A plugin given without a version requirement is pinned to the highest published version, eg: `cargo` is added as
/// `doup:ecosystem-plugin-cargo@0.1.7`. Every plugin is resolved before anything is written, so if one can't be,
/// nothing is. A YAML config keeps its comments & formatting. Env overrides are ignored, as the change is for the file.
///
/// # Errors
///
/// [`AddError::NoConfig`] if there's no config, [`AddError::ModulePath`] or [`AddError::PlatformPlugin`] for a plugin
/// that can't be added, or any error loading or saving the config, resolving a plugin or locking.
pub async fn add(
  start_dir: Option<&Path>,
  request: &AddRequest,
  packages: &PackageClient,
) -> Result<AddReport, AddError> {
  if request.plugins.is_empty() {
    return Err(AddError::NoPlugins);
  }
  let config_file = DoupRepoConfigFile::locate_file(start_dir)
    .map_err(AddError::Config)?
    .ok_or_else(|| AddError::NoConfig { dir: start_dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf) })?;
  let mut config = DoupRepoConfigFile::from_file(&config_file).map_err(AddError::Config)?;

  // Works out which plugins are new, by name, so a plugin asked for twice is only added once.
  let mut present: HashMap<String, String> =
    config.ecosystems.iter().map(|plugin| (plugin.name(), plugin.plugin.clone())).collect();
  let mut plugins = Vec::new();
  let mut new = Vec::new();
  for requested in &request.plugins {
    let plugin =
      DoupRepoPlugin { plugin: expand(requested)?, registry: request.registry.clone(), with: None, network: None };
    let name = plugin.name();
    let (plugin, status) = match present.get(&name) {
      Some(existing) => (existing.clone(), AddStatus::AlreadyPresent),
      None => {
        present.insert(name.clone(), plugin.plugin.clone());
        new.push((plugins.len(), plugin.clone()));
        (plugin.plugin, AddStatus::Added)
      }
    };
    plugins.push(AddedPlugin { requested: requested.clone(), name, plugin, version: None, status });
  }

  let resolved = try_join_all(new.iter().map(|(_, plugin)| resolve(plugin, packages))).await?;
  for ((index, mut plugin), version) in new.into_iter().zip(resolved) {
    // Pins a plugin given without a requirement to the version it resolved to, as `cargo add` does.
    if !plugin.plugin.contains('@') {
      plugin.plugin = format!("{}@{version}", plugin.plugin);
    }
    let name = plugins[index].name.clone();
    for duplicate in plugins.iter_mut().skip(index + 1).filter(|added| added.name == name) {
      duplicate.plugin.clone_from(&plugin.plugin);
    }
    plugins[index].plugin.clone_from(&plugin.plugin);
    plugins[index].version = Some(version);
    config.ecosystems.push(plugin);
  }

  let written = !request.dry_run && plugins.iter().any(|plugin| plugin.status == AddStatus::Added);
  let mut lock = None;
  if written {
    config.save().map_err(AddError::Config)?;
    info!(path = %config_file.display(), "wrote config file");
    let report = lock::lock(config_file.parent(), packages)
      .await
      .map_err(|source| AddError::Lock { config_file: config_file.clone(), source: Box::new(source) })?;
    lock = Some(report);
  }
  Ok(AddReport { config_file, plugins, written, lock })
}

/// `requested` as a package reference, expanding the short name of an official ecosystem plugin.
fn expand(requested: &str) -> Result<String, AddError> {
  if requested.ends_with(".wasm") {
    return Err(AddError::ModulePath { plugin: requested.to_string() });
  }
  let expanded = match requested.contains(':') {
    true => requested.to_string(),
    false => format!("{OFFICIAL_NAMESPACE}:{ECOSYSTEM_PREFIX}{requested}"),
  };
  let package = expanded.split_once('@').map_or(expanded.as_str(), |(package, _)| package);
  if package.strip_prefix(&format!("{OFFICIAL_NAMESPACE}:")).is_some_and(|name| name.starts_with(PLATFORM_PREFIX)) {
    return Err(AddError::PlatformPlugin { plugin: requested.to_string() });
  }
  Ok(expanded)
}

/// The highest published version of `plugin` matching its requirement, downloading it into the cache.
async fn resolve(plugin: &DoupRepoPlugin, packages: &PackageClient) -> Result<Version, AddError> {
  let error = |source| AddError::Plugin { plugin: plugin.plugin.clone(), source: Box::new(source) };
  let spec = match plugin.reference() {
    Ok(PluginRef::Package(spec)) => spec,
    Ok(PluginRef::Module(_)) => return Err(AddError::ModulePath { plugin: plugin.plugin.clone() }),
    Err(source) => {
      return Err(error(PluginError::InvalidReference { plugin: plugin.plugin.clone(), source: source.into() }));
    }
  };
  Ok(packages.lock(&spec).await.map_err(error)?.version)
}

#[cfg(test)]
mod tests {
  use super::*;
  use doup_config::lock::DoupLockFile;
  use doup_plugin_host::wkg::WkgConfig;
  use tempfile::TempDir;

  const CONFIG: &str = "# Comments are kept.\nplatform:\n  use: ./platform.wasm\n\necosystems:\n  # Rust\n  - use: doup:ecosystem-plugin-cargo@0.1\n";

  /// A repo dir with a doup config, plus a local registry the `doup` & `test` namespaces resolve to.
  struct Fixture {
    repo: TempDir,
    registry: TempDir,
    packages: PackageClient,
    _cache: TempDir,
  }

  impl Fixture {
    fn new() -> Self {
      let (repo, registry, cache) = (TempDir::new().unwrap(), TempDir::new().unwrap(), TempDir::new().unwrap());
      // Stops the config search from leaving the repo.
      std::fs::create_dir(repo.path().join(".git")).unwrap();
      std::fs::write(repo.path().join("doup.yaml"), CONFIG).unwrap();
      let config = WkgConfig::from_toml(&format!(
        "[namespace_registries]\ndoup = \"local.test\"\ntest = \"local.test\"\n[registry.\"local.test\"]\ndefault = \"local\"\n[registry.\"local.test\".local]\nroot = {:?}\n",
        registry.path().display().to_string()
      ))
      .unwrap();
      let packages = PackageClient::with_config(config, cache.path().to_path_buf());
      let fixture = Self { repo, registry, packages, _cache: cache };
      fixture.publish("doup", "ecosystem-plugin-cargo", "0.1.0");
      fixture.publish("doup", "ecosystem-plugin-npm", "2.0.0");
      fixture.publish("doup", "ecosystem-plugin-npm", "2.1.0");
      fixture.publish("test", "other", "1.0.0");
      fixture
    }

    fn publish(&self, namespace: &str, name: &str, version: &str) {
      let dir = self.registry.path().join(namespace).join(name);
      std::fs::create_dir_all(&dir).unwrap();
      std::fs::write(dir.join(format!("{version}.wasm")), format!("{name}@{version}")).unwrap();
    }

    async fn add(&self, request: AddRequest) -> Result<AddReport, AddError> {
      add(Some(self.repo.path()), &request, &self.packages).await
    }

    fn config(&self) -> String {
      std::fs::read_to_string(self.repo.path().join("doup.yaml")).unwrap()
    }
  }

  fn summary(report: &AddReport) -> Vec<String> {
    report
      .plugins()
      .iter()
      .map(|p| format!("{} {} {:?} {:?}", p.requested(), p.plugin(), p.version().map(Version::to_string), p.status()))
      .collect()
  }

  #[tokio::test]
  async fn adds_new_plugins_pinning_short_names_and_locks_them() {
    let fixture = Fixture::new();
    let report = fixture.add(AddRequest::new(["npm", "test:other@1", "cargo", "npm"])).await.unwrap();
    assert_eq!(
      summary(&report),
      [
        "npm doup:ecosystem-plugin-npm@2.1.0 Some(\"2.1.0\") Added",
        "test:other@1 test:other@1 Some(\"1.0.0\") Added",
        "cargo doup:ecosystem-plugin-cargo@0.1 None AlreadyPresent",
        "npm doup:ecosystem-plugin-npm@2.1.0 None AlreadyPresent",
      ]
    );
    assert!(report.written());
    assert_eq!(fixture.config(), format!("{CONFIG}  - use: doup:ecosystem-plugin-npm@2.1.0\n  - use: test:other@1\n"));

    let lock = report.lock().unwrap();
    assert!(lock.written());
    let lock = DoupLockFile::load(lock.lock_file()).unwrap().unwrap();
    let names: Vec<_> = lock.packages().iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["doup:ecosystem-plugin-cargo", "doup:ecosystem-plugin-npm", "test:other"]);
  }

  #[tokio::test]
  async fn writes_nothing_in_a_dry_run_or_when_every_plugin_is_present() {
    let fixture = Fixture::new();
    let report = fixture.add(AddRequest::new(["npm@2.0"]).dry_run(true)).await.unwrap();
    assert_eq!(summary(&report), ["npm@2.0 doup:ecosystem-plugin-npm@2.0 Some(\"2.1.0\") Added"]);
    assert!(!report.written() && report.lock().is_none());

    let report = fixture.add(AddRequest::new(["cargo"])).await.unwrap();
    assert!(!report.written() && report.lock().is_none());
    assert_eq!(fixture.config(), CONFIG);
    assert!(!fixture.repo.path().join("doup.lock").exists());
  }

  #[tokio::test]
  async fn rejects_plugins_that_cannot_be_added_without_writing_anything() {
    let fixture = Fixture::new();
    let err = fixture.add(AddRequest::new(["./plugin.wasm"])).await.unwrap_err();
    assert!(matches!(err, AddError::ModulePath { ref plugin } if plugin == "./plugin.wasm"), "{err:?}");

    let err = fixture.add(AddRequest::new(["doup:platform-plugin-github"])).await.unwrap_err();
    assert!(matches!(err, AddError::PlatformPlugin { .. }), "{err:?}");

    let err = fixture.add(AddRequest::new(["npm", "missing"])).await.unwrap_err();
    assert!(matches!(err, AddError::Plugin { ref plugin, .. } if plugin == "doup:ecosystem-plugin-missing"), "{err:?}");

    let err = fixture.add(AddRequest::new(["npm@3"])).await.unwrap_err();
    let AddError::Plugin { source, .. } = &err else { panic!("{err:?}") };
    assert!(matches!(**source, PluginError::NoMatchingVersion { .. }), "{source:?}");

    assert_eq!(fixture.config(), CONFIG);
  }

  #[tokio::test]
  async fn fails_without_plugins_or_a_config() {
    let fixture = Fixture::new();
    let err = fixture.add(AddRequest::new(Vec::<String>::new())).await.unwrap_err();
    assert!(matches!(err, AddError::NoPlugins), "{err:?}");

    std::fs::remove_file(fixture.repo.path().join("doup.yaml")).unwrap();
    let err = fixture.add(AddRequest::new(["npm"])).await.unwrap_err();
    assert!(matches!(err, AddError::NoConfig { .. }), "{err:?}");
  }
}

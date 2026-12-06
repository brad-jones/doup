//! Removes ecosystem plugins from a repo's doup config & its lock, see [`remove`].
//!
//! ```no_run
//! use doup_core::lock::PackageClient;
//! use doup_core::remove::{RemoveRequest, remove};
//!
//! # async fn run() -> Result<(), doup_core::remove::RemoveError> {
//! let report = remove(None, &RemoveRequest::new(["cargo"]), &PackageClient::new()).await?;
//! for plugin in report.plugins() {
//!   println!("{} {:?}", plugin.name(), plugin.status());
//! }
//! # Ok(())
//! # }
//! ```

use crate::lock::{self, LockError, LockReport, PackageClient};
use crate::plugin_name::{self, Rejected};
use doup_config::ConfigError;
use doup_config::file::ConfigFile;
use doup_config::repo::{DoupRepoConfigFile, DoupRepoPlugin};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::info;

/// Why plugins could not be removed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RemoveError {
  #[error("no plugins to remove were given")]
  NoPlugins,

  #[error("no doup config file found in '{}' or its parents", dir.display())]
  NoConfig { dir: PathBuf },

  #[error(transparent)]
  Config(ConfigError),

  #[error("'{plugin}' is a wasm module, only published plugins can be removed, remove it from the doup config by hand")]
  ModulePath { plugin: String },

  #[error("'{plugin}' is a platform plugin, only ecosystem plugins can be removed")]
  PlatformPlugin { plugin: String },

  #[error("'{plugin}' has a version, plugins are removed by name alone, eg: 'cargo'")]
  Version { plugin: String },

  #[error("removing the plugins would leave '{}' without an ecosystem plugin, it needs at least one", config_file.display())]
  LastEcosystem { config_file: PathBuf },

  #[error("removed the plugins from '{}' but failed to update its lock file, `doup lock` retries", config_file.display())]
  Lock { config_file: PathBuf, source: Box<LockError> },
}

/// What [`remove`] should remove & how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoveRequest {
  plugins: Vec<String>,
  dry_run: bool,
}

impl RemoveRequest {
  /// Removes `plugins`, each a wkg package name (`namespace:package`) or the short name of an official ecosystem
  /// plugin (eg: `cargo` for `doup:ecosystem-plugin-cargo`), without a version.
  pub fn new(plugins: impl IntoIterator<Item = impl Into<String>>) -> Self {
    Self { plugins: plugins.into_iter().map(Into::into).collect(), ..Self::default() }
  }

  /// Works out what would be removed but writes nothing.
  pub fn dry_run(mut self, dry_run: bool) -> Self {
    self.dry_run = dry_run;
    self
  }
}

/// Whether a plugin was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RemoveStatus {
  /// It was taken out of the config (or would be, in a dry run).
  Removed,

  /// No package ecosystem plugin of that name (see [`DoupRepoPlugin::name`]) is in the config.
  NotPresent,
}

/// A plugin [`remove`] was asked for & what came of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedPlugin {
  requested: String,
  name: String,
  plugins: Vec<String>,
  status: RemoveStatus,
}

impl RemovedPlugin {
  /// The plugin as it was asked for, eg: `cargo`.
  pub fn requested(&self) -> &str {
    &self.requested
  }

  /// Its short name, see [`DoupRepoPlugin::name`].
  pub fn name(&self) -> &str {
    &self.name
  }

  /// The `use` of every config entry it removed, eg: `doup:ecosystem-plugin-cargo@0.1`, in config order.
  /// Usually one, empty when it wasn't present.
  pub fn plugins(&self) -> &[String] {
    &self.plugins
  }

  pub fn status(&self) -> RemoveStatus {
    self.status
  }
}

/// What [`remove`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveReport {
  config_file: PathBuf,
  plugins: Vec<RemovedPlugin>,
  written: bool,
  lock: Option<LockReport>,
}

impl RemoveReport {
  /// Where the config is.
  pub fn config_file(&self) -> &Path {
    &self.config_file
  }

  /// Every plugin asked for, in the order asked.
  pub fn plugins(&self) -> &[RemovedPlugin] {
    &self.plugins
  }

  /// Whether the config was written, it's left alone in a dry run or when no plugin was present.
  pub fn written(&self) -> bool {
    self.written
  }

  /// What locking the config did after it was written, pruning the removed plugins from `doup.lock`.
  pub fn lock(&self) -> Option<&LockReport> {
    self.lock.as_ref()
  }
}

/// Removes the ecosystem plugins of `request` from the doup config found in `start_dir` (default: the current dir) or
/// its parents, like `cargo remove`, then locks the config like [`lock::lock`], dropping them from `doup.lock`.
///
/// A plugin is matched by name (see [`DoupRepoPlugin::name`]) against the config's package ecosystem plugins, whatever
/// their version, & every entry of that name is removed. Wasm module entries are never removed, even when their name
/// matches. A plugin that isn't present is reported as such. Every plugin is checked before anything is written, so
/// if one can't be removed, nothing is. A YAML config keeps its comments & formatting. Env overrides are ignored, as
/// the change is for the file.
///
/// # Errors
///
/// [`RemoveError::NoConfig`] if there's no config; [`RemoveError::ModulePath`], [`RemoveError::PlatformPlugin`] or
/// [`RemoveError::Version`] for a plugin that can't be removed; [`RemoveError::LastEcosystem`] if no ecosystem plugin
/// would be left; or any error loading or saving the config or locking.
pub async fn remove(
  start_dir: Option<&Path>,
  request: &RemoveRequest,
  packages: &PackageClient,
) -> Result<RemoveReport, RemoveError> {
  if request.plugins.is_empty() {
    return Err(RemoveError::NoPlugins);
  }
  let names = request.plugins.iter().map(|requested| name(requested)).collect::<Result<Vec<_>, _>>()?;
  let config_file = DoupRepoConfigFile::locate_file(start_dir)
    .map_err(RemoveError::Config)?
    .ok_or_else(|| RemoveError::NoConfig { dir: start_dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf) })?;
  let mut config = DoupRepoConfigFile::from_file(&config_file).map_err(RemoveError::Config)?;

  // Takes the entries of each name out of the config, remembering them so a plugin asked for twice reports the same.
  let mut taken: HashMap<String, Vec<String>> = HashMap::new();
  let mut plugins = Vec::new();
  for (requested, name) in request.plugins.iter().zip(names) {
    let removed = taken
      .entry(name.clone())
      .or_insert_with(|| {
        let (removed, kept): (Vec<_>, Vec<_>) =
          std::mem::take(&mut config.ecosystems).into_iter().partition(|plugin| is_package_named(plugin, &name));
        config.ecosystems = kept;
        removed.into_iter().map(|plugin| plugin.plugin).collect()
      })
      .clone();
    let status = if removed.is_empty() { RemoveStatus::NotPresent } else { RemoveStatus::Removed };
    plugins.push(RemovedPlugin { requested: requested.clone(), name, plugins: removed, status });
  }

  let any_removed = plugins.iter().any(|plugin| plugin.status == RemoveStatus::Removed);
  if any_removed && config.ecosystems.is_empty() {
    return Err(RemoveError::LastEcosystem { config_file });
  }

  let written = !request.dry_run && any_removed;
  let mut lock = None;
  if written {
    config.save().map_err(RemoveError::Config)?;
    info!(path = %config_file.display(), "wrote config file");
    let report = lock::lock(config_file.parent(), packages)
      .await
      .map_err(|source| RemoveError::Lock { config_file: config_file.clone(), source: Box::new(source) })?;
    lock = Some(report);
  }
  Ok(RemoveReport { config_file, plugins, written, lock })
}

/// The name (see [`DoupRepoPlugin::name`]) of the package `requested` refers to.
fn name(requested: &str) -> Result<String, RemoveError> {
  let plugin = requested.to_string();
  let expanded = plugin_name::expand(requested).map_err(|rejected| match rejected {
    Rejected::ModulePath => RemoveError::ModulePath { plugin: plugin.clone() },
    Rejected::PlatformPlugin => RemoveError::PlatformPlugin { plugin: plugin.clone() },
  })?;
  if expanded.contains('@') {
    return Err(RemoveError::Version { plugin });
  }
  Ok(DoupRepoPlugin { plugin: expanded, registry: None, with: None, network: None }.name())
}

/// Whether `plugin` is a package reference (rather than a wasm module path) named `name`.
fn is_package_named(plugin: &DoupRepoPlugin, name: &str) -> bool {
  !plugin.plugin.ends_with(".wasm") && plugin.name() == name
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::test_support::Fixture;
  use doup_config::lock::DoupLockFile;

  const CONFIG: &str = "# Comments are kept.\nplatform:\n  use: ./platform.wasm\n\necosystems:\n  # Rust\n  - use: doup:ecosystem-plugin-cargo@0.1\n  - use: test:other@1\n  - use: ./doup_ecosystem_plugin_npm.wasm\n  - use: doup:ecosystem-plugin-npm@2\n";

  fn summary(report: &RemoveReport) -> Vec<String> {
    report
      .plugins()
      .iter()
      .map(|p| format!("{} {} {:?} {:?}", p.requested(), p.name(), p.plugins(), p.status()))
      .collect()
  }

  fn locked(fixture: &Fixture) -> Vec<String> {
    let lock = DoupLockFile::load(&fixture.repo.path().join("doup.lock")).unwrap().unwrap();
    lock.packages().iter().map(|p| p.name.clone()).collect()
  }

  #[tokio::test]
  async fn removes_package_plugins_by_name_keeping_modules_and_prunes_the_lock() {
    let fixture = Fixture::new(CONFIG);
    lock::lock(Some(fixture.repo.path()), &fixture.packages).await.unwrap();
    assert_eq!(locked(&fixture), ["doup:ecosystem-plugin-cargo", "doup:ecosystem-plugin-npm", "test:other"]);

    let report = fixture.remove(RemoveRequest::new(["npm", "test:other", "missing", "npm"])).await.unwrap();
    assert_eq!(
      summary(&report),
      [
        "npm npm [\"doup:ecosystem-plugin-npm@2\"] Removed",
        "test:other test-other [\"test:other@1\"] Removed",
        "missing missing [] NotPresent",
        "npm npm [\"doup:ecosystem-plugin-npm@2\"] Removed",
      ]
    );
    assert!(report.written());
    assert_eq!(
      fixture.config(),
      "# Comments are kept.\nplatform:\n  use: ./platform.wasm\n\necosystems:\n  # Rust\n  - use: doup:ecosystem-plugin-cargo@0.1\n  - use: ./doup_ecosystem_plugin_npm.wasm\n"
    );

    let lock = report.lock().unwrap();
    assert!(lock.written());
    assert_eq!(lock.removed(), ["doup:ecosystem-plugin-npm@2.1.0", "test:other@1.0.0"]);
    assert_eq!(locked(&fixture), ["doup:ecosystem-plugin-cargo"]);
  }

  #[tokio::test]
  async fn writes_nothing_in_a_dry_run_or_when_no_plugin_is_present() {
    let fixture = Fixture::new(CONFIG);
    let report = fixture.remove(RemoveRequest::new(["cargo"]).dry_run(true)).await.unwrap();
    assert_eq!(summary(&report), ["cargo cargo [\"doup:ecosystem-plugin-cargo@0.1\"] Removed"]);
    assert!(!report.written() && report.lock().is_none());

    let report = fixture.remove(RemoveRequest::new(["missing"])).await.unwrap();
    assert_eq!(summary(&report), ["missing missing [] NotPresent"]);
    assert!(!report.written() && report.lock().is_none());
    assert_eq!(fixture.config(), CONFIG);
    assert!(!fixture.repo.path().join("doup.lock").exists());
  }

  #[tokio::test]
  async fn rejects_plugins_that_cannot_be_removed_without_writing_anything() {
    let fixture = Fixture::new(CONFIG);
    let err = fixture.remove(RemoveRequest::new(["npm", "./doup_ecosystem_plugin_npm.wasm"])).await.unwrap_err();
    assert!(matches!(err, RemoveError::ModulePath { ref plugin } if plugin.ends_with(".wasm")), "{err:?}");

    let err = fixture.remove(RemoveRequest::new(["doup:platform-plugin-github"])).await.unwrap_err();
    assert!(matches!(err, RemoveError::PlatformPlugin { .. }), "{err:?}");

    let err = fixture.remove(RemoveRequest::new(["npm", "cargo@0.1"])).await.unwrap_err();
    assert!(matches!(err, RemoveError::Version { ref plugin } if plugin == "cargo@0.1"), "{err:?}");
    assert_eq!(fixture.config(), CONFIG);

    let config = "platform: { use: ./p.wasm }\necosystems: [{ use: doup:ecosystem-plugin-cargo }]\n";
    std::fs::write(fixture.repo.path().join("doup.yaml"), config).unwrap();
    let err = fixture.remove(RemoveRequest::new(["cargo"])).await.unwrap_err();
    assert!(matches!(err, RemoveError::LastEcosystem { .. }), "{err:?}");
    assert_eq!(fixture.config(), config);
    assert!(!fixture.repo.path().join("doup.lock").exists());
  }

  #[tokio::test]
  async fn fails_without_plugins_or_a_config() {
    let fixture = Fixture::new(CONFIG);
    let err = fixture.remove(RemoveRequest::new(Vec::<String>::new())).await.unwrap_err();
    assert!(matches!(err, RemoveError::NoPlugins), "{err:?}");

    std::fs::remove_file(fixture.repo.path().join("doup.yaml")).unwrap();
    let err = fixture.remove(RemoveRequest::new(["npm"])).await.unwrap_err();
    assert!(matches!(err, RemoveError::NoConfig { .. }), "{err:?}");
  }
}

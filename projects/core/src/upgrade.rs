//! Upgrades the package plugins of a repo's doup config & re-locks them, see [`plan`].
//!
//! Upgrading is split in two, so a caller can show what would change & ask before changing anything: [`plan`]
//! resolves every plugin, then [`UpgradePlan::apply`] writes the config & its lock file.
//!
//! ```no_run
//! use doup_core::lock::PackageClient;
//! use doup_core::upgrade::{UpgradeRequest, plan};
//!
//! # async fn run() -> Result<(), doup_core::upgrade::UpgradeError> {
//! let plan = plan(None, &UpgradeRequest::new(), &PackageClient::new()).await?;
//! for plugin in plan.plugins() {
//!   println!("{} {:?} -> {:?}", plugin.name(), plugin.from(), plugin.to());
//! }
//! plan.apply()?;
//! # Ok(())
//! # }
//! ```

use crate::lock::PackageClient;
use doup_config::ConfigError;
use doup_config::file::ConfigFile;
use doup_config::lock::{DoupLockFile, LOCK_FILE_NAME};
use doup_config::repo::{DoupRepoConfigFile, DoupRepoPlugin, PackageSpec, PluginRef};
use doup_plugin_host::PluginError;
use futures::future::try_join_all;
use semver::{Comparator, Op, Version, VersionReq};
use std::path::{Path, PathBuf};
use tracing::info;

/// The namespace of the official doup plugins, which share their version with doup itself.
const OFFICIAL_NAMESPACE: &str = "doup:";

/// Why plugins could not be upgraded.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UpgradeError {
  #[error("no doup config file found in '{}' or its parents", dir.display())]
  NoConfig { dir: PathBuf },

  #[error(transparent)]
  Config(ConfigError),

  #[error("failed to upgrade plugin '{plugin}'")]
  Plugin { plugin: String, source: Box<PluginError> },
}

/// How [`plan`] should upgrade the plugins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeRequest {
  latest: bool,
}

impl UpgradeRequest {
  /// Upgrades every plugin to the highest version its requirement allows.
  pub fn new() -> Self {
    Self::default()
  }

  /// Upgrades every plugin to its latest stable version instead, rewriting any requirement that doesn't allow it.
  pub fn latest(mut self, latest: bool) -> Self {
    self.latest = latest;
    self
  }
}

/// What will happen to a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UpgradeStatus {
  /// Its version, or its requirement in the config, changes.
  Upgraded,

  /// It's already locked to the version it would be upgraded to.
  UpToDate,

  /// It's a wasm module path, which only a human can upgrade.
  Module,
}

/// A plugin of the config & what [`plan`] resolved it to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradedPlugin {
  name: String,
  from_use: String,
  to_use: String,
  from: Option<Version>,
  to: Option<Version>,
  status: UpgradeStatus,
}

impl UpgradedPlugin {
  /// Its short name, see [`DoupRepoPlugin::name`].
  pub fn name(&self) -> &str {
    &self.name
  }

  /// Its `use` in the config now, eg: `doup:ecosystem-plugin-cargo@0.1.7`.
  pub fn from_use(&self) -> &str {
    &self.from_use
  }

  /// Its `use` in the config once upgraded, eg: `doup:ecosystem-plugin-cargo@0.1.9`.
  pub fn to_use(&self) -> &str {
    &self.to_use
  }

  /// The version it's locked to now, `None` when it isn't locked or is a module.
  pub fn from(&self) -> Option<&Version> {
    self.from.as_ref()
  }

  /// The version it will be locked to, `None` for a module.
  pub fn to(&self) -> Option<&Version> {
    self.to.as_ref()
  }

  pub fn status(&self) -> UpgradeStatus {
    self.status
  }
}

/// What [`plan`] resolved, ready to be [applied](Self::apply).
#[derive(Debug, Clone)]
pub struct UpgradePlan {
  config_file: PathBuf,
  config: DoupRepoConfigFile,
  config_changed: bool,
  lock_file: PathBuf,
  lock: DoupLockFile,
  lock_changed: bool,
  plugins: Vec<UpgradedPlugin>,
}

impl UpgradePlan {
  /// Where the config is.
  pub fn config_file(&self) -> &Path {
    &self.config_file
  }

  /// Where the lock file is.
  pub fn lock_file(&self) -> &Path {
    &self.lock_file
  }

  /// Every plugin in the config, the platform first.
  pub fn plugins(&self) -> &[UpgradedPlugin] {
    &self.plugins
  }

  /// Whether applying the plan would change any file.
  pub fn has_changes(&self) -> bool {
    self.config_changed || self.lock_changed
  }

  /// The files applying the plan would write, the config before its lock file.
  pub fn changed_files(&self) -> Vec<&Path> {
    let config = self.config_changed.then_some(self.config_file.as_path());
    let lock = self.lock_changed.then_some(self.lock_file.as_path());
    config.into_iter().chain(lock).collect()
  }

  /// The official plugins (`doup:...`) that won't be compatible with doup `host` once upgraded. They share their
  /// version with doup & its plugin contract, so eg: a `0.2.x` plugin can't be loaded by doup `0.1.x`.
  pub fn incompatible_with(&self, host: &Version) -> Vec<&UpgradedPlugin> {
    self
      .plugins
      .iter()
      .filter(|plugin| plugin.to_use.starts_with(OFFICIAL_NAMESPACE))
      .filter(|plugin| plugin.to.as_ref().is_some_and(|to| !compatible(host, to)))
      .collect()
  }

  /// Writes the upgraded config, keeping a YAML config's comments & formatting, & its lock file. Files that wouldn't
  /// change are left alone.
  ///
  /// # Errors
  ///
  /// Any error writing either file.
  pub fn apply(self) -> Result<UpgradeReport, UpgradeError> {
    let mut written = Vec::new();
    if self.config_changed {
      self.config.save().map_err(UpgradeError::Config)?;
      info!(path = %self.config_file.display(), "wrote config file");
      written.push(self.config_file);
    }
    if self.lock_changed {
      self.lock.write(&self.lock_file).map_err(UpgradeError::Config)?;
      info!(path = %self.lock_file.display(), "wrote lock file");
      written.push(self.lock_file);
    }
    Ok(UpgradeReport { written })
  }
}

/// What [`UpgradePlan::apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeReport {
  written: Vec<PathBuf>,
}

impl UpgradeReport {
  /// The files written, the config before its lock file.
  pub fn written(&self) -> &[PathBuf] {
    &self.written
  }
}

/// Works out how to upgrade every package plugin of the doup config found in `start_dir` (default: the current dir)
/// or its parents, like `cargo upgrade`, downloading the new versions into the cache.
///
/// Each plugin is resolved to the highest published version its requirement allows, or with
/// [`UpgradeRequest::latest`] to its highest stable version. A plugin whose requirement is a single caret or tilde
/// version, eg: `@0.1.7`, has it raised to the version resolved (`@0.1.9`), keeping its operator & precision, so the
/// config shows what's used. Other requirements, eg: `=0.1.7` or `>=0.1, <0.3`, are only rewritten when `latest` is
/// asked for & they don't allow the latest version. Wasm module paths are left alone.
///
/// # Errors
///
/// [`UpgradeError::NoConfig`] if there's no config, or any error loading it, its lock file or resolving a plugin.
pub async fn plan(
  start_dir: Option<&Path>,
  request: &UpgradeRequest,
  packages: &PackageClient,
) -> Result<UpgradePlan, UpgradeError> {
  let config_file = DoupRepoConfigFile::locate_file(start_dir)
    .map_err(UpgradeError::Config)?
    .ok_or_else(|| UpgradeError::NoConfig { dir: start_dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf) })?;
  let mut config = DoupRepoConfigFile::from_file(&config_file).map_err(UpgradeError::Config)?;
  let lock_file = config.lock_path().unwrap_or_else(|| PathBuf::from(LOCK_FILE_NAME));
  let existing = DoupLockFile::load(&lock_file).map_err(UpgradeError::Config)?;
  let previous = existing.clone().unwrap_or_default();

  let resolved = try_join_all(config.plugins().map(|plugin| resolve(plugin, request, &previous, packages))).await?;

  let mut lock = DoupLockFile::default();
  let mut plugins = Vec::new();
  let targets = std::iter::once(&mut config.platform).chain(config.ecosystems.iter_mut());
  for (plugin, resolved) in targets.zip(resolved) {
    let Some(Resolved { to_use, from, locked }) = resolved else {
      plugins.push(UpgradedPlugin {
        name: plugin.name(),
        from_use: plugin.plugin.clone(),
        to_use: plugin.plugin.clone(),
        from: None,
        to: None,
        status: UpgradeStatus::Module,
      });
      continue;
    };
    let from_use = std::mem::replace(&mut plugin.plugin, to_use.clone());
    let status = match from.as_ref() == Some(&locked.version) && from_use == to_use {
      true => UpgradeStatus::UpToDate,
      false => UpgradeStatus::Upgraded,
    };
    plugins.push(UpgradedPlugin {
      name: plugin.name(),
      from_use,
      to_use,
      from,
      to: Some(locked.version.clone()),
      status,
    });
    let spec = package_spec(plugin)?;
    lock.insert(&spec, locked);
  }

  let config_changed = plugins.iter().any(|plugin| plugin.from_use != plugin.to_use);
  let lock_changed = match &existing {
    Some(existing) => existing != &lock,
    None => !lock.is_empty(),
  };
  Ok(UpgradePlan { config_file, config, config_changed, lock_file, lock, lock_changed, plugins })
}

/// What a package plugin was resolved to.
struct Resolved {
  to_use: String,
  from: Option<Version>,
  locked: doup_config::lock::LockedVersion,
}

/// Resolves a package plugin, `None` for a module path.
async fn resolve(
  plugin: &DoupRepoPlugin,
  request: &UpgradeRequest,
  previous: &DoupLockFile,
  packages: &PackageClient,
) -> Result<Option<Resolved>, UpgradeError> {
  let error = |source| UpgradeError::Plugin { plugin: plugin.plugin.clone(), source: Box::new(source) };
  let Some(spec) = package_spec_of(plugin)? else {
    return Ok(None);
  };
  let from = previous.find(&spec).map(|locked| locked.version.clone());

  let wanted = match request.latest {
    // `*` never matches a pre-release, so this is the latest stable version.
    true => PackageSpec { requirement: VersionReq::STAR, ..spec.clone() },
    false => spec.clone(),
  };
  let mut locked = packages.lock(&wanted).await.map_err(error)?;
  // A requirement already past the latest stable version, eg: a pre-release, is never downgraded.
  if request.latest && !spec.requirement.matches(&locked.version) && is_ahead_of(&spec.requirement, &locked.version) {
    locked = packages.lock(&spec).await.map_err(error)?;
  }

  let to_use = match plugin.plugin.split_once('@') {
    Some((name, requirement)) => match upgrade_requirement(requirement, &spec.requirement, &locked.version, request) {
      Some(requirement) => format!("{name}@{requirement}"),
      None => plugin.plugin.clone(),
    },
    None => plugin.plugin.clone(),
  };
  locked.requirement = match to_use.split_once('@') {
    Some((_, requirement)) => VersionReq::parse(requirement).map_err(|source| {
      UpgradeError::Config(ConfigError::InvalidVersionRequirement { plugin: to_use.clone(), source })
    })?,
    None => VersionReq::STAR,
  };
  Ok(Some(Resolved { to_use, from, locked }))
}

/// The requirement (as written in the config, `text`, & parsed, `requirement`) rewritten to use `version`, `None`
/// when it should be left alone. See [`plan`] for when that is.
fn upgrade_requirement(
  text: &str,
  requirement: &VersionReq,
  version: &Version,
  request: &UpgradeRequest,
) -> Option<String> {
  let raisable = match requirement.comparators.as_slice() {
    [comparator] if comparator.pre.is_empty() => Some(comparator),
    _ => None,
  };
  match raisable {
    Some(comparator)
      if matches!(comparator.op, Op::Caret | Op::Tilde) || request.latest && comparator.op == Op::Exact =>
    {
      let raised = with_version(text, comparator, version);
      (raised != text.trim() && requirement_floor(comparator) < *version).then_some(raised)
    }
    _ if request.latest && !requirement.matches(version) => Some(version.to_string()),
    _ => None,
  }
}

/// `comparator` (written as `text`) with its version replaced by `version`, keeping its operator & precision,
/// eg: `^0.1.7` → `^0.1.9` & `0.1` → `0.2`.
fn with_version(text: &str, comparator: &Comparator, version: &Version) -> String {
  let text = text.trim();
  let operator = &text[..text.len() - text.trim_start_matches(['^', '~', '=']).len()];
  let version = match (comparator.minor, comparator.patch) {
    (None, _) => version.major.to_string(),
    (Some(_), None) => format!("{}.{}", version.major, version.minor),
    (Some(_), Some(_)) => version.to_string(),
  };
  format!("{operator}{version}")
}

/// The lowest version `comparator` allows, treating missing parts as `0`.
fn requirement_floor(comparator: &Comparator) -> Version {
  let mut floor = Version::new(comparator.major, comparator.minor.unwrap_or(0), comparator.patch.unwrap_or(0));
  floor.pre = comparator.pre.clone();
  floor
}

/// Whether `requirement` only allows versions above `version`.
fn is_ahead_of(requirement: &VersionReq, version: &Version) -> bool {
  requirement.comparators.iter().any(|comparator| {
    matches!(comparator.op, Op::Exact | Op::Greater | Op::GreaterEq | Op::Tilde | Op::Caret | Op::Wildcard)
      && requirement_floor(comparator) > *version
  })
}

/// Whether doup `host` can load an official plugin of `version`, by cargo's rules: the same major version, or for
/// `0.x` the same minor version (& for `0.0.x` the same patch).
fn compatible(host: &Version, version: &Version) -> bool {
  match (host.major, host.minor) {
    (0, 0) => version.major == 0 && version.minor == 0 && version.patch == host.patch,
    (0, minor) => version.major == 0 && version.minor == minor,
    (major, _) => version.major == major,
  }
}

/// The package spec of `plugin`, `None` for a module path.
fn package_spec_of(plugin: &DoupRepoPlugin) -> Result<Option<PackageSpec<'_>>, UpgradeError> {
  match plugin.reference() {
    Ok(PluginRef::Package(spec)) => Ok(Some(spec)),
    Ok(PluginRef::Module(_)) => Ok(None),
    Err(source) => Err(UpgradeError::Plugin {
      plugin: plugin.plugin.clone(),
      source: Box::new(PluginError::InvalidReference { plugin: plugin.plugin.clone(), source: source.into() }),
    }),
  }
}

/// The package spec of `plugin`, which is known to be a package.
fn package_spec(plugin: &DoupRepoPlugin) -> Result<PackageSpec<'_>, UpgradeError> {
  package_spec_of(plugin)?.ok_or_else(|| UpgradeError::Plugin {
    plugin: plugin.plugin.clone(),
    source: Box::new(PluginError::InvalidReference {
      plugin: plugin.plugin.clone(),
      source: "expected a package reference".into(),
    }),
  })
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::test_support::Fixture;

  const CONFIG: &str = "# Comments are kept.\nplatform:\n  use: ./platform.wasm\n\necosystems:\n  # Rust\n  - use: doup:ecosystem-plugin-cargo@0.1.0\n  - use: doup:ecosystem-plugin-npm\n  - use: test:other@=1.0.0\n";

  impl Fixture {
    async fn upgrade(&self, request: UpgradeRequest) -> Result<UpgradePlan, UpgradeError> {
      plan(Some(self.repo.path()), &request, &self.packages).await
    }
  }

  fn summary(plan: &UpgradePlan) -> Vec<String> {
    let version = |version: Option<&Version>| version.map_or("-".to_string(), Version::to_string);
    plan
      .plugins()
      .iter()
      .map(|p| format!("{} {} {} {:?}", p.to_use(), version(p.from()), version(p.to()), p.status()))
      .collect()
  }

  fn lock_versions(plan: &UpgradePlan) -> Vec<String> {
    let lock = DoupLockFile::load(plan.lock_file()).unwrap().unwrap();
    lock
      .packages()
      .iter()
      .flat_map(|p| p.versions.iter().map(move |v| format!("{}@{} {}", p.name, v.requirement, v.version)))
      .collect()
  }

  fn requirement(text: &str, version: &str, latest: bool) -> Option<String> {
    let request = UpgradeRequest::new().latest(latest);
    upgrade_requirement(text, &VersionReq::parse(text).unwrap(), &Version::parse(version).unwrap(), &request)
  }

  #[test]
  fn raises_single_caret_or_tilde_requirements_keeping_their_style() {
    assert_eq!(requirement("0.1.7", "0.1.9", false).as_deref(), Some("0.1.9"));
    assert_eq!(requirement("^0.1.7", "0.1.9", false).as_deref(), Some("^0.1.9"));
    assert_eq!(requirement("~1.2.0", "1.2.4", false).as_deref(), Some("~1.2.4"));
    assert_eq!(requirement("0.1", "0.1.9", false), None);
    assert_eq!(requirement("0.1.9", "0.1.9", false), None);
    assert_eq!(requirement("=0.1.7", "0.1.7", false), None);
    assert_eq!(requirement(">=0.1, <0.3", "0.2.1", false), None);
    assert_eq!(requirement("^0.2.0-beta.1", "0.2.0-beta.2", false), None);
  }

  #[test]
  fn latest_rewrites_requirements_that_do_not_allow_it() {
    assert_eq!(requirement("0.1.7", "0.2.0", true).as_deref(), Some("0.2.0"));
    assert_eq!(requirement("0.1", "0.2.0", true).as_deref(), Some("0.2"));
    assert_eq!(requirement("=0.1.7", "0.2.0", true).as_deref(), Some("=0.2.0"));
    assert_eq!(requirement(">=0.1, <0.2", "0.2.0", true).as_deref(), Some("0.2.0"));
    assert_eq!(requirement(">=0.1", "0.2.0", true), None);
    assert_eq!(requirement("*", "0.2.0", true), None);
  }

  #[tokio::test]
  async fn upgrades_within_requirements_raising_them_and_relocking() {
    let fixture = Fixture::new(CONFIG);
    fixture.publish("doup", "ecosystem-plugin-cargo", "0.1.2");
    fixture.publish("doup", "ecosystem-plugin-cargo", "0.2.0");
    fixture.publish("test", "other", "1.0.1");
    crate::lock::lock(Some(fixture.repo.path()), &fixture.packages).await.unwrap();
    fixture.publish("doup", "ecosystem-plugin-npm", "2.2.0");

    let plan = fixture.upgrade(UpgradeRequest::new()).await.unwrap();
    assert_eq!(
      summary(&plan),
      [
        "./platform.wasm - - Module",
        "doup:ecosystem-plugin-cargo@0.1.2 0.1.2 0.1.2 Upgraded",
        "doup:ecosystem-plugin-npm 2.1.0 2.2.0 Upgraded",
        "test:other@=1.0.0 1.0.0 1.0.0 UpToDate",
      ]
    );
    assert!(plan.has_changes());
    assert_eq!(plan.changed_files(), [plan.config_file(), plan.lock_file()]);
    let report = plan.clone().apply().unwrap();
    assert_eq!(report.written(), [plan.config_file(), plan.lock_file()]);
    assert_eq!(fixture.config(), CONFIG.replace("cargo@0.1.0", "cargo@0.1.2"));
    assert_eq!(
      lock_versions(&plan),
      ["doup:ecosystem-plugin-cargo@^0.1.2 0.1.2", "doup:ecosystem-plugin-npm@* 2.2.0", "test:other@=1.0.0 1.0.0"]
    );

    let plan = fixture.upgrade(UpgradeRequest::new()).await.unwrap();
    assert!(!plan.has_changes());
    assert!(plan.apply().unwrap().written().is_empty());
  }

  #[tokio::test]
  async fn latest_upgrades_past_requirements_to_the_latest_stable_version() {
    let fixture = Fixture::new(CONFIG);
    fixture.publish("doup", "ecosystem-plugin-cargo", "0.2.0");
    fixture.publish("doup", "ecosystem-plugin-cargo", "0.3.0-beta.1");
    fixture.publish("test", "other", "2.0.0");

    let plan = fixture.upgrade(UpgradeRequest::new().latest(true)).await.unwrap();
    assert_eq!(
      summary(&plan),
      [
        "./platform.wasm - - Module",
        "doup:ecosystem-plugin-cargo@0.2.0 - 0.2.0 Upgraded",
        "doup:ecosystem-plugin-npm - 2.1.0 Upgraded",
        "test:other@=2.0.0 - 2.0.0 Upgraded",
      ]
    );
    let names = |plugins: Vec<&UpgradedPlugin>| plugins.iter().map(|p| p.name().to_string()).collect::<Vec<_>>();
    assert_eq!(names(plan.incompatible_with(&Version::new(0, 1, 7))), ["cargo", "npm"]);
    assert_eq!(names(plan.incompatible_with(&Version::new(0, 2, 1))), ["npm"]);

    plan.clone().apply().unwrap();
    assert_eq!(
      lock_versions(&plan),
      ["doup:ecosystem-plugin-cargo@^0.2.0 0.2.0", "doup:ecosystem-plugin-npm@* 2.1.0", "test:other@=2.0.0 2.0.0"]
    );
  }

  #[tokio::test]
  async fn latest_keeps_requirements_ahead_of_the_latest_stable_version() {
    let fixture = Fixture::new(
      "platform:\n  use: ./platform.wasm\necosystems:\n  - use: doup:ecosystem-plugin-cargo@0.3.0-beta.1\n",
    );
    fixture.publish("doup", "ecosystem-plugin-cargo", "0.2.0");
    fixture.publish("doup", "ecosystem-plugin-cargo", "0.3.0-beta.1");
    let plan = fixture.upgrade(UpgradeRequest::new().latest(true)).await.unwrap();
    assert_eq!(summary(&plan)[1], "doup:ecosystem-plugin-cargo@0.3.0-beta.1 - 0.3.0-beta.1 Upgraded");
  }

  #[tokio::test]
  async fn fails_without_a_config() {
    let fixture = Fixture::new(CONFIG);
    std::fs::remove_file(fixture.repo.path().join("doup.yaml")).unwrap();
    let err = fixture.upgrade(UpgradeRequest::new()).await.unwrap_err();
    assert!(matches!(err, UpgradeError::NoConfig { .. }), "{err:?}");
  }
}

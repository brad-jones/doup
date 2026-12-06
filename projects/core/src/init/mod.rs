//! The guts of `doup init`, which sets up a repo to have its dependencies updated by doup, see [`discover`] & [`write()`].
//!
//! It knows the official plugins: which platform a repo's origin is on (see [`platform::PLATFORMS`]), which
//! ecosystems its manifests belong to (see [`ecosystem::ECOSYSTEMS`]) & how to run doup in each platform's CI. Asking
//! the user to confirm or change what it found is left to the caller.
//!
//! ```no_run
//! use doup_config::bot::GitBackendKind;
//! use doup_core::init::{InitPlan, discover, platform::Platform, platform::github::GithubSettings, write};
//! use doup_core::lock::PackageClient;
//! use std::path::Path;
//!
//! # async fn run() -> Result<(), doup_core::init::InitError> {
//! let discovery = discover(Path::new("."), GitBackendKind::default()).await?;
//! let ecosystems = discovery.ecosystems().iter().map(|detected| detected.info()).collect();
//! let plan = InitPlan { platform: Platform::Github(GithubSettings::new("brad-jones/doup")), ecosystems };
//! let report = write(&discovery, &plan, &PackageClient::new()).await?;
//! println!("wrote {}", report.config_file().display());
//! # Ok(())
//! # }
//! ```

pub mod ecosystem;
pub mod platform;
pub mod schedule;

use crate::lock::{self, LockError, LockReport, PackageClient};
use crate::updater::git_for;
use doup_config::ConfigError;
use doup_config::bot::GitBackendKind;
use doup_config::file::ConfigFile;
use doup_config::repo::{DoupRepoConfigFile, PackageSpec};
use doup_git::{GitError, RemoteLocation, redact_url, remote_location};
use doup_plugin_host::PluginError;
use ecosystem::{DetectedEcosystem, EcosystemInfo};
use futures::future::try_join_all;
use platform::{Platform, PlatformInfo};
use semver::{Version, VersionReq};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use tracing::debug;

/// The version of doup, which the files written pin the GitHub Action & the schema to.
pub(crate) const DOUP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The name of the config file written, at the root of the repo.
pub const CONFIG_FILE_NAME: &str = "doup.yaml";

/// Why a repo could not be set up.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InitError {
  #[error("'{}' is not inside a git repo, run doup init in a checkout of the repo to set up", path.display())]
  NotARepo { path: PathBuf },

  #[error("failed to read the git repo")]
  Git(#[source] GitError),

  #[error(transparent)]
  Config(ConfigError),

  #[error("no ecosystem plugins were chosen, doup needs at least one")]
  NoEcosystems,

  #[error("failed to resolve the latest version of plugin '{plugin}'")]
  Plugin { plugin: String, source: Box<PluginError> },

  #[error("the doup config written for the answers given is invalid, this is a bug in doup")]
  InvalidConfig(#[source] ConfigError),

  #[error("failed to {action} '{}'", path.display())]
  Io { action: &'static str, path: PathBuf, source: std::io::Error },

  #[error("wrote '{}' but failed to lock its plugins, `doup lock` retries", config_file.display())]
  Lock { config_file: PathBuf, source: Box<LockError> },
}

/// What [`discover`] found out about a repo, the defaults for the questions `doup init` asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
  root: PathBuf,
  origin: Option<String>,
  location: Option<RemoteLocation>,
  platform: Option<&'static PlatformInfo>,
  ecosystems: Vec<DetectedEcosystem>,
  existing_config: Option<PathBuf>,
}

impl Discovery {
  /// Looks around the checkout at `root`, whose `origin` remote is `origin`.
  fn scan(root: PathBuf, origin: Option<String>) -> Result<Self, InitError> {
    let location = origin.as_deref().and_then(remote_location);
    let platform = location.as_ref().and_then(platform::detect);
    let ecosystems = ecosystem::discover(&root);
    let existing_config = DoupRepoConfigFile::locate_file(Some(&root)).map_err(InitError::Config)?;
    debug!(root = %root.display(), ?platform, ecosystems = ecosystems.len(), "discovered the repo to init");
    Ok(Self { root, origin: origin.as_deref().map(redact_url), location, platform, ecosystems, existing_config })
  }

  /// The top of the repo's working tree, where the config is written.
  pub fn root(&self) -> &Path {
    &self.root
  }

  /// The repo's `origin` remote, with any password removed. `None` when it has none.
  pub fn origin(&self) -> Option<&str> {
    self.origin.as_deref()
  }

  /// The host & path of [`Self::origin`], `None` when it's not an HTTP(S) or SSH URL.
  pub fn location(&self) -> Option<&RemoteLocation> {
    self.location.as_ref()
  }

  /// The platform detected from the host of [`Self::origin`].
  pub fn platform(&self) -> Option<&'static PlatformInfo> {
    self.platform
  }

  /// Every ecosystem whose manifests were found in the repo.
  pub fn ecosystems(&self) -> &[DetectedEcosystem] {
    &self.ecosystems
  }

  /// The repo's doup config, if it already has one.
  pub fn existing_config(&self) -> Option<&Path> {
    self.existing_config.as_deref()
  }
}

/// Finds the git repo checked out at, or above, `dir` with `git_backend` & looks around it: which platform its origin
/// is on, which ecosystems it uses & whether it already has a doup config.
///
/// # Errors
///
/// [`InitError::NotARepo`] when `dir` isn't inside a git repo's working tree, or any other error reading it.
pub async fn discover(dir: &Path, git_backend: GitBackendKind) -> Result<Discovery, InitError> {
  let (root, origin) = match git_for(git_backend).discover_local(dir).await {
    Ok(local) => (local.root().to_path_buf(), Some(local.origin().to_owned())),
    Err(GitError::NoOrigin { path }) => (path, None),
    Err(GitError::NotARepo { path }) => return Err(InitError::NotARepo { path }),
    Err(err) => return Err(InitError::Git(err)),
  };
  match tokio::task::spawn_blocking(move || Discovery::scan(root, origin)).await {
    Ok(discovery) => discovery,
    Err(err) => std::panic::resume_unwind(err.into_panic()),
  }
}

/// What to set the repo up with, as the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitPlan {
  pub platform: Platform,

  /// At least one is needed. Any given twice are only added once.
  pub ecosystems: Vec<&'static EcosystemInfo>,
}

/// What [`write()`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitReport {
  config_file: PathBuf,
  replaced_config: Option<PathBuf>,
  plugins: Vec<String>,
  ci_files: Vec<PathBuf>,
  lock: LockReport,
}

impl InitReport {
  /// The config written.
  pub fn config_file(&self) -> &Path {
    &self.config_file
  }

  /// The existing config that was removed as it has another name than [`Self::config_file`], eg: `doup.json`.
  pub fn replaced_config(&self) -> Option<&Path> {
    self.replaced_config.as_deref()
  }

  /// The `use` of every plugin in the config, the platform first, eg: `doup:platform-plugin-github@0.1.7`.
  pub fn plugins(&self) -> &[String] {
    &self.plugins
  }

  /// The CI files written.
  pub fn ci_files(&self) -> &[PathBuf] {
    &self.ci_files
  }

  /// What locking the config did.
  pub fn lock(&self) -> &LockReport {
    &self.lock
  }
}

/// Writes the doup config of `plan` (& the CI files of its platform) into the repo of `discovery`, then locks its
/// plugins into `doup.lock`, like [`lock::lock`].
///
/// Every plugin is pinned to its latest published version, as `doup add` does. Plugins are resolved & the config
/// validated before anything is written, so if either fails, nothing is. An existing config is replaced, even one by
/// another name, eg: `doup.json`, as is an existing CI file.
///
/// # Errors
///
/// [`InitError::NoEcosystems`] without ecosystems, or any error resolving a plugin, writing a file or locking.
pub async fn write(discovery: &Discovery, plan: &InitPlan, packages: &PackageClient) -> Result<InitReport, InitError> {
  let mut ecosystems: Vec<&EcosystemInfo> = Vec::new();
  for info in &plan.ecosystems {
    if !ecosystems.iter().any(|added| added.name == info.name) {
      ecosystems.push(info);
    }
  }
  if ecosystems.is_empty() {
    return Err(InitError::NoEcosystems);
  }

  // Resolves every plugin before writing anything.
  let names: Vec<String> =
    std::iter::once(plan.platform.info().package()).chain(ecosystems.iter().map(|info| info.package())).collect();
  let versions = try_join_all(names.iter().map(|name| latest(name, packages))).await?;
  let plugins: Vec<String> = names.iter().zip(versions).map(|(name, version)| format!("{name}@{version}")).collect();

  let config = render_config(&plan.platform, &plugins[0], &plugins[1..]);
  DoupRepoConfigFile::from_yaml(&config).map_err(InitError::InvalidConfig)?;

  let root = discovery.root();
  let config_file = root.join(CONFIG_FILE_NAME);
  write_file(&config_file, &config)?;
  let replaced_config = discovery.existing_config().filter(|existing| *existing != config_file).map(Path::to_path_buf);
  if let Some(existing) = &replaced_config {
    std::fs::remove_file(existing).map_err(|source| InitError::Io {
      action: "remove",
      path: existing.clone(),
      source,
    })?;
  }
  let mut ci_files = Vec::new();
  for file in plan.platform.ci_files() {
    let path = root.join(&file.path);
    write_file(&path, &file.contents)?;
    ci_files.push(path);
  }

  let lock = lock::lock(Some(root), packages)
    .await
    .map_err(|source| InitError::Lock { config_file: config_file.clone(), source: Box::new(source) })?;
  Ok(InitReport { config_file, replaced_config, plugins, ci_files, lock })
}

/// The highest published version of the plugin package `name`.
async fn latest(name: &str, packages: &PackageClient) -> Result<Version, InitError> {
  let spec = PackageSpec { name, requirement: VersionReq::STAR, registry: None };
  let locked = packages
    .lock(&spec)
    .await
    .map_err(|source| InitError::Plugin { plugin: name.to_owned(), source: Box::new(source) })?;
  Ok(locked.version)
}

fn write_file(path: &Path, contents: &str) -> Result<(), InitError> {
  let error = |source| InitError::Io { action: "write", path: path.to_path_buf(), source };
  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent).map_err(error)?;
  }
  std::fs::write(path, contents).map_err(error)
}

/// The doup config for `platform`, using the plugins given (eg: `doup:ecosystem-plugin-cargo@0.1.7`), with comments
/// to help a new user find their way around it.
fn render_config(platform: &Platform, platform_plugin: &str, ecosystem_plugins: &[String]) -> String {
  let mut out = String::new();
  out.push_str("# The doup config of this repo, see https://github.com/brad-jones/doup\n");
  let _ = writeln!(
    out,
    "$schema: https://raw.githubusercontent.com/brad-jones/doup/v{DOUP_VERSION}/schemas/repo.schema.json\n"
  );

  let shared = platform.shared_with();
  if !shared.is_empty() {
    out.push_str(
      "# Shared with every plugin. Secrets are referenced as ${secret:NAME}, plugins only ever see a placeholder.\n",
    );
    out.push_str("with:\n");
    render_with(&mut out, "  ", &shared);
    out.push('\n');
  }

  out.push_str("# Where doup opens pull requests with the updates it finds.\nplatform:\n");
  let _ = writeln!(out, "  use: {}", yaml_scalar(platform_plugin));
  let with = platform.with();
  if !with.is_empty() {
    out.push_str("  with:\n");
    render_with(&mut out, "    ", &with);
  }

  out.push_str(
    "\n# The kinds of dependencies doup keeps up to date, `doup add` & `doup remove` change them.\necosystems:\n",
  );
  for plugin in ecosystem_plugins {
    let _ = writeln!(out, "  - use: {}", yaml_scalar(plugin));
  }
  out
}

fn render_with(out: &mut String, indent: &str, with: &[(&str, String)]) {
  for (key, value) in with {
    let _ = writeln!(out, "{indent}{key}: {}", yaml_scalar(value));
  }
}

/// `value` as a YAML scalar: as is when it reads back as the same string, else quoted.
pub(crate) fn yaml_scalar(value: &str) -> String {
  let safe_char =
    |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '@' | ':' | '$' | '{' | '}' | '+' | '-');
  let plain = value.chars().all(safe_char)
    && value.starts_with(|c: char| c.is_ascii_alphabetic() || c == '$')
    && !value.ends_with(':')
    && !matches!(
      value.to_ascii_lowercase().as_str(),
      "true" | "false" | "yes" | "no" | "on" | "off" | "y" | "n" | "null"
    );
  match plain {
    true => value.to_owned(),
    false => serde_json::Value::String(value.to_owned()).to_string(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::test_support::Fixture;
  use doup_config::lock::DoupLockFile;
  use platform::github::{ActionsAuth, GithubActions, GithubSettings, WORKFLOW_PATH};
  use schedule::Schedule;
  use std::process::Command;
  use tempfile::TempDir;

  fn cargo() -> &'static EcosystemInfo {
    &ecosystem::ECOSYSTEMS[0]
  }

  fn github_plan(actions: Option<GithubActions>) -> InitPlan {
    InitPlan {
      platform: Platform::Github(GithubSettings { actions, ..GithubSettings::new("brad-jones/doup") }),
      ecosystems: vec![cargo(), cargo()],
    }
  }

  /// A repo with a `doup.yaml` & the official plugins published.
  fn fixture() -> (Fixture, Discovery) {
    let fixture = Fixture::new("platform: { use: ./old.wasm }\necosystems: [{ use: ./old.wasm }]\n");
    fixture.publish("doup", "platform-plugin-github", "0.1.0");
    fixture.publish("doup", "platform-plugin-github", "0.2.3");
    std::fs::write(fixture.repo.path().join("Cargo.toml"), "").unwrap();
    let discovery =
      Discovery::scan(fixture.repo.path().to_path_buf(), Some("git@github.com:brad-jones/doup.git".into())).unwrap();
    (fixture, discovery)
  }

  #[test]
  fn scans_the_repo_for_defaults() {
    let (fixture, discovery) = fixture();
    assert_eq!(discovery.root(), fixture.repo.path());
    assert_eq!(discovery.platform().map(|info| info.name), Some("github"));
    assert_eq!(discovery.location().map(|location| location.path.as_str()), Some("brad-jones/doup"));
    assert_eq!(discovery.ecosystems().iter().map(|e| e.info().name).collect::<Vec<_>>(), ["cargo"]);
    assert_eq!(discovery.existing_config(), Some(fixture.repo.path().join("doup.yaml").as_path()));

    let discovery =
      Discovery::scan(fixture.repo.path().to_path_buf(), Some("https://u:secret@git.example.com/a/b".into()));
    let discovery = discovery.unwrap();
    assert_eq!(discovery.origin(), Some("https://u@git.example.com/a/b"));
    assert_eq!(discovery.platform(), None);
  }

  #[tokio::test]
  async fn writes_a_pinned_config_its_lock_and_the_ci_files() {
    let (fixture, discovery) = fixture();
    let actions = GithubActions { schedule: Schedule::Hourly, timezone: None, auth: ActionsAuth::DefaultToken };
    let report = write(&discovery, &github_plan(Some(actions)), &fixture.packages).await.unwrap();

    assert_eq!(report.plugins(), ["doup:platform-plugin-github@0.2.3", "doup:ecosystem-plugin-cargo@0.1.0"]);
    assert_eq!(report.replaced_config(), None);
    assert_eq!(
      fixture.config(),
      format!(
        "# The doup config of this repo, see https://github.com/brad-jones/doup
$schema: https://raw.githubusercontent.com/brad-jones/doup/v{DOUP_VERSION}/schemas/repo.schema.json

# Shared with every plugin. Secrets are referenced as ${{secret:NAME}}, plugins only ever see a placeholder.
with:
  github_token: ${{secret:github_token}}

# Where doup opens pull requests with the updates it finds.
platform:
  use: doup:platform-plugin-github@0.2.3
  with:
    repository: brad-jones/doup

# The kinds of dependencies doup keeps up to date, `doup add` & `doup remove` change them.
ecosystems:
  - use: doup:ecosystem-plugin-cargo@0.1.0
"
      )
    );

    let workflow = fixture.repo.path().join(WORKFLOW_PATH);
    assert_eq!(report.ci_files(), std::slice::from_ref(&workflow));
    assert!(std::fs::read_to_string(workflow).unwrap().contains("pull-requests: write"));

    assert!(report.lock().written());
    let locked: Vec<_> = report.lock().plugins().iter().map(|p| format!("{}={}", p.plugin(), p.version())).collect();
    assert_eq!(locked, ["doup:platform-plugin-github@0.2.3=0.2.3", "doup:ecosystem-plugin-cargo@0.1.0=0.1.0"]);
    assert!(DoupLockFile::load(report.lock().lock_file()).unwrap().is_some());
  }

  #[tokio::test]
  async fn replaces_a_config_of_another_name() {
    let (fixture, _) = fixture();
    std::fs::remove_file(fixture.repo.path().join("doup.yaml")).unwrap();
    let json = fixture.repo.path().join("doup.json");
    std::fs::write(&json, r#"{"platform":{"use":"./p.wasm"},"ecosystems":[{"use":"./e.wasm"}]}"#).unwrap();
    let discovery = Discovery::scan(fixture.repo.path().to_path_buf(), None).unwrap();
    assert_eq!(discovery.existing_config(), Some(json.as_path()));

    let report = write(&discovery, &github_plan(None), &fixture.packages).await.unwrap();
    assert_eq!(report.replaced_config(), Some(json.as_path()));
    assert!(!json.exists());
    assert!(report.ci_files().is_empty());
    assert!(!fixture.repo.path().join(WORKFLOW_PATH).exists());
    DoupRepoConfigFile::from_file(report.config_file()).unwrap();
  }

  #[tokio::test]
  async fn writes_nothing_when_a_plugin_cannot_be_resolved() {
    let (fixture, discovery) = fixture();
    let before = fixture.config();
    let plan = InitPlan { ecosystems: vec![], ..github_plan(None) };
    assert!(matches!(write(&discovery, &plan, &fixture.packages).await, Err(InitError::NoEcosystems)));

    static MISSING: EcosystemInfo = EcosystemInfo { name: "missing", label: "Missing", manifests: &[] };
    let plan = InitPlan { ecosystems: vec![cargo(), &MISSING], ..github_plan(None) };
    let err = write(&discovery, &plan, &fixture.packages).await.unwrap_err();
    assert!(
      matches!(err, InitError::Plugin { ref plugin, .. } if plugin == "doup:ecosystem-plugin-missing"),
      "{err:?}"
    );
    assert_eq!(fixture.config(), before);
    assert!(!fixture.repo.path().join("doup.lock").exists());
  }

  #[test]
  fn quotes_scalars_only_when_needed() {
    for value in ["brad-jones/doup", "${secret:github_token}", "https://api.github.com", "doup:x@0.1.7", "Etc/GMT+10"] {
      assert_eq!(yaml_scalar(value), value);
    }
    for (value, quoted) in
      [("", "\"\""), ("true", "\"true\""), ("1.0", "\"1.0\""), ("a b", "\"a b\""), ("a:", "\"a:\"")]
    {
      assert_eq!(yaml_scalar(value), quoted);
    }
  }

  #[tokio::test]
  async fn discovers_the_repo_from_any_of_its_dirs() {
    let repo = TempDir::new().unwrap();
    let git =
      |args: &[&str]| assert!(Command::new("git").current_dir(repo.path()).args(args).status().unwrap().success());
    git(&["init", "-q"]);
    let sub = repo.path().join("sub");
    std::fs::create_dir(&sub).unwrap();

    let discovery = discover(&sub, GitBackendKind::GitCli).await.unwrap();
    assert_eq!(discovery.root().canonicalize().unwrap(), repo.path().canonicalize().unwrap());
    assert_eq!((discovery.origin(), discovery.platform()), (None, None));

    git(&["remote", "add", "origin", "https://github.com/brad-jones/doup.git"]);
    let discovery = discover(&sub, GitBackendKind::GitCli).await.unwrap();
    assert_eq!(discovery.platform().map(|info| info.name), Some("github"));

    let outside = TempDir::new().unwrap();
    let err = discover(outside.path(), GitBackendKind::GitCli).await.unwrap_err();
    assert!(matches!(err, InitError::NotARepo { .. }), "{err:?}");
  }
}

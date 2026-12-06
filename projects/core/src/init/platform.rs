//! The official platform plugins `doup init` can set up, how it spots them from a repo's origin, & what each needs.

pub mod github;

use crate::plugin_name;
use doup_git::RemoteLocation;
use github::GithubSettings;
use std::path::PathBuf;

/// Which official platform plugin a [`PlatformInfo`] is, so callers can ask each platform its own questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlatformKind {
  Github,
}

/// An official platform plugin, & the hosts whose repos it's detected for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformInfo {
  pub kind: PlatformKind,

  /// The plugin's short name, eg: `github` for `doup:platform-plugin-github`.
  pub name: &'static str,

  /// What it's called to humans, eg: `GitHub`.
  pub label: &'static str,

  /// The (lowercase) hosts of origins it's detected for. A self hosted instance is never assumed to be any platform,
  /// the user picks the platform for it.
  pub hosts: &'static [&'static str],
}

impl PlatformInfo {
  /// The plugin's package, eg: `doup:platform-plugin-github`.
  pub fn package(&self) -> String {
    plugin_name::official_platform(self.name)
  }
}

/// Every official platform plugin. A new one takes an entry here, a [`PlatformKind`] & a [`Platform`] variant.
pub const PLATFORMS: &[PlatformInfo] =
  &[PlatformInfo { kind: PlatformKind::Github, name: "github", label: "GitHub", hosts: &[github::DEFAULT_HOST] }];

/// The platform of [`PLATFORMS`] whose hosts include the host of `origin`, if any.
pub fn detect(origin: &RemoteLocation) -> Option<&'static PlatformInfo> {
  PLATFORMS.iter().find(|info| info.hosts.iter().any(|host| host.eq_ignore_ascii_case(&origin.host)))
}

/// A platform plugin & every setting `doup init` asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Platform {
  Github(GithubSettings),
}

/// A file a platform wants written, eg: a CI workflow that runs doup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiFile {
  /// Relative to the repo's root.
  pub path: PathBuf,
  pub contents: String,
}

/// A secret a local run of doup needs, eg: the token to reach the platform's API with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSecret {
  /// The name the config references it by, as `${secret:NAME}`.
  pub name: &'static str,

  /// The only destinations it may be sent to.
  pub hosts: Vec<String>,
}

impl Platform {
  pub fn kind(&self) -> PlatformKind {
    match self {
      Self::Github(_) => PlatformKind::Github,
    }
  }

  /// The platform's entry in [`PLATFORMS`].
  pub fn info(&self) -> &'static PlatformInfo {
    let kind = self.kind();
    // Every kind has an entry, see `every_kind_has_an_entry`.
    PLATFORMS.iter().find(|info| info.kind == kind).unwrap_or(&PLATFORMS[0])
  }

  /// Entries of the config's top-level `with`, shared with every plugin, eg: a token the ecosystems use too.
  pub(crate) fn shared_with(&self) -> Vec<(&'static str, String)> {
    match self {
      Self::Github(settings) => settings.shared_with(),
    }
  }

  /// Entries of the platform plugin's own `with`.
  pub(crate) fn with(&self) -> Vec<(&'static str, String)> {
    match self {
      Self::Github(settings) => settings.with(),
    }
  }

  /// The CI files that run doup on the platform, none when CI wasn't asked for.
  pub fn ci_files(&self) -> Vec<CiFile> {
    match self {
      Self::Github(settings) => settings.ci_files(),
    }
  }

  /// The secret a local run (eg: a dry run) needs to reach the platform.
  pub fn local_secret(&self) -> Option<LocalSecret> {
    match self {
      Self::Github(settings) => Some(settings.local_secret()),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use doup_git::remote_location;

  #[test]
  fn detects_platforms_by_the_host_of_the_origin_only() {
    let detected = |url: &str| detect(&remote_location(url).unwrap()).map(|info| info.name);
    assert_eq!(detected("git@github.com:brad-jones/doup.git"), Some("github"));
    assert_eq!(detected("https://GitHub.com/brad-jones/doup"), Some("github"));
    for url in ["https://github.example.com/a/b", "https://gitlab.com/a/b", "git@codeberg.org:a/b.git"] {
      assert_eq!(detected(url), None, "{url}");
    }
  }

  #[test]
  fn every_kind_has_an_entry() {
    let platform = Platform::Github(GithubSettings::new("a/b"));
    assert_eq!(platform.info().kind, platform.kind());
    assert_eq!(platform.info().package(), "doup:platform-plugin-github");
  }
}

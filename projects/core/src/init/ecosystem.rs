//! The official ecosystem plugins `doup init` can suggest, & how it spots them in a repo.

use crate::plugin_name;
use ignore::WalkBuilder;
use std::path::{Path, PathBuf};
use tracing::debug;

/// An official ecosystem plugin, & the files that give away a repo uses its ecosystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EcosystemInfo {
  /// The plugin's short name, eg: `cargo` for `doup:ecosystem-plugin-cargo`.
  pub name: &'static str,

  /// What it's called to humans, eg: `Rust (Cargo)`.
  pub label: &'static str,

  /// The names of the manifest files whose presence anywhere in a repo suggests the plugin, eg: `Cargo.toml`.
  pub manifests: &'static [&'static str],
}

impl EcosystemInfo {
  /// The plugin's package, eg: `doup:ecosystem-plugin-cargo`.
  pub fn package(&self) -> String {
    plugin_name::official_ecosystem(self.name)
  }
}

/// Every official ecosystem plugin. Publishing a new one only takes a new entry here for `doup init` to suggest it.
pub const ECOSYSTEMS: &[EcosystemInfo] =
  &[EcosystemInfo { name: "cargo", label: "Rust (Cargo)", manifests: &["Cargo.toml"] }];

/// An ecosystem found in a repo, & the manifests that gave it away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedEcosystem {
  info: &'static EcosystemInfo,
  manifests: Vec<PathBuf>,
}

impl DetectedEcosystem {
  pub fn info(&self) -> &'static EcosystemInfo {
    self.info
  }

  /// The manifests found, relative to the repo's root, the shallowest first.
  pub fn manifests(&self) -> &[PathBuf] {
    &self.manifests
  }
}

/// The ecosystems of [`ECOSYSTEMS`] used beneath `root`, in catalog order.
///
/// `.git` is skipped & `.gitignore` files are honoured, like the plugins do when they discover dependencies.
/// Detection is best effort, anything that can't be read is skipped.
pub fn discover(root: &Path) -> Vec<DetectedEcosystem> {
  let walker = WalkBuilder::new(root)
    .hidden(false)
    .parents(false)
    .ignore(false)
    .git_global(false)
    .git_exclude(false)
    .require_git(false)
    .filter_entry(|entry| entry.file_name() != ".git")
    .build();

  let mut found: Vec<Vec<PathBuf>> = vec![Vec::new(); ECOSYSTEMS.len()];
  for entry in walker {
    let entry = match entry {
      Ok(entry) => entry,
      Err(err) => {
        debug!(error = %err, "skipping an unreadable path while detecting ecosystems");
        continue;
      }
    };
    if !entry.file_type().is_some_and(|kind| kind.is_file()) {
      continue;
    }
    let Some(file_name) = entry.file_name().to_str() else {
      continue;
    };
    let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
    for (index, info) in ECOSYSTEMS.iter().enumerate() {
      if info.manifests.contains(&file_name) {
        found[index].push(relative.to_path_buf());
      }
    }
  }

  ECOSYSTEMS
    .iter()
    .zip(found)
    .filter(|(_, manifests)| !manifests.is_empty())
    .map(|(info, mut manifests)| {
      manifests.sort_by(|a, b| a.components().count().cmp(&b.components().count()).then_with(|| a.cmp(b)));
      DetectedEcosystem { info, manifests }
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;
  use tempfile::TempDir;

  fn write(root: &Path, path: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
  }

  #[test]
  fn finds_manifests_shallowest_first_honouring_gitignore() {
    let repo = TempDir::new().unwrap();
    for path in [
      "projects/b/Cargo.toml",
      "Cargo.toml",
      "projects/a/Cargo.toml",
      "target/debug/Cargo.toml",
      ".git/Cargo.toml",
      ".cargo/x/Cargo.toml",
      "README.md",
    ] {
      write(repo.path(), path);
    }
    std::fs::write(repo.path().join(".gitignore"), "target/\n").unwrap();

    let detected = discover(repo.path());
    assert_eq!(detected.len(), 1);
    assert_eq!(detected[0].info().package(), "doup:ecosystem-plugin-cargo");
    let manifests: Vec<_> = detected[0].manifests().iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect();
    assert_eq!(manifests, ["Cargo.toml", ".cargo/x/Cargo.toml", "projects/a/Cargo.toml", "projects/b/Cargo.toml"]);
  }

  #[test]
  fn finds_nothing_in_a_repo_without_manifests() {
    let repo = TempDir::new().unwrap();
    write(repo.path(), "src/main.c");
    assert!(discover(repo.path()).is_empty());
  }
}

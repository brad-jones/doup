use crate::remote_url::{RemoteUrl, redact};
use std::fmt;
use std::path::{Path, PathBuf};

/// A repository already checked out on this machine, found by [`crate::Git::discover_local`].
///
/// Only its location & `origin` are read; doup never changes it.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalRepo {
  root: PathBuf,
  origin: String,
}

impl LocalRepo {
  /// `origin` is the raw `remote.origin.url`. A relative local path is made absolute against `root`, as that is
  /// what git resolves it against, so the URL still works from anywhere else.
  pub(crate) fn new(root: PathBuf, origin: String) -> Self {
    let origin = match RemoteUrl::parse(&origin) {
      Ok(RemoteUrl::Other) if !origin.contains("://") && Path::new(&origin).is_relative() => {
        root.join(&origin).to_string_lossy().into_owned()
      }
      _ => origin,
    };
    Self { root, origin }
  }

  /// The top of the working tree, like `git rev-parse --show-toplevel`.
  pub fn root(&self) -> &Path {
    &self.root
  }

  /// The URL of the `origin` remote, as configured (`insteadOf` rewrites are not applied).
  pub fn origin(&self) -> &str {
    &self.origin
  }
}

impl fmt::Debug for LocalRepo {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("LocalRepo").field("root", &self.root).field("origin", &redact(&self.origin)).finish()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn relative_local_origins_are_resolved_against_the_root() {
    let root = PathBuf::from("/work/repo");
    let origin = |url: &str| LocalRepo::new(root.clone(), url.to_owned()).origin().to_owned();
    assert_eq!(origin("../origin.git"), root.join("../origin.git").to_string_lossy());
    for url in ["/srv/origin.git", "file:///srv/origin.git", "git@github.com:a/b.git", "https://github.com/a/b.git"] {
      assert_eq!(origin(url), url);
    }
  }

  #[test]
  fn debug_redacts_secrets() {
    let repo = LocalRepo::new(PathBuf::from("/r"), "https://u:secret@github.com/a/b.git".into());
    let out = format!("{repo:?}");
    assert!(!out.contains("secret"), "{out}");
  }
}

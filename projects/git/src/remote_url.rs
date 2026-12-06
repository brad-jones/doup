use crate::GitError;
use url::Url;

/// A remote URL classified by the transport Git would use to reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteUrl {
  Http(Url),
  Ssh,
  Other,
}

impl RemoteUrl {
  /// Classifies `url` the same way Git does: `scheme://`, then scp-like `host:path`, then a path.
  pub(crate) fn parse(url: &str) -> Result<Self, GitError> {
    let invalid = || GitError::InvalidUrl { url: redact(url) };
    if url.trim().is_empty() {
      return Err(invalid());
    }
    if let Some((scheme, _)) = url.split_once("://") {
      return match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {
          let parsed = Url::parse(url).map_err(|_| invalid())?;
          parsed.host_str().ok_or_else(invalid)?;
          Ok(Self::Http(parsed))
        }
        "ssh" | "git+ssh" | "ssh+git" => Ok(Self::Ssh),
        "git" | "file" => Ok(Self::Other),
        _ => Err(invalid()),
      };
    }
    if is_scp_like(url) {
      return Ok(Self::Ssh);
    }
    Ok(Self::Other)
  }

  /// The config key Git reads an extra HTTP header from for this remote's origin.
  pub(crate) fn extra_header_key(&self) -> Option<String> {
    match self {
      Self::Http(url) => Some(format!("http.{}/.extraheader", url.origin().ascii_serialization())),
      _ => None,
    }
  }
}

/// Git treats `host:path` as ssh when the colon comes before any slash (and isn't a drive letter).
fn is_scp_like(url: &str) -> bool {
  let Some(colon) = url.find(':') else {
    return false;
  };
  let is_drive_letter = colon == 1 && url.as_bytes()[0].is_ascii_alphabetic();
  !is_drive_letter && !url[..colon].contains('/')
}

/// Whether two remote URLs name the same repo, whatever the transport.
///
/// HTTP(S) & SSH URLs (scp-like included) are compared by host (ignoring case) & path, so the user, port & scheme
/// never matter: `git@github.com:a/b.git`, `ssh://git@github.com/a/b` & `https://github.com/a/b.git` are the same repo.
/// Any other URL (eg: a local path) is compared as is. Either way a trailing `/` or `.git` is ignored.
pub fn same_repo(a: &str, b: &str) -> bool {
  match (host_and_path(a), host_and_path(b)) {
    (Some(a), Some(b)) => a == b,
    (None, None) => trim_repo_path(a) == trim_repo_path(b),
    _ => false,
  }
}

/// Where an HTTP(S) or SSH remote URL points, whatever the transport, see [`remote_location`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteLocation {
  /// The lowercased host, without any user or port, eg: `github.com`.
  pub host: String,

  /// The repo's path on the host, without a leading or trailing `/` or a trailing `.git`, eg: `brad-jones/doup`.
  pub path: String,
}

/// The host & path of an HTTP(S) or SSH remote URL (scp-like included), so `git@github.com:a/b.git`,
/// `ssh://git@github.com/a/b` & `https://github.com/a/b.git` all give `github.com` & `a/b`.
/// `None` for any other URL, eg: a local path.
pub fn remote_location(url: &str) -> Option<RemoteLocation> {
  host_and_path(url).map(|(host, path)| RemoteLocation { host, path })
}

/// The lowercased host & trimmed path of an HTTP(S) or SSH remote URL.
fn host_and_path(url: &str) -> Option<(String, String)> {
  let (host, path) = match RemoteUrl::parse(url).ok()? {
    RemoteUrl::Http(parsed) => (parsed.host_str()?.to_owned(), parsed.path().to_owned()),
    RemoteUrl::Ssh if url.contains("://") => {
      let parsed = Url::parse(url).ok()?;
      (parsed.host_str()?.to_owned(), parsed.path().to_owned())
    }
    RemoteUrl::Ssh => {
      let (user_host, path) = url.split_once(':')?;
      let host = user_host.rsplit_once('@').map_or(user_host, |(_, host)| host);
      (host.to_owned(), path.to_owned())
    }
    RemoteUrl::Other => return None,
  };
  Some((host.to_ascii_lowercase(), trim_repo_path(path.trim_start_matches('/')).to_owned()))
}

fn trim_repo_path(path: &str) -> &str {
  let path = path.trim_end_matches('/');
  path.strip_suffix(".git").unwrap_or(path)
}

/// Strips any password from `url` so it is safe to display.
pub fn redact(url: &str) -> String {
  match Url::parse(url) {
    Ok(mut parsed) if parsed.password().is_some() => {
      let _ = parsed.set_password(None);
      parsed.to_string()
    }
    _ => url.to_owned(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn classifies_http_urls() {
    for url in ["https://github.com/a/b.git", "http://example.com:8080/a/b", "HTTPS://github.com/a/b"] {
      assert!(matches!(RemoteUrl::parse(url), Ok(RemoteUrl::Http(_))), "{url}");
    }
  }

  #[test]
  fn classifies_ssh_urls() {
    for url in [
      "ssh://git@github.com/a/b.git",
      "git+ssh://git@github.com/a/b.git",
      "git@github.com:a/b.git",
      "github.com:a/b.git",
    ] {
      assert_eq!(RemoteUrl::parse(url).unwrap(), RemoteUrl::Ssh, "{url}");
    }
  }

  #[test]
  fn classifies_other_urls() {
    for url in [
      "file:///srv/repo.git",
      "git://example.com/repo.git",
      "/srv/repo.git",
      "./repo",
      "C:\\repos\\repo",
      "C:/repos/repo",
    ] {
      assert_eq!(RemoteUrl::parse(url).unwrap(), RemoteUrl::Other, "{url}");
    }
  }

  #[test]
  fn rejects_invalid_urls() {
    for url in ["", "   ", "ftp://example.com/repo", "https://"] {
      assert!(matches!(RemoteUrl::parse(url), Err(GitError::InvalidUrl { .. })), "{url}");
    }
  }

  #[test]
  fn extra_header_key_uses_the_origin() {
    let key = |url: &str| RemoteUrl::parse(url).unwrap().extra_header_key();
    assert_eq!(key("https://github.com/a/b.git").as_deref(), Some("http.https://github.com/.extraheader"));
    assert_eq!(key("https://user@example.com:8443/a/b").as_deref(), Some("http.https://example.com:8443/.extraheader"));
    assert_eq!(key("https://example.com:443/a").as_deref(), Some("http.https://example.com/.extraheader"));
    assert_eq!(key("git@github.com:a/b.git"), None);
  }

  #[test]
  fn same_repo_ignores_the_transport() {
    let forms = [
      "https://github.com/a/b.git",
      "https://x-access-token:secret@GitHub.com:443/a/b/",
      "http://github.com/a/b",
      "git@github.com:a/b.git",
      "github.com:a/b",
      "ssh://git@github.com:22/a/b.git",
      "git+ssh://git@github.com/a/b",
    ];
    for a in forms {
      for b in forms {
        assert!(same_repo(a, b), "{a} vs {b}");
      }
    }
  }

  #[test]
  fn same_repo_tells_different_repos_apart() {
    for (a, b) in [
      ("https://github.com/a/b.git", "https://github.com/a/bc.git"),
      ("git@github.com:a/b.git", "https://gitlab.com/a/b.git"),
      ("git@github.com:a/b.git", "git@github.com:a/B.git"),
      ("git@github.com:a/b.git", "/srv/a/b.git"),
      ("file:///srv/a/b.git", "/srv/a/b.git"),
    ] {
      assert!(!same_repo(a, b), "{a} vs {b}");
    }
    assert!(same_repo("/srv/a/b.git", "/srv/a/b/"));
    assert!(same_repo("file:///srv/a/b.git", "file:///srv/a/b"));
  }

  #[test]
  fn remote_location_gives_the_host_and_path_of_network_urls_only() {
    let location = |host: &str, path: &str| Some(RemoteLocation { host: host.into(), path: path.into() });
    for url in ["https://user:secret@GitHub.com:443/a/b.git/", "git@github.com:a/b.git", "ssh://git@github.com:22/a/b"]
    {
      assert_eq!(remote_location(url), location("github.com", "a/b"), "{url}");
    }
    assert_eq!(
      remote_location("https://git.example.com/group/sub/repo"),
      location("git.example.com", "group/sub/repo")
    );
    for url in ["/srv/a/b.git", "file:///srv/a/b.git", "not a url://"] {
      assert_eq!(remote_location(url), None, "{url}");
    }
  }

  #[test]
  fn redact_removes_passwords_only() {
    assert_eq!(redact("https://user:secret@example.com/a.git"), "https://user@example.com/a.git");
    assert_eq!(redact("https://example.com/a.git"), "https://example.com/a.git");
    assert_eq!(redact("git@github.com:a/b.git"), "git@github.com:a/b.git");
  }

  #[test]
  fn invalid_url_error_is_redacted() {
    let err = RemoteUrl::parse("ftp://user:secret@example.com/a").unwrap_err();
    assert!(!err.to_string().contains("secret"), "{err}");
  }
}

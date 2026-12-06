//! Finds doup's latest release on GitHub & installs it over the running binary, for `doup self-update`.
//!
//! Releases publish each target's executable gzipped as `doup_<target>[.exe].gz`, see `scripts/release.ts`.

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use futures_util::TryStreamExt;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

/// The repo doup is released from.
const REPO: &str = "brad-jones/doup";

/// The target this binary was built for, eg: `x86_64-unknown-linux-musl`.
const TARGET: &str = env!("DOUP_TARGET");

/// The version of the running binary.
pub fn current_version() -> Version {
  Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate's version is valid semver")
}

/// The name of the release asset for this binary's target, eg: `doup_x86_64-unknown-linux-musl.gz`.
pub fn asset_name() -> String {
  format!("doup_{TARGET}{}.gz", std::env::consts::EXE_SUFFIX)
}

/// A published release of doup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
  pub version: Version,

  /// Its page on GitHub, which has its release notes.
  pub url: String,

  /// The executable for this binary's target, `None` when the release has none.
  pub asset: Option<Asset>,
}

/// A gzipped executable attached to a [`Release`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
  pub name: String,
  pub url: String,
  pub size: u64,

  /// The digest of the gzipped executable, eg: `sha256:<hex>`, `None` if GitHub didn't give one.
  pub digest: Option<String>,
}

/// The parts of GitHub's release JSON that are used.
#[derive(Deserialize)]
struct GithubRelease {
  tag_name: String,
  html_url: String,
  assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
  name: String,
  browser_download_url: String,
  size: u64,
  digest: Option<String>,
}

impl GithubRelease {
  fn into_release(self, asset_name: &str) -> Result<Release> {
    let version = Version::parse(self.tag_name.trim_start_matches('v'))
      .with_context(|| format!("the release tag '{}' isn't a version", self.tag_name))?;
    let asset = self.assets.into_iter().find(|asset| asset.name == asset_name).map(|asset| Asset {
      name: asset.name,
      url: asset.browser_download_url,
      size: asset.size,
      digest: asset.digest,
    });
    Ok(Release { version, url: self.html_url, asset })
  }
}

/// Talks to GitHub's API & downloads release assets.
pub struct Github {
  client: reqwest::Client,
}

impl Github {
  pub fn new() -> Result<Self> {
    let client = reqwest::Client::builder()
      .user_agent(concat!("doup/", env!("CARGO_PKG_VERSION")))
      .build()
      .context("failed to create an HTTP client")?;
    Ok(Self { client })
  }

  /// The latest stable release, which GitHub never says is a draft or a pre-release.
  ///
  /// A token from `GITHUB_TOKEN` or `GH_TOKEN` is sent when set, which lifts GitHub's rate limit for anonymous
  /// requests.
  pub async fn latest_release(&self) -> Result<Release> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut request = self
      .client
      .get(&url)
      .header(reqwest::header::ACCEPT, "application/vnd.github+json")
      .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|name| std::env::var(name).ok()) {
      request = request.bearer_auth(token);
    }
    let response = request.send().await.with_context(|| format!("failed to reach {url}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
      bail!("GitHub refused to list doup's releases ({status}), probably a rate limit, set GITHUB_TOKEN & try again");
    }
    let release: GithubRelease = response
      .error_for_status()
      .with_context(|| format!("failed to find doup's latest release at {url}"))?
      .json()
      .await
      .context("failed to read doup's latest release")?;
    release.into_release(&asset_name())
  }

  /// Downloads `asset`, calling `progress` with the size of each chunk as it arrives.
  pub async fn download(&self, asset: &Asset, progress: impl Fn(u64)) -> Result<Vec<u8>> {
    let error = || format!("failed to download {}", asset.url);
    let response =
      self.client.get(&asset.url).send().await.with_context(error)?.error_for_status().with_context(error)?;
    let mut stream = response.bytes_stream();
    let mut content = Vec::with_capacity(usize::try_from(asset.size).unwrap_or_default());
    while let Some(chunk) = stream.try_next().await.with_context(error)? {
      progress(chunk.len() as u64);
      content.extend_from_slice(&chunk);
    }
    Ok(content)
  }
}

/// The executable within a downloaded, gzipped `asset`, once its content is verified against the asset's digest.
pub fn unpack(asset: &Asset, gzipped: &[u8]) -> Result<Vec<u8>> {
  if let Some(digest) = &asset.digest {
    let Some(expected) = digest.strip_prefix("sha256:") else {
      bail!("{} has a digest doup can't verify: {digest}", asset.name);
    };
    let actual = hex::encode(Sha256::digest(gzipped));
    if !actual.eq_ignore_ascii_case(expected) {
      bail!("{} is corrupt, its sha256 is {actual} but GitHub says it should be {expected}", asset.name);
    }
  }
  let mut executable = Vec::new();
  GzDecoder::new(gzipped).read_to_end(&mut executable).with_context(|| format!("failed to unzip {}", asset.name))?;
  Ok(executable)
}

/// Replaces the running executable, found at `exe`, with `executable`, once it's proven to run & be `version`.
///
/// The replacement is atomic, so if anything fails the old executable is left as it was.
pub fn install(exe: &Path, executable: &[u8], version: &Version) -> Result<()> {
  let dir = exe.parent().with_context(|| format!("{} has no parent dir", exe.display()))?;
  let mut file = tempfile::Builder::new()
    .prefix(".doup-update-")
    .tempfile_in(dir)
    .with_context(|| format!("failed to write to {}", dir.display()))?;
  file.write_all(executable).context("failed to write the new executable")?;
  // Closes the file, as Linux refuses to run a file that's open for writing.
  let path = file.into_temp_path();
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
      .context("failed to make the new executable executable")?;
  }

  let output = Command::new(&path).arg("--version").output().context("failed to run the new executable")?;
  let reported = String::from_utf8_lossy(&output.stdout);
  if !output.status.success() || reported.trim() != format!("doup {version}") {
    bail!("the new executable doesn't work, `doup --version` said '{}'", reported.trim());
  }

  self_replace::self_replace(&path).with_context(|| format!("failed to replace {}", exe.display()))?;
  Ok(())
}

/// What installed doup at `exe`, if it looks like a package manager (or a local build) did. Replacing it then
/// leaves the package manager out of date, or the change undone by its next update.
pub fn managed_by(exe: &Path) -> Option<&'static str> {
  const MANAGERS: &[(&str, &str)] = &[
    ("/.cargo/bin/", "cargo install"),
    ("/.pixi/", "pixi"),
    ("/cellar/", "Homebrew"),
    ("/homebrew/", "Homebrew"),
    ("/linuxbrew/", "Homebrew"),
    ("/nix/store/", "Nix"),
    ("/scoop/", "Scoop"),
    ("/mise/installs/", "mise"),
    ("/aquaproj-aqua/", "aqua"),
    ("/target/debug/", "a local cargo build"),
    ("/target/release/", "a local cargo build"),
  ];
  let path = exe.to_string_lossy().replace('\\', "/").to_lowercase();
  MANAGERS.iter().find(|(pattern, _)| path.contains(pattern)).map(|(_, manager)| *manager)
}

/// Whether a file can be created next to `exe`, as replacing it needs.
pub fn can_replace(exe: &Path) -> bool {
  exe.parent().is_some_and(|dir| tempfile::tempfile_in(dir).is_ok())
}

#[cfg(test)]
mod tests {
  use super::*;
  use flate2::Compression;
  use flate2::write::GzEncoder;

  const RELEASE: &str = r#"{
    "tag_name": "v0.2.0",
    "html_url": "https://github.com/brad-jones/doup/releases/tag/v0.2.0",
    "assets": [
      { "name": "doup_other.gz", "browser_download_url": "https://example.com/other", "size": 1, "digest": null },
      { "name": "doup_x86_64-unknown-linux-musl.gz", "browser_download_url": "https://example.com/musl", "size": 42,
        "digest": "sha256:abc" }
    ]
  }"#;

  fn release(asset_name: &str) -> Result<Release> {
    serde_json::from_str::<GithubRelease>(RELEASE).unwrap().into_release(asset_name)
  }

  fn gzip(content: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(content).unwrap();
    encoder.finish().unwrap()
  }

  fn asset(digest: Option<String>) -> Asset {
    Asset { name: "doup_x.gz".into(), url: "https://example.com".into(), size: 0, digest }
  }

  #[test]
  fn finds_the_asset_for_the_target() {
    let found = release("doup_x86_64-unknown-linux-musl.gz").unwrap();
    assert_eq!(found.version, Version::new(0, 2, 0));
    assert_eq!(found.url, "https://github.com/brad-jones/doup/releases/tag/v0.2.0");
    let asset = found.asset.unwrap();
    assert_eq!(
      (asset.url.as_str(), asset.size, asset.digest.as_deref()),
      ("https://example.com/musl", 42, Some("sha256:abc"))
    );

    assert_eq!(release("doup_aarch64-pc-windows-msvc.exe.gz").unwrap().asset, None);
  }

  #[test]
  fn unpacks_only_content_matching_its_digest() {
    let gzipped = gzip(b"doup");
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(&gzipped)));
    assert_eq!(unpack(&asset(Some(digest.to_uppercase().replace("SHA256", "sha256"))), &gzipped).unwrap(), b"doup");
    assert_eq!(unpack(&asset(None), &gzipped).unwrap(), b"doup");

    let err = unpack(&asset(Some(format!("sha256:{}", "0".repeat(64)))), &gzipped).unwrap_err();
    assert!(err.to_string().contains("is corrupt"), "{err}");
    let err = unpack(&asset(Some("md5:abc".into())), &gzipped).unwrap_err();
    assert!(err.to_string().contains("can't verify"), "{err}");
    assert!(unpack(&asset(None), b"not gzip").is_err());
  }

  #[test]
  fn recognises_package_managed_installs() {
    let managed = |path: &str| managed_by(Path::new(path));
    assert_eq!(managed("/home/me/.cargo/bin/doup"), Some("cargo install"));
    assert_eq!(managed("/home/me/repo/.pixi/envs/default/bin/doup"), Some("pixi"));
    assert_eq!(managed("/opt/homebrew/bin/doup"), Some("Homebrew"));
    assert_eq!(managed(r"C:\Users\me\scoop\apps\doup\current\doup.exe"), Some("Scoop"));
    assert_eq!(managed("/home/me/.local/bin/doup"), None);
    assert_eq!(managed("/usr/local/bin/doup"), None);
  }
}

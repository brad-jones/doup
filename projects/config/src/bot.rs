use super::ConfigError;
use super::file::{ConfigFile, Loaded, load_with_env};
use jsonschema::ValidationError;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _, ser::Error as _};
use serde_json::Value;
use std::fs::read_to_string;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

/// Embed the Json Schema, we will use this for runtime validation.
#[jsonschema::validator(path = "../../schemas/bot.schema.json")]
struct DoupBotConfigFileSchema;

/// Configuration to bootstrap the doup dependency updater bot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoupBotConfigFile {
  /// Ensure `$schema` round trips if the user has added it to their config.
  /// see: <https://json-schema.org/understanding-json-schema/reference/schema>
  #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
  schema_uri: Option<String>,

  /// The git implementation used to clone every repo. Applies globally.
  #[serde(default, skip_serializing_if = "is_default")]
  pub git_backend: GitBackendKind,

  /// Limits how much work doup does at once.
  #[serde(default, skip_serializing_if = "is_default")]
  pub concurrency: Concurrency,

  /// The git repositories that the bot will update.
  #[serde(default)]
  pub repos: Vec<DoupBotRepo>,

  /// Where this config was loaded from; `None` if built in memory.
  #[serde(skip)]
  source: Option<PathBuf>,
}

impl ConfigFile for DoupBotConfigFile {
  const DEFAULT_NAMES: &'static [&'static str] = &["doupbot.json", "doupbot.yaml", "doupbot.yml"];

  const ENV_PREFIX: &'static str = "DOUP_BOT";

  const VALIDATE: for<'i> fn(&'i Value) -> Result<(), ValidationError<'i>> = DoupBotConfigFileSchema::validate;

  fn source(&self) -> Option<&Path> {
    self.source.as_deref()
  }

  fn set_source(&mut self, path: PathBuf) {
    self.source = Some(path)
  }

  /// Reads any `key_path` into `key` and checks every SSH key is a usable OpenSSH key.
  fn hydrate(&mut self, base_dir: Option<&Path>) -> Result<(), ConfigError> {
    for repo in &mut self.repos {
      let Some(DoupBotRepoAuth::Ssh { key, key_path }) = &mut repo.auth else {
        continue;
      };
      let resolved = match key_path {
        Some(key_path) => {
          let (resolved, text) = read_key(key_path, base_dir)?;
          *key = Some(text);
          Some(resolved)
        }
        None => None,
      };
      validate_openssh_key(key.as_deref().unwrap_or_default(), resolved.as_deref())?;
    }
    Ok(())
  }
}

impl DoupBotConfigFile {
  /// Like [`ConfigFile::load`], but a config with no repos is fine when no config file is found, rather than a schema
  /// error. So the file is optional, while `DOUP_BOT_*` env vars (eg: the git backend) still apply. For running doup
  /// against a local repo, which needs no repos.
  pub fn load_or_default(start_dir: Option<&Path>, env_prefix: Option<&str>) -> Result<Loaded<Self>, ConfigError> {
    load_or_default_with_env(start_dir, crate::env::env_value(Self::ENV_PREFIX, env_prefix)?)
  }
}

/// [`DoupBotConfigFile::load_or_default`] with the env supplied by the caller, see [`crate::file::load_with_env`].
fn load_or_default_with_env(start_dir: Option<&Path>, env: Value) -> Result<Loaded<DoupBotConfigFile>, ConfigError> {
  if env.get("repos").is_some() || DoupBotConfigFile::locate_file(start_dir)?.is_some() {
    return load_with_env(start_dir, env);
  }
  // The schema demands a repo, so one stands in while the env is validated & is then dropped.
  let mut merged = serde_json::json!({ "repos": [{ "origin": "https://localhost/placeholder.git" }] });
  crate::env::merge(&mut merged, env);
  let mut merged = DoupBotConfigFile::validated(merged, None)?;
  merged.repos.clear();
  Ok(Loaded { file: None, merged })
}

/// Reads the key file at `key_path`, returning the path it was found at and its contents.
///
/// A relative `key_path` is looked for in `base_dir` (the config file's dir) first, then in the
/// current dir. Only a missing file moves on to the next place; any other error is returned.
fn read_key(key_path: &Path, base_dir: Option<&Path>) -> Result<(PathBuf, String), ConfigError> {
  let mut searched = Vec::with_capacity(2);
  if let Some(base_dir) = base_dir.filter(|_| key_path.is_relative()) {
    searched.push(base_dir.join(key_path));
  }
  searched.push(key_path.to_path_buf());
  searched.dedup();

  for path in &searched {
    match read_to_string(path) {
      Ok(text) => return Ok((path.clone(), text)),
      Err(err) if err.kind() == ErrorKind::NotFound => continue,
      Err(source) => return Err(ConfigError::ReadSshKey { path: path.clone(), source }),
    }
  }
  Err(ConfigError::SshKeyNotFound { path: key_path.to_path_buf(), searched })
}

/// Which git implementation to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitBackendKind {
  /// Shells out to the `git` executable.
  #[default]
  GitCli,

  /// Uses the pure Rust `grit-lib` implementation.
  Grit,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
  *value == T::default()
}

/// Limits how much work doup does at once, see the schema for what each limit covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Concurrency {
  /// The maximum number of repos updated at once.
  #[serde(deserialize_with = "positive_integer")]
  pub repos: NonZeroUsize,

  /// The maximum number of plugin calls in flight at once, per repo.
  #[serde(deserialize_with = "positive_integer")]
  pub plugin_calls: NonZeroUsize,

  /// The maximum number of dependency updates applied at once, across every repo.
  #[serde(deserialize_with = "positive_integer")]
  pub apply_updates: NonZeroUsize,
}

impl Default for Concurrency {
  fn default() -> Self {
    Self {
      repos: NonZeroUsize::new(4).unwrap(),
      plugin_calls: NonZeroUsize::new(8).unwrap(),
      apply_updates: NonZeroUsize::new(2).unwrap(),
    }
  }
}

/// Accepts a number or, as env vars are always strings, a string of digits.
fn positive_integer<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NonZeroUsize, D::Error> {
  #[derive(Deserialize)]
  #[serde(untagged)]
  enum In {
    Number(NonZeroUsize),
    Text(String),
  }

  match In::deserialize(deserializer)? {
    In::Number(value) => Ok(value),
    In::Text(text) => text.parse().map_err(|_| D::Error::custom(format!("'{text}' is not a positive integer"))),
  }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DoupBotRepo {
  /// The git origin URL (https or ssh accepted). If no authentication details
  /// are given, doup assumes git is already configured correctly.
  pub origin: String,

  /// The authentication strategy to use against the origin.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub auth: Option<DoupBotRepoAuth>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum DoupBotRepoAuth {
  Https {
    /// The username to use with a HTTPS origin.
    user: String,

    /// The password to use with a HTTPS origin.
    pass: String,
  },
  Ssh {
    /// The private key to use with with an SSH origin. Must not be protected by a passphrase.
    /// Always `Some` once loaded, even when it was given as a `key_path`.
    ///
    /// In OpenSSH format. eg:
    ///
    /// ```txt
    /// -----BEGIN OPENSSH PRIVATE KEY-----
    /// ...
    /// -----END OPENSSH PRIVATE KEY-----
    /// ```
    #[serde(default)]
    key: Option<String>,

    /// Set when the key was given as a file path, so that it round trips as a path.
    #[serde(default)]
    key_path: Option<PathBuf>,
  },
}

/// The schema allows `key` or `key_path` but never both, so only one is written back out.
impl Serialize for DoupBotRepoAuth {
  fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Out<'a> {
      Https { user: &'a str, pass: &'a str },
      Key { key: &'a str },
      KeyPath { key_path: &'a Path },
    }

    match self {
      Self::Https { user, pass } => Out::Https { user, pass }.serialize(serializer),
      Self::Ssh { key_path: Some(key_path), .. } => Out::KeyPath { key_path }.serialize(serializer),
      Self::Ssh { key: Some(key), key_path: None } => Out::Key { key }.serialize(serializer),
      Self::Ssh { .. } => Err(S::Error::custom("ssh auth needs a key or a key_path")),
    }
  }
}

/// `path` is where the key was read from, if anywhere, and is only used to describe any error.
fn validate_openssh_key(text: &str, path: Option<&Path>) -> Result<(), ConfigError> {
  let path = || path.map(Path::to_path_buf);
  let key =
    ssh_key::PrivateKey::from_openssh(text).map_err(|source| ConfigError::InvalidSshKey { path: path(), source })?;
  if key.is_encrypted() {
    return Err(ConfigError::EncryptedSshKey { path: path() });
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::env::vars_to_value;
  use crate::file::{Loaded, load_with_env};
  use assert_fs::{TempDir, prelude::*};
  use serde_json::json;

  const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACDKd+K7eJM8z8sJsrpdUXVA8hBGUJp64dup4cIBPuct5gAAAIifO9uBnzvb
gQAAAAtzc2gtZWQyNTUxOQAAACDKd+K7eJM8z8sJsrpdUXVA8hBGUJp64dup4cIBPuct5g
AAAEA6+0Orvqxdr2p9QlEVw8/9gv6ZvCln+LCN5AniT8H4L8p34rt4kzzPywmyul1RdUDy
EEZQmnrh26nhwgE+5y3mAAAAAAECAwQF
-----END OPENSSH PRIVATE KEY-----
";

  const ENCRYPTED_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABBDpXpMKy
CdjRXpTI1eQiu3AAAAGAAAAAEAAAAzAAAAC3NzaC1lZDI1NTE5AAAAIHoVXI0VfEIfNnNd
ldB06YkKBCP507gNV+SOAG1N7sDBAAAAkPmfdNXYgE3sy3LHiexh3dWD6z+46Ha+56zQsP
MTgSCv2R3P2TKcAWM6xBz2F+DPl2LmJjPnQpjnWmsSdQide8PEFAWBzMwD+5eqbaAYc9CV
e2ib0aFVKiVUzE6DRDzus8KkMcXKYrMd1Rqveqfv0ViLubdeLr4ELJewvgpCOVvbKVNoCH
y5yYJ2PSeOZakF6g==
-----END OPENSSH PRIVATE KEY-----
";

  fn config_json(repo: serde_json::Value) -> String {
    json!({ "repos": [repo] }).to_string()
  }

  fn only_repo(config: DoupBotConfigFile) -> DoupBotRepo {
    config.repos.into_iter().next().unwrap()
  }

  #[test]
  fn none_auth_round_trips() {
    let json = config_json(json!({ "origin": "https://github.com/a/b.git" }));
    let config = DoupBotConfigFile::from_json(&json).unwrap();
    assert_eq!(only_repo(config.clone()).auth, None);
    assert_eq!(DoupBotConfigFile::from_json(&config.to_json().unwrap()).unwrap(), config);
  }

  #[test]
  fn https_auth_round_trips() {
    let json = config_json(json!({ "origin": "https://github.com/a/b.git", "auth": { "user": "u", "pass": "p" } }));
    let config = DoupBotConfigFile::from_json(&json).unwrap();
    assert_eq!(only_repo(config.clone()).auth, Some(DoupBotRepoAuth::Https { user: "u".into(), pass: "p".into() }));
    assert_eq!(DoupBotConfigFile::from_yaml(&config.to_yaml().unwrap()).unwrap(), config);
  }

  #[test]
  fn inline_ssh_key_round_trips() {
    let json = config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key": KEY } }));
    let config = DoupBotConfigFile::from_json(&json).unwrap();
    assert_eq!(only_repo(config.clone()).auth, Some(DoupBotRepoAuth::Ssh { key: Some(KEY.into()), key_path: None }));
    assert_eq!(DoupBotConfigFile::from_json(&config.to_json().unwrap()).unwrap(), config);
  }

  #[test]
  fn ssh_key_path_is_read_and_round_trips_as_path() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("id_ed25519");
    file.write_str(KEY).unwrap();
    let path = file.path().to_string_lossy().into_owned();

    let json = config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key_path": path } }));
    let config = DoupBotConfigFile::from_json(&json).unwrap();
    assert_eq!(
      only_repo(config.clone()).auth,
      Some(DoupBotRepoAuth::Ssh { key: Some(KEY.into()), key_path: Some(file.path().to_path_buf()) })
    );

    let out: serde_json::Value = serde_json::from_str(&config.to_json().unwrap()).unwrap();
    assert_eq!(out["repos"][0]["auth"], json!({ "key_path": path }));
  }

  #[test]
  fn ssh_key_file_with_invalid_contents_is_rejected() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("id_ed25519");
    file.write_str("not a key").unwrap();

    let json = config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key_path": file.path() } }));
    let err = DoupBotConfigFile::from_json(&json).unwrap_err();
    assert!(matches!(err, ConfigError::InvalidSshKey { path: Some(ref p), .. } if p == file.path()), "{err:?}");
  }

  #[test]
  fn missing_ssh_key_file_is_rejected() {
    let json = config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key_path": "/does/not/exist" } }));
    let err = DoupBotConfigFile::from_json(&json).unwrap_err();
    let ConfigError::SshKeyNotFound { path, searched } = &err else { panic!("{err:?}") };
    assert_eq!(path, Path::new("/does/not/exist"));
    assert_eq!(searched, &[PathBuf::from("/does/not/exist")]);
  }

  /// Writes `doupbot.json` into `dir`, with one repo using `key_path`.
  fn write_key_path_config(dir: &TempDir, key_path: &str) {
    let json = config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key_path": key_path } }));
    dir.child("doupbot.json").write_str(&json).unwrap();
  }

  // Tests run in the crate's dir, so a relative `Cargo.toml` exists in the current dir but is not a key.

  #[test]
  fn relative_key_path_resolves_against_the_config_file_dir_first() {
    let dir = TempDir::new().unwrap();
    dir.child("Cargo.toml").write_str(KEY).unwrap();
    write_key_path_config(&dir, "Cargo.toml");

    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), json!({})).unwrap();
    let expected = Some(DoupBotRepoAuth::Ssh { key: Some(KEY.into()), key_path: Some("Cargo.toml".into()) });
    assert_eq!(loaded.merged.repos[0].auth, expected);
    assert_eq!(loaded.file.unwrap().repos[0].auth, expected);
  }

  #[test]
  fn relative_key_path_falls_back_to_the_current_dir() {
    let dir = TempDir::new().unwrap();
    write_key_path_config(&dir, "Cargo.toml");

    let err = DoupBotConfigFile::from_file(dir.child("doupbot.json").path()).unwrap_err();
    let ConfigError::File { source, .. } = &err else { panic!("{err:?}") };
    assert!(matches!(**source, ConfigError::InvalidSshKey { path: Some(ref p), .. } if p == Path::new("Cargo.toml")));
  }

  #[test]
  fn relative_key_path_found_in_neither_dir_lists_both() {
    let dir = TempDir::new().unwrap();
    write_key_path_config(&dir, "missing_key");

    let err = DoupBotConfigFile::from_file(dir.child("doupbot.json").path()).unwrap_err();
    let ConfigError::File { source, .. } = &err else { panic!("{err:?}") };
    let ConfigError::SshKeyNotFound { searched, .. } = &**source else { panic!("{err:?}") };
    assert_eq!(searched, &[dir.path().join("missing_key"), PathBuf::from("missing_key")]);
  }

  #[test]
  fn encrypted_ssh_key_is_rejected() {
    let json = config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key": ENCRYPTED_KEY } }));
    let err = DoupBotConfigFile::from_json(&json).unwrap_err();
    assert!(matches!(err, ConfigError::EncryptedSshKey { path: None }), "{err:?}");
  }

  #[test]
  fn parses_the_documented_yaml() {
    let yaml = format!(
      "
$schema: ./path/to/bot.schema.json
repos:
  - origin: https://forge-provider.com/path/to/repo.git
  - origin: https://forge-provider.com/path/to/repo.git
    auth:
      user: foo
      pass: bar
  - origin: git@forge-provider.com:path/to/repo.git
    auth:
      key: |
{}
",
      KEY.lines().map(|l| format!("        {l}")).collect::<Vec<_>>().join("\n")
    );
    let config = DoupBotConfigFile::from_yaml(&yaml).unwrap();
    assert_eq!(config.repos.len(), 3);
    assert_eq!(config.repos[0].auth, None);
    assert_eq!(config.repos[2].auth, Some(DoupBotRepoAuth::Ssh { key: Some(KEY.into()), key_path: None }));
    assert_eq!(DoupBotConfigFile::from_yaml(&config.to_yaml().unwrap()).unwrap(), config);
  }

  #[test]
  fn git_backend_defaults_to_git_cli_and_round_trips() {
    let json = config_json(json!({ "origin": "https://github.com/a/b.git" }));
    let config = DoupBotConfigFile::from_json(&json).unwrap();
    assert_eq!(config.git_backend, GitBackendKind::GitCli);
    assert!(!config.to_json().unwrap().contains("git_backend"));

    let json = json!({ "git_backend": "grit", "repos": [{ "origin": "https://github.com/a/b.git" }] });
    let config = DoupBotConfigFile::from_json(&json.to_string()).unwrap();
    assert_eq!(config.git_backend, GitBackendKind::Grit);
    assert_eq!(DoupBotConfigFile::from_json(&config.to_json().unwrap()).unwrap(), config);
  }

  #[test]
  fn concurrency_defaults_and_round_trips() {
    let json = config_json(json!({ "origin": "https://github.com/a/b.git" }));
    let config = DoupBotConfigFile::from_json(&json).unwrap();
    assert_eq!(config.concurrency, Concurrency::default());
    assert!(!config.to_json().unwrap().contains("concurrency"));

    let repo = json!({ "origin": "https://github.com/a/b.git" });
    let json = json!({ "concurrency": { "repos": 1, "apply_updates": 3 }, "repos": [repo] });
    let config = DoupBotConfigFile::from_json(&json.to_string()).unwrap();
    let expected = Concurrency {
      repos: NonZeroUsize::new(1).unwrap(),
      apply_updates: NonZeroUsize::new(3).unwrap(),
      ..Concurrency::default()
    };
    assert_eq!(config.concurrency, expected);
    assert_eq!(DoupBotConfigFile::from_yaml(&config.to_yaml().unwrap()).unwrap(), config);
  }

  #[test]
  fn concurrency_can_be_set_from_the_env() {
    let (_dir, loaded) = load_with(&[("DOUP_BOT_CONCURRENCY__PLUGIN_CALLS", "16")]);
    assert_eq!(loaded.merged.concurrency.plugin_calls.get(), 16);
    assert_eq!(loaded.merged.concurrency.repos, Concurrency::default().repos);
  }

  #[test]
  fn schema_rejects_invalid_concurrency() {
    let repo = json!({ "origin": "https://github.com/a/b.git" });
    for value in [json!(0), json!(-1), json!(1.5), json!("0"), json!("x"), json!(" 1")] {
      let config = json!({ "concurrency": { "repos": value.clone() }, "repos": [repo.clone()] });
      assert!(DoupBotConfigFileSchema::validate(&config).is_err(), "{value}");
    }
    let config = json!({ "concurrency": { "threads": 2 }, "repos": [repo] });
    assert!(DoupBotConfigFileSchema::validate(&config).is_err());
  }

  #[test]
  fn schema_rejects_unknown_git_backend() {
    let repo = json!({ "origin": "https://github.com/a/b.git" });
    assert!(DoupBotConfigFileSchema::validate(&json!({ "git_backend": "libgit2", "repos": [repo] })).is_err());
  }

  #[test]
  fn schema_requires_at_least_one_repo() {
    assert!(DoupBotConfigFileSchema::validate(&json!({})).is_err());
    assert!(DoupBotConfigFileSchema::validate(&json!({ "repos": [] })).is_err());
  }

  #[test]
  fn schema_rejects_unknown_keys() {
    let repo = json!({ "origin": "https://github.com/a/b.git" });
    assert!(DoupBotConfigFileSchema::validate(&json!({ "$schema": "./s.json", "repos": [repo] })).is_ok());
    assert!(DoupBotConfigFileSchema::validate(&json!({ "log": "x", "repos": [repo] })).is_err());
    assert!(DoupBotConfigFileSchema::validate(&json!({ "repos": [{ "origin": repo["origin"], "x": "y" }] })).is_err());
  }

  #[test]
  fn schema_rejects_mismatched_auth() {
    for repo in [
      json!({ "origin": "git@github.com:a/b.git", "auth": { "user": "u", "pass": "p" } }),
      json!({ "origin": "https://github.com/a/b.git", "auth": { "key": KEY } }),
      json!({ "origin": "https://github.com/a/b.git", "auth": { "key_path": "/k" } }),
      json!({ "origin": "https://github.com/a/b.git", "auth": { "user": "u" } }),
      json!({ "origin": "git@github.com:a/b.git", "auth": { "key": KEY, "key_path": "/k" } }),
      json!({ "origin": "git@github.com:a/b.git", "auth": {} }),
      json!({ "origin": "git@github.com:a/b.git", "auth": { "key": "/k" } }),
      json!({ "origin": "git@github.com:a/b.git", "auth": { "key_path": "" } }),
    ] {
      assert!(DoupBotConfigFileSchema::validate(&json!({ "repos": [repo.clone()] })).is_err(), "{repo}");
    }
  }

  #[test]
  fn schema_key_only_accepts_openssh_key_text() {
    let valid = |key: &str| {
      DoupBotConfigFileSchema::validate(
        &json!({ "repos": [{ "origin": "git@github.com:a/b.git", "auth": { "key": key } }] }),
      )
      .is_ok()
    };

    assert!(valid(KEY));
    assert!(!valid("/home/me/.ssh/id_ed25519"));
    assert!(!valid("not a key"));
    assert!(!valid("-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"));
  }

  fn env(vars: &[(&str, &str)]) -> serde_json::Value {
    vars_to_value(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())), DoupBotConfigFile::ENV_PREFIX).unwrap()
  }

  /// Writes a config file with one repo, then loads it with the given env vars applied.
  fn try_load_with(vars: &[(&str, &str)]) -> (TempDir, Result<Loaded<DoupBotConfigFile>, ConfigError>) {
    let dir = TempDir::new().unwrap();
    dir.child("doupbot.json").write_str(&config_json(json!({ "origin": "https://github.com/a/b.git" }))).unwrap();
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), env(vars));
    (dir, loaded)
  }

  fn load_with(vars: &[(&str, &str)]) -> (TempDir, Loaded<DoupBotConfigFile>) {
    let (dir, loaded) = try_load_with(vars);
    (dir, loaded.unwrap())
  }

  #[test]
  fn env_overrides_file_values() {
    let (_dir, loaded) = load_with(&[("DOUP_BOT_REPOS__0__ORIGIN", "https://github.com/c/d.git")]);
    assert_eq!(loaded.merged.repos[0].origin, "https://github.com/c/d.git");
    assert_eq!(loaded.file.unwrap().repos[0].origin, "https://github.com/a/b.git");
  }

  #[test]
  fn env_sets_a_top_level_key_with_underscores() {
    let (_dir, loaded) = load_with(&[("DOUP_BOT_GIT_BACKEND", "grit")]);
    assert_eq!(loaded.merged.git_backend, GitBackendKind::Grit);
  }

  #[test]
  fn env_can_add_array_items() {
    let (_dir, loaded) = load_with(&[("DOUP_BOT_REPOS__1__ORIGIN", "https://github.com/c/d.git")]);
    assert_eq!(loaded.merged.repos.len(), 2);
    assert_eq!(loaded.file.unwrap().repos.len(), 1);
  }

  #[test]
  fn env_can_supply_partial_overrides() {
    let (_dir, loaded) = load_with(&[("DOUP_BOT_REPOS__0__AUTH__USER", "u"), ("DOUP_BOT_REPOS__0__AUTH__PASS", "p")]);
    assert_eq!(loaded.merged.repos[0].auth, Some(DoupBotRepoAuth::Https { user: "u".into(), pass: "p".into() }));
    assert_eq!(loaded.file.unwrap().repos[0].auth, None);
  }

  #[test]
  fn env_can_supply_a_nested_key_with_underscores() {
    let dir = TempDir::new().unwrap();
    let key_file = dir.child("id_ed25519");
    key_file.write_str(KEY).unwrap();
    dir.child("doupbot.json").write_str(&config_json(json!({ "origin": "git@github.com:a/b.git" }))).unwrap();
    let key_path = key_file.path().to_string_lossy();

    let loaded =
      load_with_env::<DoupBotConfigFile>(Some(dir.path()), env(&[("DOUP_BOT_REPOS__0__AUTH__KEY_PATH", &key_path)]))
        .unwrap();
    assert_eq!(
      loaded.merged.repos[0].auth,
      Some(DoupBotRepoAuth::Ssh { key: Some(KEY.into()), key_path: Some(key_file.path().to_path_buf()) })
    );
    assert_eq!(loaded.file.unwrap().repos[0].auth, None);
  }

  #[test]
  fn invalid_env_override_is_rejected() {
    let (_dir, loaded) = try_load_with(&[("DOUP_BOT_REPOS__0__AUTH__KEY", "/k")]);
    assert!(matches!(loaded, Err(ConfigError::Schema(_))), "{loaded:?}");
  }

  #[test]
  fn unknown_env_keys_are_rejected() {
    for name in ["DOUP_BOT_LOG", "DOUP_BOT_REPOS__0__ORIGN", "DOUP_BOT_REPOS_0_ORIGIN"] {
      let (_dir, loaded) = try_load_with(&[(name, "x")]);
      assert!(matches!(loaded, Err(ConfigError::Schema(_))), "{name}: {loaded:?}");
    }
  }

  #[test]
  fn env_overrides_are_not_saved_to_the_file() {
    let (dir, loaded) = load_with(&[("DOUP_BOT_REPOS__0__ORIGIN", "https://github.com/c/d.git")]);
    assert!(matches!(loaded.merged.save(), Err(ConfigError::NoSource)));

    loaded.file.unwrap().save().unwrap();
    let saved = std::fs::read_to_string(dir.child("doupbot.json").path()).unwrap();
    assert!(saved.contains("https://github.com/a/b.git"));
    assert!(!saved.contains("c/d.git"));
  }

  #[test]
  fn loads_from_env_alone_when_no_file_exists() {
    let dir = TempDir::new().unwrap();
    let env = env(&[("DOUP_BOT_REPOS__0__ORIGIN", "https://github.com/c/d.git")]);
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), env).unwrap();
    assert!(loaded.file.is_none());
    assert_eq!(loaded.merged.repos[0].origin, "https://github.com/c/d.git");
  }

  #[test]
  fn load_or_default_needs_no_file_or_repos() {
    let dir = TempDir::new().unwrap();
    let loaded = load_or_default_with_env(Some(dir.path()), env(&[("DOUP_BOT_GIT_BACKEND", "grit")])).unwrap();
    assert!(loaded.file.is_none());
    assert!(loaded.merged.repos.is_empty());
    assert_eq!(loaded.merged.git_backend, GitBackendKind::Grit);

    // The env is still validated.
    let err = load_or_default_with_env(Some(dir.path()), env(&[("DOUP_BOT_NOPE", "x")])).unwrap_err();
    assert!(matches!(err, ConfigError::Schema(_)), "{err:?}");
    let repos = env(&[("DOUP_BOT_REPOS__0__ORIGIN", "https://github.com/c/d.git")]);
    assert_eq!(load_or_default_with_env(Some(dir.path()), repos).unwrap().merged.repos.len(), 1);

    // As is a file, when one is found.
    dir.child("doupbot.yaml").write_str("repos: []\n").unwrap();
    let err = load_or_default_with_env(Some(dir.path()), env(&[])).unwrap_err();
    assert!(matches!(err, ConfigError::File { .. }), "{err:?}");
  }
}

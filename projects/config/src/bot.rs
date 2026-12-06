use super::ConfigError;
use super::file::{ConfigFile, Loaded, View, load_with_env, resolved};
use super::interpolate::{self, Vars};
use super::network::{BotNetwork, BotSecret, ProxyConfig, check_rules};
use jsonschema::ValidationError;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _, ser::Error as _};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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

  /// The auth shared by every repo that has none of its own, see [`DoupBotAuth`]. In the resolved view
  /// (see [`View::Resolved`]) it has already been copied into those repos' `auth`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub auth: Option<DoupBotAuth>,

  /// The git implementation used to clone every repo. Applies globally.
  #[serde(default, skip_serializing_if = "is_default")]
  pub git_backend: GitBackendKind,

  /// Limits how much work doup does at once.
  #[serde(default, skip_serializing_if = "is_default")]
  pub concurrency: Concurrency,

  /// Which env vars the doup config of each repo may reference with `${env:...}`, see [`RepoEnv`].
  #[serde(default, skip_serializing_if = "is_default")]
  pub repo_env: RepoEnv,

  /// Secrets that plugins may use without ever seeing them, by name, see [`BotSecret`]. A repo's doup config
  /// references one in a plugin's `with` as `${secret:NAME}`.
  #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
  pub secrets: BTreeMap<String, BotSecret>,

  /// Network access shared by every plugin of every repo.
  #[serde(default, skip_serializing_if = "is_default")]
  pub network: BotNetwork,

  /// The proxy every plugin reaches the network through.
  #[serde(default, skip_serializing_if = "is_default")]
  pub proxy: ProxyConfig,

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

  /// Reads any `key_path` into `key`, checks every SSH key is a usable OpenSSH key & every network rule is valid.
  fn hydrate(&mut self, base_dir: Option<&Path>, view: View) -> Result<(), ConfigError> {
    for (name, secret) in &self.secrets {
      check_rules(&secret.hosts, &format!("/secrets/{name}/hosts"), view)?;
    }
    check_rules(&self.network.allow, "/network/allow", view)?;
    check_rules(&self.network.deny, "/network/deny", view)?;
    let shared = self.auth.as_mut().and_then(|auth| auth.ssh.as_mut());
    let repos = self.repos.iter_mut().filter_map(|repo| match &mut repo.auth {
      Some(DoupBotRepoAuth::Ssh(ssh)) => Some(ssh),
      _ => None,
    });
    shared.into_iter().chain(repos).try_for_each(|ssh| ssh.hydrate(base_dir, view))
  }

  /// Gives every repo without an `auth` of its own the shared auth for its kind of origin, if there is one.
  fn apply_defaults(&mut self) {
    let Some(shared) = &self.auth else {
      return;
    };
    for repo in self.repos.iter_mut().filter(|repo| repo.auth.is_none()) {
      repo.auth = shared.for_origin(&repo.origin);
    }
  }
}

impl DoupBotConfigFile {
  /// Like [`ConfigFile::load`], but a config with no repos is fine when no config file is found, rather than a schema
  /// error. So the file is optional, while `DOUP_BOT_*` env vars (eg: the git backend) still apply. For running doup
  /// against a local repo, which needs no repos.
  pub fn load_or_default(start_dir: Option<&Path>, env_prefix: Option<&str>) -> Result<Loaded<Self>, ConfigError> {
    load_or_default_with_env(start_dir, crate::env::env_value(Self::ENV_PREFIX, env_prefix)?, Vars::process())
  }
}

/// [`DoupBotConfigFile::load_or_default`] with the env supplied by the caller, see [`crate::file::load_with_env`].
fn load_or_default_with_env(
  start_dir: Option<&Path>,
  env: Value,
  vars: Vars<'_>,
) -> Result<Loaded<DoupBotConfigFile>, ConfigError> {
  if env.get("repos").is_some() || DoupBotConfigFile::locate_file(start_dir)?.is_some() {
    return load_with_env(start_dir, env, vars);
  }
  // The schema demands a repo, so one stands in while the env is validated & is then dropped.
  let mut merged = serde_json::json!({ "repos": [{ "origin": "https://localhost/placeholder.git" }] });
  crate::env::merge(&mut merged, env);
  let mut merged: DoupBotConfigFile = resolved(merged, None, vars)?;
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

/// Which env vars the doup config of each repo may reference with `${env:...}`.
///
/// A repo's config is written by anyone who can commit to the repo, while the bot's env may hold secrets for every repo
/// (eg: their `auth`). So by default a repo's config may reference no env vars at all, see
/// [`ConfigFile::load_allowing`]. The bot config itself is trusted & may always reference any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RepoEnvRepr", into = "RepoEnvRepr")]
pub enum RepoEnv {
  /// Any env var, accepting that anyone who can commit to a repo can read every secret the bot has.
  AllowAny,

  /// Only these env vars. The default, with none.
  Allow(BTreeSet<String>),
}

impl Default for RepoEnv {
  fn default() -> Self {
    Self::Allow(BTreeSet::new())
  }
}

impl RepoEnv {
  /// Whether a repo's config may reference the env var `name`.
  pub fn allows(&self, name: &str) -> bool {
    match self {
      Self::AllowAny => true,
      Self::Allow(names) => names.contains(name),
    }
  }
}

/// How [`RepoEnv`] is written: `allow_any` or a list of names.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum RepoEnvRepr {
  Keyword(RepoEnvKeyword),
  Allow(BTreeSet<String>),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RepoEnvKeyword {
  AllowAny,
}

impl From<RepoEnvRepr> for RepoEnv {
  fn from(repr: RepoEnvRepr) -> Self {
    match repr {
      RepoEnvRepr::Keyword(RepoEnvKeyword::AllowAny) => Self::AllowAny,
      RepoEnvRepr::Allow(names) => Self::Allow(names),
    }
  }
}

impl From<RepoEnv> for RepoEnvRepr {
  fn from(repo_env: RepoEnv) -> Self {
    match repo_env {
      RepoEnv::AllowAny => Self::Keyword(RepoEnvKeyword::AllowAny),
      RepoEnv::Allow(names) => Self::Allow(names),
    }
  }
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

  /// The maximum number of git operations that reach a repo's remote at once (eg: fetches, pushes), per repo.
  #[serde(deserialize_with = "positive_integer")]
  pub git_operations: NonZeroUsize,
}

impl Default for Concurrency {
  fn default() -> Self {
    Self {
      repos: NonZeroUsize::new(4).unwrap(),
      plugin_calls: NonZeroUsize::new(8).unwrap(),
      apply_updates: NonZeroUsize::new(2).unwrap(),
      git_operations: NonZeroUsize::new(4).unwrap(),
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
  /// When `None`, the config's shared [`DoupBotAuth`] for the origin's kind is used, if there is one.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub auth: Option<DoupBotRepoAuth>,
}

/// Auth shared by every repo that has no `auth` of its own: a repo with an `http(s)://` origin uses
/// [`Self::https`] & any other repo [`Self::ssh`]. A repo's own `auth` always replaces it whole.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DoupBotAuth {
  /// Used by every repo with an `http://` or `https://` origin & no auth of its own.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub https: Option<HttpsAuth>,

  /// Used by every repo with an SSH origin & no auth of its own.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub ssh: Option<SshAuth>,
}

impl DoupBotAuth {
  /// The auth that a repo at `origin`, with none of its own, uses.
  pub fn for_origin(&self, origin: &str) -> Option<DoupBotRepoAuth> {
    if origin.starts_with("https://") || origin.starts_with("http://") {
      self.https.clone().map(DoupBotRepoAuth::Https)
    } else {
      self.ssh.clone().map(DoupBotRepoAuth::Ssh)
    }
  }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DoupBotRepoAuth {
  Https(HttpsAuth),
  Ssh(SshAuth),
}

/// Basic credentials for an HTTPS origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpsAuth {
  /// The username to use with a HTTPS origin.
  pub user: String,

  /// The password to use with a HTTPS origin.
  pub pass: String,
}

/// A private key for an SSH origin.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SshAuth {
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
  pub key: Option<String>,

  /// Set when the key was given as a file path, so that it round trips as a path.
  #[serde(default)]
  pub key_path: Option<PathBuf>,
}

impl SshAuth {
  /// Reads any `key_path` into `key` and checks the key is a usable OpenSSH key.
  ///
  /// In the literal view, a key or path that uses `${env:...}` is left alone, as it is not resolved yet.
  fn hydrate(&mut self, base_dir: Option<&Path>, view: View) -> Result<(), ConfigError> {
    let uses_refs = self.key.as_deref().is_some_and(interpolate::has_refs)
      || self.key_path.as_deref().is_some_and(|path| interpolate::has_refs(&path.to_string_lossy()));
    if view == View::Literal && uses_refs {
      return Ok(());
    }
    let resolved = match &self.key_path {
      Some(key_path) => {
        let (resolved, text) = read_key(key_path, base_dir)?;
        self.key = Some(text);
        Some(resolved)
      }
      None => None,
    };
    validate_openssh_key(self.key.as_deref().unwrap_or_default(), resolved.as_deref())
  }
}

/// The schema allows `key` or `key_path` but never both, so only one is written back out.
impl Serialize for SshAuth {
  fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Out<'a> {
      Key { key: &'a str },
      KeyPath { key_path: &'a Path },
    }

    match self {
      Self { key_path: Some(key_path), .. } => Out::KeyPath { key_path }.serialize(serializer),
      Self { key: Some(key), key_path: None } => Out::Key { key }.serialize(serializer),
      Self { .. } => Err(S::Error::custom("ssh auth needs a key or a key_path")),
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
    assert_eq!(
      only_repo(config.clone()).auth,
      Some(DoupBotRepoAuth::Https(HttpsAuth { user: "u".into(), pass: "p".into() }))
    );
    assert_eq!(DoupBotConfigFile::from_yaml(&config.to_yaml().unwrap()).unwrap(), config);
  }

  #[test]
  fn inline_ssh_key_round_trips() {
    let json = config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key": KEY } }));
    let config = DoupBotConfigFile::from_json(&json).unwrap();
    assert_eq!(
      only_repo(config.clone()).auth,
      Some(DoupBotRepoAuth::Ssh(SshAuth { key: Some(KEY.into()), key_path: None }))
    );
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
      Some(DoupBotRepoAuth::Ssh(SshAuth { key: Some(KEY.into()), key_path: Some(file.path().to_path_buf()) }))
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

    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), json!({}), Vars::new(&no_vars)).unwrap();
    let expected = Some(DoupBotRepoAuth::Ssh(SshAuth { key: Some(KEY.into()), key_path: Some("Cargo.toml".into()) }));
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
    assert_eq!(config.repos[2].auth, Some(DoupBotRepoAuth::Ssh(SshAuth { key: Some(KEY.into()), key_path: None })));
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
    let json = json!({ "concurrency": { "repos": 1, "apply_updates": 3, "git_operations": 2 }, "repos": [repo] });
    let config = DoupBotConfigFile::from_json(&json.to_string()).unwrap();
    let expected = Concurrency {
      repos: NonZeroUsize::new(1).unwrap(),
      apply_updates: NonZeroUsize::new(3).unwrap(),
      git_operations: NonZeroUsize::new(2).unwrap(),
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
    assert!(valid("${env:SSH_KEY}"));
    assert!(!valid("/home/me/.ssh/id_ed25519"));
    assert!(!valid("not a key"));
    assert!(!valid("-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"));
  }

  fn env(vars: &[(&str, &str)]) -> serde_json::Value {
    vars_to_value(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())), DoupBotConfigFile::ENV_PREFIX).unwrap()
  }

  fn no_vars(_: &str) -> Option<String> {
    None
  }

  fn https(user: &str, pass: &str) -> Option<DoupBotRepoAuth> {
    Some(DoupBotRepoAuth::Https(HttpsAuth { user: user.into(), pass: pass.into() }))
  }

  #[test]
  fn secrets_network_and_proxy_load_from_the_file_and_env() {
    use crate::network::{ProxyCache, SecretSource};

    let dir = TempDir::new().unwrap();
    let config = json!({
      "secrets": {
        "github_token": { "value": "${env:TOKEN}", "hosts": ["api.github.com"] },
        "jfrog": {
          "oidc": { "provider": "jfrog", "url": "https://acme.jfrog.io", "provider_name": "github" },
          "hosts": ["acme.jfrog.io"],
        },
      },
      "network": { "allow": ["*.github.com"], "deny": ["169.254.169.254"] },
      "repos": [{ "origin": "https://github.com/a/b.git" }],
    });
    dir.child("doupbot.json").write_str(&config.to_string()).unwrap();
    let vars = |name: &str| (name == "TOKEN").then(|| "ghp_x".to_string());
    let env = env(&[
      ("DOUP_BOT_SECRETS__NPM__VALUE", "npm_x"),
      ("DOUP_BOT_SECRETS__NPM__HOSTS__0", "registry.npmjs.org"),
      ("DOUP_BOT_PROXY__CACHE", "false"),
      ("DOUP_BOT_PROXY__DISABLED", "true"),
    ]);
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), env, Vars::new(&vars)).unwrap();

    let merged = &loaded.merged;
    assert_eq!(merged.secrets["github_token"].source, SecretSource::Value("ghp_x".into()));
    assert_eq!(merged.secrets["npm"].hosts, ["registry.npmjs.org"]);
    assert!(matches!(merged.secrets["jfrog"].source, SecretSource::Oidc(_)));
    assert_eq!(merged.network.allow, ["*.github.com"]);
    assert_eq!(merged.network.deny, ["169.254.169.254"]);
    assert_eq!(merged.proxy.cache, ProxyCache::Off);
    assert!(merged.proxy.disabled);
    // The file keeps its env refs, so saving it never writes a secret.
    let file = loaded.file.unwrap();
    assert_eq!(file.secrets["github_token"].source, SecretSource::Value("${env:TOKEN}".into()));
    assert!(!file.to_json().unwrap().contains("ghp_x"));
  }

  #[test]
  fn invalid_network_rules_and_secret_names_are_rejected() {
    let err = DoupBotConfigFile::from_json(
      &json!({ "network": { "allow": ["not a host"] }, "repos": [{ "origin": "https://a/b.git" }] }).to_string(),
    )
    .unwrap_err();
    assert!(
      matches!(err, ConfigError::InvalidNetworkRule { ref pointer, .. } if pointer == "/network/allow/0"),
      "{err}"
    );

    let err = DoupBotConfigFile::from_json(
      &json!({ "network": { "deny": ["not a host"] }, "repos": [{ "origin": "https://a/b.git" }] }).to_string(),
    )
    .unwrap_err();
    assert!(
      matches!(err, ConfigError::InvalidNetworkRule { ref pointer, .. } if pointer == "/network/deny/0"),
      "{err}"
    );

    let secret = json!({ "value": "x", "hosts": ["a.com"] });
    for name in ["GitHub", "1x", "a-b"] {
      let config = json!({ "secrets": { name: secret }, "repos": [{ "origin": "https://a/b.git" }] });
      assert!(matches!(DoupBotConfigFile::from_json(&config.to_string()), Err(ConfigError::Schema(_))), "{name}");
    }
    let no_hosts =
      json!({ "secrets": { "a": { "value": "x", "hosts": [] } }, "repos": [{ "origin": "https://a/b.git" }] });
    assert!(matches!(DoupBotConfigFile::from_json(&no_hosts.to_string()), Err(ConfigError::Schema(_))));
  }

  #[test]
  fn shared_auth_is_used_by_repos_without_their_own_once_resolved() {
    let dir = TempDir::new().unwrap();
    let key_file = dir.child("id_ed25519");
    key_file.write_str(KEY).unwrap();
    let config = json!({
      "auth": {
        "https": { "user": "x-access-token", "pass": "${env:TOKEN}" },
        "ssh": { "key_path": key_file.path() },
      },
      "repos": [
        { "origin": "https://github.com/a/b.git" },
        { "origin": "https://github.com/c/d.git", "auth": { "user": "own", "pass": "p" } },
        { "origin": "git@github.com:e/f.git" },
      ],
    });
    dir.child("doupbot.json").write_str(&config.to_string()).unwrap();
    let vars = |name: &str| (name == "TOKEN").then(|| "abc".to_string());
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), json!({}), Vars::new(&vars)).unwrap();

    let ssh = SshAuth { key: Some(KEY.into()), key_path: Some(key_file.path().to_path_buf()) };
    let repos = &loaded.merged.repos;
    assert_eq!(repos[0].auth, https("x-access-token", "abc"));
    assert_eq!(repos[1].auth, https("own", "p"));
    assert_eq!(repos[2].auth, Some(DoupBotRepoAuth::Ssh(ssh)));

    // The literal view is left exactly as written, so it can be saved.
    let file = loaded.file.unwrap();
    assert_eq!(file.repos[0].auth, None);
    assert_eq!(file.auth.as_ref().unwrap().https.as_ref().unwrap().pass, "${env:TOKEN}");
    let saved: Value = serde_json::from_str(&file.to_json().unwrap()).unwrap();
    assert_eq!(saved, config);
  }

  #[test]
  fn shared_auth_of_the_wrong_kind_is_not_used() {
    let auth = DoupBotAuth { https: https_auth("u", "p"), ssh: None };
    assert_eq!(auth.for_origin("http://example.com/a.git"), https("u", "p"));
    assert_eq!(auth.for_origin("ssh://git@example.com/a.git"), None);
    assert_eq!(auth.for_origin("git@example.com:a.git"), None);
  }

  fn https_auth(user: &str, pass: &str) -> Option<HttpsAuth> {
    Some(HttpsAuth { user: user.into(), pass: pass.into() })
  }

  #[test]
  fn env_can_supply_the_shared_auth() {
    let vars = |name: &str| (name == "TOKEN").then(|| "abc".to_string());
    let env = env(&[("DOUP_BOT_AUTH__HTTPS__USER", "x-access-token"), ("DOUP_BOT_AUTH__HTTPS__PASS", "${env:TOKEN}")]);
    let dir = TempDir::new().unwrap();
    dir.child("doupbot.json").write_str(&config_json(json!({ "origin": "https://github.com/a/b.git" }))).unwrap();
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), env, Vars::new(&vars)).unwrap();
    assert_eq!(loaded.merged.repos[0].auth, https("x-access-token", "abc"));
  }

  #[test]
  fn ssh_keys_referencing_env_vars_are_only_checked_once_resolved() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doupbot.json");
    file
      .write_str(&config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key": "${env:SSH_KEY}" } })))
      .unwrap();
    assert!(DoupBotConfigFile::from_file(file.path()).is_ok());

    let vars = |name: &str| (name == "SSH_KEY").then(|| KEY.to_string());
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), json!({}), Vars::new(&vars)).unwrap();
    assert_eq!(
      loaded.merged.repos[0].auth,
      Some(DoupBotRepoAuth::Ssh(SshAuth { key: Some(KEY.into()), key_path: None }))
    );

    let vars = |name: &str| (name == "SSH_KEY").then(|| ENCRYPTED_KEY.to_string());
    let err = load_with_env::<DoupBotConfigFile>(Some(dir.path()), json!({}), Vars::new(&vars)).unwrap_err();
    assert!(matches!(err, ConfigError::EncryptedSshKey { path: None }), "{err:?}");
  }

  #[test]
  fn schema_errors_never_include_a_resolved_secret() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doupbot.json");
    file
      .write_str(&config_json(json!({ "origin": "git@github.com:a/b.git", "auth": { "key": "${env:SSH_KEY}" } })))
      .unwrap();
    let vars = |name: &str| (name == "SSH_KEY").then(|| "-----BEGIN RSA PRIVATE KEY-----\nsecret".to_string());
    let err = load_with_env::<DoupBotConfigFile>(Some(dir.path()), json!({}), Vars::new(&vars)).unwrap_err();

    let ConfigError::Schema(violation) = &err else { panic!("{err:?}") };
    assert_eq!(violation.pointer(), "/repos/0/auth");
    for text in [format!("{err:?}"), violation.to_string()] {
      assert!(!text.contains("secret"), "{text}");
    }
  }

  #[test]
  fn repo_env_allows_no_vars_by_default_and_round_trips() {
    let repo = json!({ "origin": "https://github.com/a/b.git" });
    let parse = |repo_env: Option<Value>| {
      let mut config = json!({ "repos": [repo] });
      if let Some(repo_env) = repo_env {
        config["repo_env"] = repo_env;
      }
      let config = DoupBotConfigFile::from_json(&config.to_string()).unwrap();
      assert_eq!(DoupBotConfigFile::from_yaml(&config.to_yaml().unwrap()).unwrap(), config);
      config.repo_env
    };

    let default = parse(None);
    assert_eq!(default, RepoEnv::default());
    assert!(!default.allows("GITHUB_TOKEN"));
    let some = parse(Some(json!(["GITHUB_TOKEN"])));
    assert!(some.allows("GITHUB_TOKEN") && !some.allows("OTHER"));
    let any = parse(Some(json!("allow_any")));
    assert_eq!(any, RepoEnv::AllowAny);
    assert!(any.allows("OTHER"));
  }

  #[test]
  fn env_can_set_repo_env() {
    let (_dir, loaded) = load_with(&[("DOUP_BOT_REPO_ENV", "allow_any")]);
    assert_eq!(loaded.merged.repo_env, RepoEnv::AllowAny);
    let (_dir, loaded) = load_with(&[("DOUP_BOT_REPO_ENV__0", "GITHUB_TOKEN")]);
    assert!(loaded.merged.repo_env.allows("GITHUB_TOKEN"));
  }

  #[test]
  fn schema_rejects_invalid_repo_env() {
    let repos = json!([{ "origin": "https://github.com/a/b.git" }]);
    for repo_env in [json!("allow_all"), json!(["NOT-A-NAME"]), json!(["${env:X}"]), json!(["A", "A"]), json!(true)] {
      let config = json!({ "repo_env": repo_env, "repos": repos });
      assert!(DoupBotConfigFileSchema::validate(&config).is_err(), "{repo_env}");
    }
  }

  #[test]
  fn schema_checks_the_kind_of_each_shared_auth() {
    let repos = json!([{ "origin": "https://github.com/a/b.git" }]);
    let valid = |auth: Value| DoupBotConfigFileSchema::validate(&json!({ "auth": auth, "repos": repos })).is_ok();
    assert!(valid(json!({})));
    assert!(valid(json!({ "https": { "user": "u", "pass": "p" }, "ssh": { "key_path": "/k" } })));
    assert!(valid(json!({ "ssh": { "key": "${env:SSH_KEY}" } })));
    assert!(!valid(json!({ "https": { "key_path": "/k" } })));
    assert!(!valid(json!({ "ssh": { "user": "u", "pass": "p" } })));
    assert!(!valid(json!({ "user": "u", "pass": "p" })));
  }

  /// Writes a config file with one repo, then loads it with the given env vars applied.
  fn try_load_with(vars: &[(&str, &str)]) -> (TempDir, Result<Loaded<DoupBotConfigFile>, ConfigError>) {
    let dir = TempDir::new().unwrap();
    dir.child("doupbot.json").write_str(&config_json(json!({ "origin": "https://github.com/a/b.git" }))).unwrap();
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), env(vars), Vars::new(&no_vars));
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
    assert_eq!(
      loaded.merged.repos[0].auth,
      Some(DoupBotRepoAuth::Https(HttpsAuth { user: "u".into(), pass: "p".into() }))
    );
    assert_eq!(loaded.file.unwrap().repos[0].auth, None);
  }

  #[test]
  fn env_can_supply_a_nested_key_with_underscores() {
    let dir = TempDir::new().unwrap();
    let key_file = dir.child("id_ed25519");
    key_file.write_str(KEY).unwrap();
    dir.child("doupbot.json").write_str(&config_json(json!({ "origin": "git@github.com:a/b.git" }))).unwrap();
    let key_path = key_file.path().to_string_lossy();

    let loaded = load_with_env::<DoupBotConfigFile>(
      Some(dir.path()),
      env(&[("DOUP_BOT_REPOS__0__AUTH__KEY_PATH", &key_path)]),
      Vars::new(&no_vars),
    )
    .unwrap();
    assert_eq!(
      loaded.merged.repos[0].auth,
      Some(DoupBotRepoAuth::Ssh(SshAuth { key: Some(KEY.into()), key_path: Some(key_file.path().to_path_buf()) }))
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
    let loaded = load_with_env::<DoupBotConfigFile>(Some(dir.path()), env, Vars::new(&no_vars)).unwrap();
    assert!(loaded.file.is_none());
    assert_eq!(loaded.merged.repos[0].origin, "https://github.com/c/d.git");
  }

  #[test]
  fn load_or_default_needs_no_file_or_repos() {
    let dir = TempDir::new().unwrap();
    let loaded =
      load_or_default_with_env(Some(dir.path()), env(&[("DOUP_BOT_GIT_BACKEND", "grit")]), Vars::new(&no_vars))
        .unwrap();
    assert!(loaded.file.is_none());
    assert!(loaded.merged.repos.is_empty());
    assert_eq!(loaded.merged.git_backend, GitBackendKind::Grit);

    // The env is still validated.
    let err =
      load_or_default_with_env(Some(dir.path()), env(&[("DOUP_BOT_NOPE", "x")]), Vars::new(&no_vars)).unwrap_err();
    assert!(matches!(err, ConfigError::Schema(_)), "{err:?}");
    let repos = env(&[("DOUP_BOT_REPOS__0__ORIGIN", "https://github.com/c/d.git")]);
    assert_eq!(load_or_default_with_env(Some(dir.path()), repos, Vars::new(&no_vars)).unwrap().merged.repos.len(), 1);

    // As is a file, when one is found.
    dir.child("doupbot.yaml").write_str("repos: []\n").unwrap();
    let err = load_or_default_with_env(Some(dir.path()), env(&[]), Vars::new(&no_vars)).unwrap_err();
    assert!(matches!(err, ConfigError::File { .. }), "{err:?}");
  }
}

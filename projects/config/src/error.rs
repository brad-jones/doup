use std::path::PathBuf;

/// Every way loading, validating or saving a doup config can fail.
///
/// Messages only describe their own context, the underlying cause is always available via
/// [`std::error::Error::source`], so render with `{:#}` (anyhow) or walk the chain to see it all.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
  #[error("failed to determine the current directory")]
  CurrentDir(#[source] std::io::Error),

  #[error("failed to read config file '{}'", path.display())]
  Read { path: PathBuf, source: std::io::Error },

  #[error("failed to write config file '{}'", path.display())]
  Write { path: PathBuf, source: std::io::Error },

  #[error("unsupported config file extension: '{}'", path.display())]
  UnsupportedExtension { path: PathBuf },

  #[error("config has no source path; use to_file instead")]
  NoSource,

  /// Wraps any parse, validation or hydration failure with the file it came from.
  #[error("invalid config file '{}'", path.display())]
  File { path: PathBuf, source: Box<ConfigError> },

  #[error("failed to parse config as JSON")]
  ParseJson(#[source] serde_json::Error),

  #[error("failed to parse config as YAML")]
  ParseYaml(#[source] serde_saphyr::Error),

  #[error("failed to serialize config as JSON")]
  SerializeJson(#[source] serde_json::Error),

  #[error("failed to serialize config as YAML")]
  SerializeYaml(#[source] serde_saphyr::SerializeError),

  /// The violation's message never includes the offending value, as it may be a (resolved) secret.
  #[error("config does not match its schema")]
  Schema(#[source] SchemaViolation),

  #[error("config matched its schema but could not be deserialized")]
  Deserialize(#[source] serde_json::Error),

  #[error("failed to read key '{}'", path.display())]
  ReadSshKey { path: PathBuf, source: std::io::Error },

  /// The var's value is left out, as it may be a secret.
  #[error(
    "env var '{name}' is not a valid config path: segments are separated by `__` and must not be empty, or start or end with `_`"
  )]
  InvalidEnvVar { name: String },

  /// `pointer` is the JSON pointer of the value holding the reference, eg: `/repos/0/auth/pass`.
  #[error(
    "env var '{name}' is not set, it is referenced by the config at '{pointer}' (use `${{env:{name}:-default}}` to make it optional)"
  )]
  UnsetEnvVar { name: String, pointer: String },

  /// The value itself is left out, as it may hold a secret.
  #[error("invalid env var reference in the config at '{pointer}': {reason}")]
  InvalidInterpolation { pointer: String, reason: &'static str },

  /// See [`ConfigFile::load_allowing`](crate::file::ConfigFile::load_allowing), eg: the bot config's `repo_env`.
  #[error(
    "env var '{name}' may not be referenced by the config at '{pointer}' (for a repo config, the bot config's `repo_env` must allow it)"
  )]
  EnvVarNotAllowed { name: String, pointer: String },

  /// `path` is the `key_path` as written; `searched` is every place it was looked for, in order.
  #[error("key file '{}' not found, looked for {}", path.display(), quoted_paths(searched))]
  SshKeyNotFound { path: PathBuf, searched: Vec<PathBuf> },

  #[error("{} is not a valid OpenSSH private key", key_label(path))]
  InvalidSshKey { path: Option<PathBuf>, source: ssh_key::Error },

  #[error("{} must not be protected by a passphrase", key_label(path))]
  EncryptedSshKey { path: Option<PathBuf> },

  #[error("plugin '{plugin}' does not have a valid semver version requirement")]
  InvalidVersionRequirement { plugin: String, source: semver::Error },

  #[error("failed to read lock file '{}'", path.display())]
  ReadLock { path: PathBuf, source: std::io::Error },

  #[error("failed to write lock file '{}'", path.display())]
  WriteLock { path: PathBuf, source: std::io::Error },

  #[error("failed to parse lock file")]
  ParseLock(#[source] toml::de::Error),

  #[error("failed to serialize lock file")]
  SerializeLock(#[source] toml::ser::Error),

  #[error("lock file version {version} is not supported, it was probably written by a newer doup")]
  UnsupportedLockVersion { version: u64 },

  /// `pointer` is the JSON pointer of the value holding the reference, eg: `/with/github_token`.
  #[error("secret '{name}', referenced by plugin '{plugin}' at '{pointer}', is not one of the bot config's `secrets`")]
  UnknownSecret { name: String, plugin: String, pointer: String },

  #[error("plugin '{plugin}' references secrets, so it needs network access, but its `network` is false")]
  SecretsNeedNetwork { plugin: String },

  #[error(
    "plugin '{plugin}' references secret '{name}', which is minted by doup's proxy with OIDC, but the proxy is disabled"
  )]
  OidcNeedsProxy { name: String, plugin: String },

  /// `pointer` is the JSON pointer of the rule, eg: `/network/deny/0`.
  #[error("invalid network rule in the config at '{pointer}'")]
  InvalidNetworkRule { pointer: String, source: doup_proxy::rules::RuleError },
}

/// Why a config does not match its schema, see [`ConfigError::Schema`].
///
/// Says where the violation is (a JSON pointer) but masks the offending value, as it may be a secret, eg: a
/// password resolved from `${env:...}`. So, unlike a `jsonschema::ValidationError`, it never holds the value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}{}", location(pointer))]
pub struct SchemaViolation {
  pointer: String,
  message: String,
}

impl SchemaViolation {
  /// The JSON pointer of the value that violates the schema, eg: `/repos/0/auth`. Empty for the whole config.
  pub fn pointer(&self) -> &str {
    &self.pointer
  }
}

impl From<jsonschema::ValidationError<'_>> for SchemaViolation {
  fn from(error: jsonschema::ValidationError<'_>) -> Self {
    Self { pointer: error.instance_path().to_string(), message: error.masked().to_string() }
  }
}

fn location(pointer: &str) -> String {
  match pointer {
    "" => String::new(),
    pointer => format!(" (at '{pointer}')"),
  }
}

fn key_label(path: &Option<PathBuf>) -> String {
  match path {
    Some(path) => format!("key file '{}'", path.display()),
    None => "key".to_string(),
  }
}

fn quoted_paths(paths: &[PathBuf]) -> String {
  paths.iter().map(|path| format!("'{}'", path.display())).collect::<Vec<_>>().join(" and ")
}

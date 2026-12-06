use super::interpolate::{self, Vars};
use super::{ConfigError, env, yaml_patch};
use jsonschema::ValidationError;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::env::current_dir;
use std::fs::{read_to_string, write};
use std::path::{Path, PathBuf};

/// Which view of a config a value belongs to, see [`ConfigFile::hydrate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
  /// Exactly as written, `${env:...}` references and all. Can be saved without leaking secrets.
  Literal,

  /// With env overrides merged, `${env:...}` references resolved & config wide defaults
  /// (eg: the repo config's top-level `with`) applied. The view to read config from.
  Resolved,
}

/// The result of [`ConfigFile::load`].
#[derive(Debug)]
pub struct Loaded<T> {
  /// Exactly what is in the file ([`View::Literal`]), env overrides excluded. Keeps its source so `save` works.
  /// `None` when no config file was found.
  pub file: Option<T>,

  /// The file with env overrides applied ([`View::Resolved`]). Has no source, so it can never be saved.
  pub merged: T,
}

/// [`ConfigFile::load`] with the env supplied by the caller rather than read from the process.
/// `env` is merged over the file before validating, so it may be a partial override.
/// `vars` looks up the env vars that `${env:...}` references resolve to.
/// A free function (not a trait method) so it stays out of the trait's public API; tests use it.
pub(super) fn load_with_env<T: ConfigFile>(
  start_dir: Option<&Path>,
  env: Value,
  vars: Vars<'_>,
) -> Result<Loaded<T>, ConfigError> {
  let file = match T::locate_file(start_dir)? {
    Some(path) => Some(T::from_file(&path)?),
    None => None,
  };

  let mut merged = match &file {
    Some(file) => serde_json::to_value(file).map_err(ConfigError::SerializeJson)?,
    None => Value::Object(Default::default()),
  };
  env::merge(&mut merged, env);
  // `source` is `#[serde(skip)]` so the merged instance comes back without one, but relative
  // paths in it (from the file or the env) still resolve against the file's dir.
  let base_dir = file.as_ref().and_then(ConfigFile::source).and_then(Path::parent);
  let merged = resolved(merged, base_dir, vars)?;

  Ok(Loaded { file, merged })
}

/// Builds the [`View::Resolved`] view of `instance`: resolves its `${env:...}` references with `vars`, then
/// validates, deserializes & hydrates it like [`ConfigFile::validated`], before applying config wide defaults.
pub(super) fn resolved<T: ConfigFile>(
  mut instance: Value,
  base_dir: Option<&Path>,
  vars: Vars<'_>,
) -> Result<T, ConfigError> {
  interpolate::resolve(&mut instance, vars, T::SECRET_REFS)?;
  let mut config = deserialize::<T>(instance, base_dir, View::Resolved)?;
  config.apply_defaults();
  Ok(config)
}

fn deserialize<T: ConfigFile>(instance: Value, base_dir: Option<&Path>, view: View) -> Result<T, ConfigError> {
  (T::VALIDATE)(&instance).map_err(|e| ConfigError::Schema(e.into()))?;
  let mut config: T = serde_json::from_value(instance).map_err(ConfigError::Deserialize)?;
  config.hydrate(base_dir, view)?;
  Ok(config)
}

pub trait ConfigFile: Serialize + DeserializeOwned + Sized {
  /// The `validate` function of the type's embedded `#[jsonschema::validator]`.
  const VALIDATE: for<'i> fn(&'i Value) -> Result<(), ValidationError<'i>>;

  /// The name(s) of the config file(s) that locate_file will search for.
  const DEFAULT_NAMES: &'static [&'static str];

  /// Env vars named `<ENV_PREFIX>_<PATH>` are read by `from_env` and `load`, with `__` between
  /// `<PATH>`'s segments, eg: `DOUP_FOO_SOME_KEY__0__BAR=x`. See [`env`](mod@env).
  /// Must be non-empty and unique among configs (`<ENV_PREFIX>_` must not prefix another's),
  /// except for scopes passed to `load`/`from_env`, which deliberately extend it (eg: `DOUP_REPO_0`).
  const ENV_PREFIX: &'static str;

  /// When true, `locate_file` searches no higher than the first dir containing `.git` (a repo's
  /// root), so it never picks up a config from outside the repo.
  const STOP_AT_GIT_ROOT: bool = false;

  /// Whether the config's values may hold `${secret:...}` references, which the env vars they resolve to may not, see
  /// [`crate::resolve`].
  const SECRET_REFS: bool = false;

  // Used by `save` to save a loaded file back to the same place it came from.
  fn source(&self) -> Option<&Path>;

  /// Used by `from_file`` to store the file path into memory so that
  /// after loading the file, it can be saved back to the same file.
  fn set_source(&mut self, path: PathBuf);

  /// Runs after every successful schema validation & deserialization,
  /// for work the schema can't express (eg: reading a referenced file into memory).
  ///
  /// `base_dir` is the dir of the config file the values came from, if any, for resolving
  /// relative paths against.
  ///
  /// In the [`View::Literal`] view values may still hold `${env:...}` references, which are only
  /// resolved in the [`View::Resolved`] view, so values using that syntax should be left alone.
  fn hydrate(&mut self, _base_dir: Option<&Path>, _view: View) -> Result<(), ConfigError> {
    Ok(())
  }

  /// Runs on the [`View::Resolved`] view only, after [`Self::hydrate`], to fill values in from config wide
  /// defaults, eg: the repo config's top-level `with`. The literal view is left as written so it can be saved.
  fn apply_defaults(&mut self) {}

  /// Recurses up from the given start_dir (defaulting to the current working directory)
  /// looking for the standard doup config file names, returning the first match otherwise None.
  /// Earlier `DEFAULT_NAMES` win within a dir. See [`Self::STOP_AT_GIT_ROOT`].
  fn locate_file(start_dir: Option<&Path>) -> Result<Option<PathBuf>, ConfigError> {
    let dir = match start_dir {
      Some(d) => d.to_path_buf(),
      None => current_dir().map_err(ConfigError::CurrentDir)?,
    };

    for dir in dir.ancestors() {
      let found = Self::DEFAULT_NAMES.iter().map(|name| dir.join(name)).find(|candidate| candidate.is_file());
      if found.is_some() {
        return Ok(found);
      }
      // `exists` as `.git` is a file, not a dir, in a linked worktree.
      if Self::STOP_AT_GIT_ROOT && dir.join(".git").exists() {
        break;
      }
    }
    Ok(None)
  }

  /// Convenience function for the default case of loading a config file, with env overrides.
  /// Conceptually the same as: `ConfigFile::from_file(ConfigFile::locate_file()) + ConfigFile::from_env()`.
  /// `start_dir` sets the initial search dir used by `locate_file`, otherwise the current working directory is used.
  ///
  /// If no config file is found, the merged result is built from the env alone.
  ///
  /// `env_prefix` optionally names a further env prefix layered over `ENV_PREFIX`,
  /// eg: `DOUP_REPO_0` so that `DOUP_REPO_0_PLATFORM__USE` beats `DOUP_REPO_PLATFORM__USE`.
  ///
  /// The merged result must still satisfy the schema as a whole, so an override that produces an
  /// invalid combination (eg: adding a `pass` to a repo whose file entry uses a `key`) is an error.
  ///
  /// `${env:...}` references in the merged result (from the file or the env) are resolved against the
  /// process environment, see [`View::Resolved`]. The `file` instance keeps them as written.
  ///
  /// Most of the time if you are just reading config, you will want the `merged` instance.
  /// If you want to persist any changes to the config, use the returned `file` instance.
  fn load(start_dir: Option<&Path>, env_prefix: Option<&str>) -> Result<Loaded<Self>, ConfigError> {
    load_with_env(start_dir, env::env_value(Self::ENV_PREFIX, env_prefix)?, Vars::process())
  }

  /// [`Self::load`], except that `${env:...}` references may only name env vars that `allow` returns true for. Use it
  /// when the config is less trusted than the process, eg: a repo's config, written by anyone who can commit to it,
  /// shouldn't be able to read every secret the bot has.
  ///
  /// A reference to a var that is not allowed is never read: it is treated as unset when it has a default
  /// (`${env:NAME:-default}`), otherwise it fails with [`ConfigError::EnvVarNotAllowed`].
  fn load_allowing(
    start_dir: Option<&Path>,
    env_prefix: Option<&str>,
    allow: &dyn Fn(&str) -> bool,
  ) -> Result<Loaded<Self>, ConfigError> {
    load_with_env(start_dir, env::env_value(Self::ENV_PREFIX, env_prefix)?, Vars::process().allowing(allow))
  }

  /// Saves the config back to the file it was loaded from.
  ///
  /// A YAML file is edited in place, only the values that changed are rewritten, so its comments & formatting are
  /// kept. Should that not be possible it's rewritten whole, like [`Self::to_file`], as is a JSON file.
  ///
  /// Fails with [`ConfigError::NoSource`] if the config was not loaded from a file.
  fn save(&self) -> Result<(), ConfigError> {
    let Some(path) = self.source() else {
      return Err(ConfigError::NoSource);
    };
    if matches!(path.extension().and_then(|e| e.to_str()), Some("yaml" | "yml"))
      && let Ok(original) = read_to_string(path)
    {
      let new = self.to_yaml()?;
      let data = yaml_patch::patch(&original, &new).unwrap_or(new);
      return write(path, data).map_err(|source| ConfigError::Write { path: path.to_path_buf(), source });
    }
    self.to_file(path)
  }

  /// Hydrates a new instance of the config file from a given file path, either JSON or YAML.
  ///
  /// Parse, validation & hydration failures are wrapped in [`ConfigError::File`] to name the file.
  fn from_file(path: &Path) -> Result<Self, ConfigError> {
    let data = read_to_string(path).map_err(|source| ConfigError::Read { path: path.to_path_buf(), source })?;
    let instance = match path.extension().and_then(|e| e.to_str()) {
      Some("json") => parse_json(&data),
      Some("yaml" | "yml") => parse_yaml(&data),
      _ => return Err(ConfigError::UnsupportedExtension { path: path.to_path_buf() }),
    };
    let mut config = instance
      .and_then(|instance| Self::validated(instance, path.parent()))
      .map_err(|source| ConfigError::File { path: path.to_path_buf(), source: Box::new(source) })?;
    config.set_source(path.to_path_buf());
    Ok(config)
  }

  /// Saves the current instance of the config file to the given file path.
  /// Selecting the final representation (JSON or YAML) based on the file extension.
  fn to_file(&self, path: &Path) -> Result<(), ConfigError> {
    let data = match path.extension().and_then(|e| e.to_str()) {
      Some("json") => self.to_json()?,
      Some("yaml" | "yml") => self.to_yaml()?,
      _ => return Err(ConfigError::UnsupportedExtension { path: path.to_path_buf() }),
    };
    write(path, data).map_err(|source| ConfigError::Write { path: path.to_path_buf(), source })
  }

  /// Takes a parsed json value, validates it against the the json schema,
  /// returning the final type if valid or the json schema validation errors.
  /// `base_dir` is passed on to [`Self::hydrate`].
  ///
  /// The result is the [`View::Literal`] view: `${env:...}` references are checked to be well formed
  /// but kept as written, and no config wide defaults are applied.
  fn validated(mut instance: Value, base_dir: Option<&Path>) -> Result<Self, ConfigError> {
    interpolate::check(&mut instance)?;
    deserialize(instance, base_dir, View::Literal)
  }

  /// Hydrates a new instance of the config file from a JSON string.
  /// Relative paths in it resolve against the current dir.
  fn from_json(value: &str) -> Result<Self, ConfigError> {
    Self::validated(parse_json(value)?, None)
  }

  /// Serializes the config file into it's JSON representation.
  fn to_json(&self) -> Result<String, ConfigError> {
    serde_json::to_string_pretty(self).map_err(ConfigError::SerializeJson)
  }

  /// Hydrates a new instance of the config file from a YAML string.
  /// Relative paths in it resolve against the current dir.
  fn from_yaml(value: &str) -> Result<Self, ConfigError> {
    Self::validated(parse_yaml(value)?, None)
  }

  /// Serializes the config file into it's YAML representation.
  fn to_yaml(&self) -> Result<String, ConfigError> {
    serde_saphyr::to_string(self).map_err(ConfigError::SerializeYaml)
  }

  /// Hydrates a new instance of the config file from the process environment alone.
  /// Env values are always strings and keys are lowercased, see [`env::env_value`].
  /// `env_prefix` is layered over `ENV_PREFIX` as per `load`. The result is the [`View::Resolved`] view.
  fn from_env(env_prefix: Option<&str>) -> Result<Self, ConfigError> {
    resolved(env::env_value(Self::ENV_PREFIX, env_prefix)?, None, Vars::process())
  }
}

fn parse_json(value: &str) -> Result<Value, ConfigError> {
  serde_json::from_str(value).map_err(ConfigError::ParseJson)
}

fn parse_yaml(value: &str) -> Result<Value, ConfigError> {
  serde_saphyr::from_str(value).map_err(ConfigError::ParseYaml)
}

#[cfg(test)]
mod tests {
  use super::*;
  use assert_fs::{TempDir, prelude::*};
  use serde::Deserialize;

  /// A minimal config, with names unlikely to exist above the temp dir.
  #[derive(Debug, PartialEq, Serialize, Deserialize)]
  struct TestConfig {
    name: String,

    #[serde(skip)]
    source: Option<PathBuf>,
  }

  impl ConfigFile for TestConfig {
    const VALIDATE: for<'i> fn(&'i Value) -> Result<(), ValidationError<'i>> = |_| Ok(());
    const DEFAULT_NAMES: &'static [&'static str] =
      &["doup-config-test.json", "doup-config-test.yaml", "doup-config-test.yml"];
    const ENV_PREFIX: &'static str = "DOUP_CONFIG_TEST";

    fn source(&self) -> Option<&Path> {
      self.source.as_deref()
    }

    fn set_source(&mut self, path: PathBuf) {
      self.source = Some(path)
    }
  }

  fn locate(start: &Path) -> Option<PathBuf> {
    TestConfig::locate_file(Some(start)).unwrap()
  }

  #[test]
  fn locate_file_finds_a_file_in_a_parent_dir() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.json");
    file.touch().unwrap();
    let start = dir.child("a/b");
    start.create_dir_all().unwrap();
    assert_eq!(locate(start.path()), Some(file.path().to_path_buf()));
  }

  #[test]
  fn locate_file_prefers_the_nearest_dir() {
    let dir = TempDir::new().unwrap();
    dir.child("doup-config-test.json").touch().unwrap();
    let nearer = dir.child("a/doup-config-test.yml");
    nearer.touch().unwrap();
    let start = dir.child("a/b");
    start.create_dir_all().unwrap();
    assert_eq!(locate(start.path()), Some(nearer.path().to_path_buf()));
  }

  #[test]
  fn locate_file_prefers_earlier_names_within_a_dir() {
    let dir = TempDir::new().unwrap();
    for name in TestConfig::DEFAULT_NAMES {
      dir.child(name).touch().unwrap();
    }
    assert_eq!(locate(dir.path()), Some(dir.path().join("doup-config-test.json")));

    std::fs::remove_file(dir.child("doup-config-test.json").path()).unwrap();
    assert_eq!(locate(dir.path()), Some(dir.path().join("doup-config-test.yaml")));
  }

  #[test]
  fn locate_file_skips_dirs_with_a_config_name() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.json");
    file.touch().unwrap();
    let start = dir.child("a");
    start.child("doup-config-test.json").create_dir_all().unwrap();
    assert_eq!(locate(start.path()), Some(file.path().to_path_buf()));
  }

  #[test]
  fn locate_file_searches_past_git_roots_by_default() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.json");
    file.touch().unwrap();
    let repo = dir.child("repo");
    repo.child(".git").create_dir_all().unwrap();
    assert_eq!(locate(repo.path()), Some(file.path().to_path_buf()));
  }

  #[test]
  fn save_writes_yaml_back_to_a_yaml_file() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.yaml");
    file.write_str("name: a\n").unwrap();

    let mut config = TestConfig::from_file(file.path()).unwrap();
    config.name = "b".into();
    config.save().unwrap();

    let saved = std::fs::read_to_string(file.path()).unwrap();
    assert!(parse_json(&saved).is_err(), "{saved}");
    assert_eq!(TestConfig::from_file(file.path()).unwrap(), config);
  }

  #[test]
  fn save_keeps_the_comments_of_a_yaml_file() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.yml");
    file.write_str("# A comment.\nname: a # the name\n").unwrap();

    let mut config = TestConfig::from_file(file.path()).unwrap();
    config.name = "b".into();
    config.save().unwrap();
    assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "# A comment.\nname: b # the name\n");
  }

  #[test]
  fn to_file_rejects_an_unsupported_extension() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.toml");
    let config = TestConfig { name: "a".into(), source: None };
    let err = config.to_file(file.path()).unwrap_err();
    assert!(matches!(err, ConfigError::UnsupportedExtension { ref path } if path == file.path()), "{err:?}");
    assert!(!file.exists());
  }

  fn vars(name: &str) -> Option<String> {
    (name == "NAME").then(|| "resolved".to_string())
  }

  #[test]
  fn load_resolves_references_while_the_file_keeps_them_for_saving() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.yaml");
    file.write_str("name: ${env:NAME}\n").unwrap();

    let loaded = load_with_env::<TestConfig>(Some(dir.path()), Value::Null, Vars::new(&vars)).unwrap();
    assert_eq!(loaded.merged.name, "resolved");
    let literal = loaded.file.unwrap();
    assert_eq!(literal.name, "${env:NAME}");
    literal.save().unwrap();
    assert_eq!(TestConfig::from_file(file.path()).unwrap().name, "${env:NAME}");
  }

  #[test]
  fn env_overrides_may_hold_references() {
    let dir = TempDir::new().unwrap();
    let env = serde_json::json!({ "name": "x-${env:NAME}" });
    let loaded = load_with_env::<TestConfig>(Some(dir.path()), env, Vars::new(&vars)).unwrap();
    assert_eq!(loaded.merged.name, "x-resolved");
  }

  #[test]
  fn unset_references_fail_to_load_but_not_to_read_the_file() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.json");
    file.write_str(r#"{ "name": "${env:UNSET}" }"#).unwrap();
    assert!(TestConfig::from_file(file.path()).is_ok());

    let err = load_with_env::<TestConfig>(Some(dir.path()), Value::Null, Vars::new(&vars)).unwrap_err();
    assert!(matches!(err, ConfigError::UnsetEnvVar { ref name, ref pointer } if name == "UNSET" && pointer == "/name"));
  }

  #[test]
  fn malformed_references_fail_to_read_the_file() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("doup-config-test.json");
    file.write_str(r#"{ "name": "${env:NAME" }"#).unwrap();
    let err = TestConfig::from_file(file.path()).unwrap_err();
    let ConfigError::File { source, .. } = &err else { panic!("{err:?}") };
    assert!(matches!(**source, ConfigError::InvalidInterpolation { .. }), "{err:?}");
  }
}

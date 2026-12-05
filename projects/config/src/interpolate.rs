//! Resolves `${env:NAME}` references in a config's string values against environment variables.
//!
//! - `${env:NAME}` is replaced by the value of `NAME`. It is an error for `NAME` to be unset.
//! - `${env:NAME:-default}` falls back to `default` when `NAME` is unset or empty, as in a POSIX shell.
//!   The default is taken literally & ends at the first `}`.
//! - `$${env:` gives a literal `${env:`, for a value that must contain that text.
//!
//! `NAME` must match `[A-Za-z_][A-Za-z0-9_]*`. Anything else starting with `${` (eg: `${{ x }}` or `${FOO}`)
//! is left as it is, so other templating passes through untouched. A reference may appear anywhere in a
//! string, any number of times. Only values are resolved, never object keys.
//!
//! Resolution is a single pass, so a variable's value is never itself scanned for references.
//!
//! Which vars may be referenced can be restricted, see [`Vars::allowing`]. A reference to a var that is not allowed
//! is treated as unset when it has a default, & is otherwise an error, so the var is never read.
//!
//! The repo config's `with` may also reference the bot config's secrets as `${secret:NAME}`, see
//! [`replace_secret_refs`]. These are never resolved here, & `${secret:` in the value of an env var is escaped as it's
//! inserted (to `$${secret:`), so an env var can never smuggle in a secret reference. `$${secret:` gives a literal
//! `${secret:`.

use super::ConfigError;
use serde_json::Value;

/// Where `${env:...}` references are resolved from.
#[derive(Clone, Copy)]
pub(crate) struct Vars<'a> {
  lookup: &'a dyn Fn(&str) -> Option<String>,
  allow: &'a dyn Fn(&str) -> bool,
}

impl<'a> Vars<'a> {
  /// Vars looked up by name with `lookup`, `None` when unset. Every var may be referenced.
  pub(crate) fn new(lookup: &'a dyn Fn(&str) -> Option<String>) -> Self {
    Self { lookup, allow: &allow_any }
  }

  /// Only vars that `allow` returns true for may be referenced.
  pub(crate) fn allowing(self, allow: &'a dyn Fn(&str) -> bool) -> Self {
    Self { allow, ..self }
  }

  /// The vars of the process environment. A var that is not valid unicode counts as unset.
  pub(crate) fn process() -> Self {
    Self::new(&process_var)
  }
}

fn allow_any(_: &str) -> bool {
  true
}

fn process_var(name: &str) -> Option<String> {
  std::env::var(name).ok()
}

const OPEN: &str = "${env:";
const ESCAPED_OPEN: &str = "$${env:";
const SECRET_OPEN: &str = "${secret:";
const ESCAPED_SECRET_OPEN: &str = "$${secret:";

/// Whether `text` uses the interpolation syntax at all, escaped or not.
pub(crate) fn has_refs(text: &str) -> bool {
  text.contains(OPEN)
}

/// Replaces every reference in every string value of `value`, looking vars up with `vars`. With
/// `escape_secret_refs`, `${secret:` in a var's value is escaped, see the [module docs](self).
///
/// # Errors
///
/// [`ConfigError::UnsetEnvVar`] for a reference to an unset var that has no default,
/// [`ConfigError::EnvVarNotAllowed`] for one to a var that may not be referenced & has no default, or
/// [`ConfigError::InvalidInterpolation`] for a malformed reference.
pub(crate) fn resolve(value: &mut Value, vars: Vars<'_>, escape_secret_refs: bool) -> Result<(), ConfigError> {
  walk(value, &mut String::new(), &mut |text, _| render(text, vars, escape_secret_refs))
}

/// Checks every reference in `value` is well formed, without resolving any of them.
///
/// # Errors
///
/// [`ConfigError::InvalidInterpolation`] for a malformed reference.
pub(crate) fn check(value: &mut Value) -> Result<(), ConfigError> {
  walk(value, &mut String::new(), &mut |text, _| render(text, Vars::new(&empty_var), false).map(|_| None))
}

/// Replaces every `${secret:NAME}` reference in every string value of `value` with what `replace` returns for its
/// `NAME` & the JSON pointer of the value holding it. `$${secret:` gives a literal `${secret:`. `pointer` is the JSON
/// pointer of `value` itself, prefixed to that of each string in it.
///
/// # Errors
///
/// [`ConfigError::InvalidInterpolation`] for a malformed reference, or whatever `replace` fails with.
pub(crate) fn replace_secret_refs(
  value: &mut Value,
  pointer: &str,
  replace: &mut dyn FnMut(&str, &str) -> Result<String, ConfigError>,
) -> Result<(), ConfigError> {
  walk(value, &mut pointer.to_string(), &mut |text, pointer| render_secrets(text, &mut |name| replace(name, pointer)))
}

/// Checks every `${secret:NAME}` reference in `value` is well formed, without replacing any of them.
///
/// # Errors
///
/// [`ConfigError::InvalidInterpolation`] for a malformed reference.
pub(crate) fn check_secret_refs(value: &Value, pointer: &str) -> Result<(), ConfigError> {
  replace_secret_refs(&mut value.clone(), pointer, &mut |_, _| Ok(String::new()))
}

/// Renders the secret references in `text`, `None` when it has none & so is unchanged.
fn render_secrets(
  text: &str,
  replace: &mut dyn FnMut(&str) -> Result<String, ConfigError>,
) -> Result<Option<String>, Problem> {
  if !text.contains(SECRET_OPEN) {
    return Ok(None);
  }
  let mut out = String::with_capacity(text.len());
  let mut rest = text;
  while let Some(start) = rest.find('$') {
    out.push_str(&rest[..start]);
    rest = &rest[start..];
    if let Some(after) = rest.strip_prefix(ESCAPED_SECRET_OPEN) {
      out.push_str(SECRET_OPEN);
      rest = after;
    } else if let Some(after) = rest.strip_prefix(SECRET_OPEN) {
      let end = after.find('}').ok_or(Problem::Invalid("a `${secret:` reference is missing its closing `}`"))?;
      let name = &after[..end];
      if !is_valid_secret_name(name) {
        return Err(Problem::Invalid("a `${secret:NAME}` reference needs a NAME matching `[a-z][a-z0-9_]*`"));
      }
      out.push_str(&replace(name).map_err(Problem::Config)?);
      rest = &after[end + 1..];
    } else {
      out.push('$');
      rest = &rest[1..];
    }
  }
  out.push_str(rest);
  Ok(Some(out))
}

/// Whether `name` may name a secret: snake_case, like every other key.
pub(crate) fn is_valid_secret_name(name: &str) -> bool {
  let mut bytes = name.bytes();
  bytes.next().is_some_and(|b| b.is_ascii_lowercase())
    && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn empty_var(_: &str) -> Option<String> {
  Some(String::new())
}

/// Why a string could not be rendered.
enum Problem {
  Unset(String),
  NotAllowed(String),
  Invalid(&'static str),
  Config(ConfigError),
}

/// Visits every string in `value`, replacing it with what `f` returns, if anything.
/// `pointer` is the JSON pointer of `value`, used to say where any problem is.
fn walk(
  value: &mut Value,
  pointer: &mut String,
  f: &mut impl FnMut(&str, &str) -> Result<Option<String>, Problem>,
) -> Result<(), ConfigError> {
  match value {
    Value::String(text) => match f(text, pointer.as_str()) {
      Ok(Some(rendered)) => *text = rendered,
      Ok(None) => {}
      Err(Problem::Unset(name)) => return Err(ConfigError::UnsetEnvVar { name, pointer: pointer.clone() }),
      Err(Problem::NotAllowed(name)) => {
        return Err(ConfigError::EnvVarNotAllowed { name, pointer: pointer.clone() });
      }
      Err(Problem::Invalid(reason)) => {
        return Err(ConfigError::InvalidInterpolation { pointer: pointer.clone(), reason });
      }
      Err(Problem::Config(err)) => return Err(err),
    },
    Value::Array(items) => {
      for (index, item) in items.iter_mut().enumerate() {
        with_segment(pointer, &index.to_string(), |pointer| walk(item, pointer, f))?;
      }
    }
    Value::Object(entries) => {
      for (key, item) in entries.iter_mut() {
        with_segment(pointer, key, |pointer| walk(item, pointer, f))?;
      }
    }
    Value::Null | Value::Bool(_) | Value::Number(_) => {}
  }
  Ok(())
}

/// Runs `f` with `segment` (escaped as per RFC 6901) appended to `pointer`, then removes it again.
fn with_segment<T>(pointer: &mut String, segment: &str, f: impl FnOnce(&mut String) -> T) -> T {
  let len = pointer.len();
  pointer.push('/');
  pointer.push_str(&segment.replace('~', "~0").replace('/', "~1"));
  let result = f(pointer);
  pointer.truncate(len);
  result
}

/// Renders the references in `text`, `None` when it has none & so is unchanged.
fn render(text: &str, vars: Vars<'_>, escape_secret_refs: bool) -> Result<Option<String>, Problem> {
  if !has_refs(text) {
    return Ok(None);
  }

  let mut out = String::with_capacity(text.len());
  let mut rest = text;
  while let Some(start) = rest.find('$') {
    out.push_str(&rest[..start]);
    rest = &rest[start..];
    if let Some(after) = rest.strip_prefix(ESCAPED_OPEN) {
      out.push_str(OPEN);
      rest = after;
    } else if let Some(after) = rest.strip_prefix(OPEN) {
      let end = after.find('}').ok_or(Problem::Invalid("a `${env:` reference is missing its closing `}`"))?;
      let (name, default) = match after[..end].split_once(":-") {
        Some((name, default)) => (name, Some(default)),
        None => (&after[..end], None),
      };
      if !is_valid_name(name) {
        return Err(Problem::Invalid("a `${env:NAME}` reference needs a NAME matching `[A-Za-z_][A-Za-z0-9_]*`"));
      }
      let allowed = (vars.allow)(name);
      let escape = |value: String| match escape_secret_refs {
        true => value.replace(SECRET_OPEN, ESCAPED_SECRET_OPEN),
        false => value,
      };
      match (allowed.then(|| (vars.lookup)(name)).flatten(), default) {
        (Some(value), None) => out.push_str(&escape(value)),
        (Some(value), Some(_)) if !value.is_empty() => out.push_str(&escape(value)),
        (_, Some(default)) => out.push_str(default),
        (None, None) if !allowed => return Err(Problem::NotAllowed(name.to_owned())),
        (None, None) => return Err(Problem::Unset(name.to_owned())),
      }
      rest = &after[end + 1..];
    } else {
      out.push('$');
      rest = &rest[1..];
    }
  }
  out.push_str(rest);
  Ok(Some(out))
}

fn is_valid_name(name: &str) -> bool {
  let mut bytes = name.bytes();
  bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
    && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  fn vars(name: &str) -> Option<String> {
    match name {
      "TOKEN" => Some("abc".into()),
      "EMPTY" => Some(String::new()),
      "SELF_REF" => Some("${env:TOKEN}".into()),
      "SECRET_REF" => Some("x${secret:token}".into()),
      _ => None,
    }
  }

  fn resolved(value: Value) -> Result<Value, ConfigError> {
    let mut value = value;
    resolve(&mut value, Vars::new(&vars), false)?;
    Ok(value)
  }

  #[test]
  fn resolves_references_anywhere_in_any_string_value() {
    let value = json!({
      "a": "${env:TOKEN}",
      "b": ["x-${env:TOKEN}-y", { "c": "${env:TOKEN}${env:TOKEN}" }],
      "${env:TOKEN}": 1,
      "d": true,
    });
    let expected = json!({ "a": "abc", "b": ["x-abc-y", { "c": "abcabc" }], "${env:TOKEN}": 1, "d": true });
    assert_eq!(resolved(value).unwrap(), expected);
  }

  #[test]
  fn defaults_apply_when_unset_or_empty() {
    for (text, expected) in [
      ("${env:NOPE:-fallback}", "fallback"),
      ("${env:EMPTY:-fallback}", "fallback"),
      ("${env:TOKEN:-fallback}", "abc"),
      ("${env:NOPE:-}", ""),
      ("${env:NOPE:-a:-b}", "a:-b"),
      ("${env:EMPTY}", ""),
    ] {
      assert_eq!(resolved(json!(text)).unwrap(), json!(expected), "{text}");
    }
  }

  #[test]
  fn other_dollar_syntax_is_left_alone() {
    for text in ["${{ secrets.X }}", "${FOO}", "$env:FOO", "a$b", "$", "$$", "${ env:TOKEN}", "${ENV:TOKEN}"] {
      assert_eq!(resolved(json!(text)).unwrap(), json!(text), "{text}");
    }
  }

  #[test]
  fn escaped_references_are_literal() {
    assert_eq!(resolved(json!("$${env:TOKEN} ${env:TOKEN}")).unwrap(), json!("${env:TOKEN} abc"));
  }

  #[test]
  fn values_are_not_rescanned() {
    assert_eq!(resolved(json!("${env:SELF_REF}")).unwrap(), json!("${env:TOKEN}"));
  }

  #[test]
  fn unset_vars_are_an_error_naming_where() {
    let err = resolved(json!({ "repos": [{ "a/b~c": "${env:NOPE}" }] })).unwrap_err();
    assert!(
      matches!(err, ConfigError::UnsetEnvVar { ref name, ref pointer } if name == "NOPE" && pointer == "/repos/0/a~1b~0c"),
      "{err:?}"
    );
  }

  #[test]
  fn malformed_references_are_an_error() {
    for text in ["${env:TOKEN", "${env:}", "${env:1X}", "${env:A-B}", "${env::-x}", "${env:A B}"] {
      let err = resolved(json!({ "a": text })).unwrap_err();
      assert!(matches!(err, ConfigError::InvalidInterpolation { ref pointer, .. } if pointer == "/a"), "{text}");
    }
  }

  #[test]
  fn vars_that_are_not_allowed_are_never_read() {
    let only_empty = |name: &str| name == "EMPTY";
    let resolved = |text: &str| {
      let mut value = json!({ "a": text });
      resolve(&mut value, Vars::new(&vars).allowing(&only_empty), false).map(|_| value["a"].clone())
    };
    assert_eq!(resolved("${env:EMPTY}").unwrap(), json!(""));
    assert_eq!(resolved("${env:TOKEN:-fallback}").unwrap(), json!("fallback"));
    let err = resolved("${env:TOKEN}").unwrap_err();
    assert!(
      matches!(err, ConfigError::EnvVarNotAllowed { ref name, ref pointer } if name == "TOKEN" && pointer == "/a"),
      "{err:?}"
    );
  }

  #[test]
  fn check_validates_syntax_without_resolving() {
    let mut value = json!({ "a": "${env:NOPE}", "b": "$${env:X}" });
    check(&mut value).unwrap();
    assert_eq!(value, json!({ "a": "${env:NOPE}", "b": "$${env:X}" }));

    let err = check(&mut json!({ "a": "${env:" })).unwrap_err();
    assert!(matches!(err, ConfigError::InvalidInterpolation { .. }), "{err:?}");
  }

  #[test]
  fn secret_refs_in_env_values_are_escaped_when_asked() {
    let mut value = json!("${env:SECRET_REF}");
    resolve(&mut value, Vars::new(&vars), true).unwrap();
    assert_eq!(value, json!("x$${secret:token}"));
    let mut value = json!("${env:SECRET_REF} ${secret:a}");
    resolve(&mut value, Vars::new(&vars), false).unwrap();
    assert_eq!(value, json!("x${secret:token} ${secret:a}"));
  }

  #[test]
  fn secret_refs_are_replaced_by_name_and_pointer() {
    let mut value =
      json!({ "a": "Bearer ${secret:token}", "b": ["$${secret:literal}", "${secret:x_1}${secret:token}"] });
    let mut seen = Vec::new();
    replace_secret_refs(&mut value, "/with", &mut |name, pointer| {
      seen.push(format!("{name}@{pointer}"));
      Ok(name.to_uppercase())
    })
    .unwrap();
    assert_eq!(value, json!({ "a": "Bearer TOKEN", "b": ["${secret:literal}", "X_1TOKEN"] }));
    assert_eq!(seen, ["token@/with/a", "x_1@/with/b/1", "token@/with/b/1"]);
  }

  #[test]
  fn malformed_secret_refs_are_an_error() {
    for text in ["${secret:token", "${secret:}", "${secret:Token}", "${secret:1x}", "${secret:a-b}"] {
      let err = check_secret_refs(&json!({ "a": text }), "/with").unwrap_err();
      assert!(matches!(err, ConfigError::InvalidInterpolation { ref pointer, .. } if pointer == "/with/a"), "{text}");
    }
    check_secret_refs(&json!({ "a": "${secret:ok} $${secret:Not-Checked" }), "").unwrap();
  }
}

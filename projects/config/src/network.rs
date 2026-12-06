//! How plugins reach the network: the bot config's `secrets`, `network` & `proxy`, & each plugin's `network`. Every
//! request a plugin makes goes through doup's proxy, see [`doup_proxy`] & [`crate::resolve`].

use crate::ConfigError;
use crate::file::View;
use crate::interpolate;
use doup_proxy::rules::Rule;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use doup_proxy::spec::{CacheOptions, OidcCredential, SecretSource};

/// A secret that plugins may use but never see. A repo's config references it in a plugin's `with` as
/// `${secret:NAME}`, the plugin only ever sees a placeholder that the proxy swaps for the real value in the headers of
/// requests to `hosts`. The bot config gives the hosts, so anyone who can commit to a repo can't send it anywhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSecret {
  /// The secret itself, or how to mint it with OIDC.
  #[serde(flatten)]
  pub source: SecretSource,

  /// The only destinations the secret is ever sent to, see [`doup_proxy::rules`].
  pub hosts: Vec<String>,
}

/// Network access shared by every plugin of every repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotNetwork {
  /// The only destinations any plugin may reach, when not empty. On top of a plugin's own `allow`, which can't widen
  /// it: a destination must match both. Empty puts no limit on plugins beyond their own.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub allow: Vec<String>,

  /// Destinations no plugin may ever reach, added to the `deny` of every plugin.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub deny: Vec<String>,
}

/// The proxy every plugin reaches the network through.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
  /// Turns the proxy off completely: plugins get the real values of secrets & none of the network rules are enforced.
  #[serde(default, skip_serializing_if = "is_default", deserialize_with = "bool_like")]
  pub disabled: bool,

  /// The response cache shared by every plugin, on by default.
  #[serde(default, skip_serializing_if = "is_default")]
  pub cache: ProxyCache,

  /// The image of the proxy run beside the containers plugins run, defaults to the one matching this doup.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub image: Option<String>,
}

/// Whether the proxy keeps a response cache, & how big.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyCache {
  Off,
  On(CacheOptions),
}

impl Default for ProxyCache {
  fn default() -> Self {
    Self::On(CacheOptions::default())
  }
}

impl ProxyCache {
  /// The cache's limits, `None` when it's off.
  pub fn options(&self) -> Option<CacheOptions> {
    match self {
      Self::Off => None,
      Self::On(options) => Some(*options),
    }
  }
}

impl Serialize for ProxyCache {
  fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    match self {
      Self::Off => serializer.serialize_bool(false),
      Self::On(options) => options.serialize(serializer),
    }
  }
}

impl<'de> Deserialize<'de> for ProxyCache {
  fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
    #[derive(Deserialize)]
    struct Limits {
      #[serde(default, deserialize_with = "optional_positive_integer")]
      max_size: Option<u64>,
      #[serde(default, deserialize_with = "optional_positive_integer")]
      max_entry_size: Option<u64>,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum In {
      Flag(BoolLike),
      Limits(Limits),
    }

    let defaults = CacheOptions::default();
    Ok(match In::deserialize(deserializer)? {
      In::Flag(BoolLike(false)) => Self::Off,
      In::Flag(BoolLike(true)) => Self::On(defaults),
      In::Limits(limits) => Self::On(CacheOptions {
        max_size: limits.max_size.unwrap_or(defaults.max_size),
        max_entry_size: limits.max_entry_size.unwrap_or(defaults.max_entry_size),
      }),
    })
  }
}

/// A plugin's network access, as its `network` in the repo config.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PluginNetwork {
  /// `network: false`, no network at all.
  Off,
  /// `network: true` (the default) or `network: { ... }`.
  On(NetworkRules),
}

impl Default for PluginNetwork {
  fn default() -> Self {
    Self::On(NetworkRules::default())
  }
}

/// Where a plugin may go, see [`doup_proxy::rules`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NetworkRules {
  /// Empty allows every public destination, as far as the bot config's `network.allow` lets.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub allow: Vec<String>,

  /// Always wins over `allow`. The bot config's `network.deny` is always added to it.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub deny: Vec<String>,

  /// Whether the plugin's requests may use the response cache, defaults to true.
  #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "optional_bool")]
  pub cache: Option<bool>,
}

impl Serialize for PluginNetwork {
  fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    match self {
      Self::Off => serializer.serialize_bool(false),
      Self::On(rules) => rules.serialize(serializer),
    }
  }
}

impl<'de> Deserialize<'de> for PluginNetwork {
  fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum In {
      Flag(BoolLike),
      Rules(NetworkRules),
    }

    Ok(match In::deserialize(deserializer)? {
      In::Flag(BoolLike(false)) => Self::Off,
      In::Flag(BoolLike(true)) => Self::default(),
      In::Rules(rules) => Self::On(rules),
    })
  }
}

/// A bool or, as env vars are always strings, `"true"` or `"false"`.
struct BoolLike(bool);

impl<'de> Deserialize<'de> for BoolLike {
  fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum In {
      Bool(bool),
      Text(String),
    }

    match In::deserialize(deserializer)? {
      In::Bool(value) => Ok(Self(value)),
      In::Text(text) => match text.as_str() {
        "true" => Ok(Self(true)),
        "false" => Ok(Self(false)),
        _ => Err(D::Error::custom(format!("'{text}' is not true or false"))),
      },
    }
  }
}

fn bool_like<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
  Ok(BoolLike::deserialize(deserializer)?.0)
}

fn optional_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
  Ok(Some(BoolLike::deserialize(deserializer)?.0))
}

/// Accepts a number or, as env vars are always strings, a string of digits.
fn optional_positive_integer<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
  #[derive(Deserialize)]
  #[serde(untagged)]
  enum In {
    Number(u64),
    Text(String),
  }

  let value = match In::deserialize(deserializer)? {
    In::Number(value) => value,
    In::Text(text) => text.parse().map_err(|_| D::Error::custom(format!("'{text}' is not a positive integer")))?,
  };
  if value == 0 {
    return Err(D::Error::custom("must be 1 or more"));
  }
  Ok(Some(value))
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
  *value == T::default()
}

/// Checks every rule in `rules` is valid, `pointer` being their JSON pointer. In the literal view rules using
/// `${env:...}` are skipped, as they're only known once resolved.
pub(crate) fn check_rules(rules: &[String], pointer: &str, view: View) -> Result<(), ConfigError> {
  for (index, rule) in rules.iter().enumerate() {
    if view == View::Literal && interpolate::has_refs(rule) {
      continue;
    }
    Rule::parse(rule)
      .map_err(|source| ConfigError::InvalidNetworkRule { pointer: format!("{pointer}/{index}"), source })?;
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn plugin_networks_take_bools_strings_and_rules() {
    let parse = |value| serde_json::from_value::<PluginNetwork>(value).unwrap();
    assert_eq!(parse(json!(false)), PluginNetwork::Off);
    assert_eq!(parse(json!("false")), PluginNetwork::Off);
    assert_eq!(parse(json!(true)), PluginNetwork::default());
    let rules = parse(json!({ "allow": ["a.com"], "cache": "false" }));
    assert_eq!(
      rules,
      PluginNetwork::On(NetworkRules { allow: vec!["a.com".into()], deny: vec![], cache: Some(false) })
    );
    assert_eq!(serde_json::to_value(&rules).unwrap(), json!({ "allow": ["a.com"], "cache": false }));
    assert_eq!(serde_json::to_value(PluginNetwork::Off).unwrap(), json!(false));
  }

  #[test]
  fn proxy_caches_take_bools_and_limits() {
    let parse = |value| serde_json::from_value::<ProxyCache>(value).unwrap();
    assert_eq!(parse(json!(false)), ProxyCache::Off);
    assert_eq!(parse(json!(true)), ProxyCache::default());
    let limited = parse(json!({ "max_size": "2048" }));
    assert_eq!(limited.options().unwrap().max_size, 2048);
    assert_eq!(limited.options().unwrap().max_entry_size, CacheOptions::default().max_entry_size);
    assert!(serde_json::from_value::<ProxyCache>(json!({ "max_size": 0 })).is_err());
  }

  #[test]
  fn the_proxy_is_enabled_unless_disabled() {
    let parse = |value| serde_json::from_value::<ProxyConfig>(value).unwrap();
    assert!(!parse(json!({})).disabled);
    assert!(parse(json!({ "disabled": true })).disabled);
    assert!(parse(json!({ "disabled": "true" })).disabled);
    assert!(!parse(json!({ "disabled": "false" })).disabled);
    assert!(serde_json::from_value::<ProxyConfig>(json!({ "disabled": "yes" })).is_err());
    assert_eq!(serde_json::to_value(parse(json!({ "disabled": "true" }))).unwrap(), json!({ "disabled": true }));
    assert_eq!(serde_json::to_value(parse(json!({ "disabled": false }))).unwrap(), json!({}));
  }

  #[test]
  fn secrets_are_a_value_or_oidc_and_hosts() {
    let secret: BotSecret = serde_json::from_value(json!({ "value": "x", "hosts": ["a.com"] })).unwrap();
    assert_eq!(secret.source, SecretSource::Value("x".into()));
    assert!(!format!("{secret:?}").contains("\"x\""));
    let oidc: BotSecret = serde_json::from_value(json!({
      "oidc": { "provider": "azure", "tenant_id": "t", "client_id": "c" }, "hosts": ["dev.azure.com"],
    }))
    .unwrap();
    assert!(matches!(oidc.source, SecretSource::Oidc(OidcCredential::Azure { .. })));
  }

  #[test]
  fn rules_are_checked_unless_they_are_env_refs_in_the_literal_view() {
    let rules = vec!["ok.com".to_string(), "${env:HOST}".to_string()];
    check_rules(&rules, "/network/deny", View::Literal).unwrap();
    let err = check_rules(&rules, "/network/deny", View::Resolved).unwrap_err();
    assert!(
      matches!(err, ConfigError::InvalidNetworkRule { ref pointer, .. } if pointer == "/network/deny/1"),
      "{err}"
    );
  }
}

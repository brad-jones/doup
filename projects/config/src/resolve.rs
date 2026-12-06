//! Turns a plugin of a repo's config into what's needed to run it behind doup's proxy, see [`resolve_plugin`].

use crate::ConfigError;
use crate::bot::DoupBotConfigFile;
use crate::interpolate;
use crate::network::{BotSecret, PluginNetwork};
use crate::repo::DoupRepoPlugin;
use doup_proxy::PLACEHOLDER_PREFIX;
use doup_proxy::spec::SessionSecret;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// What [`resolve_plugin`] needs from the bot config: its `secrets` & `network`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolveContext {
  pub secrets: BTreeMap<String, BotSecret>,
  pub allow: Vec<String>,
  pub deny: Vec<String>,
}

impl ResolveContext {
  /// From the (resolved view of the) bot config.
  pub fn from_bot(bot: &DoupBotConfigFile) -> Self {
    Self { secrets: bot.secrets.clone(), allow: bot.network.allow.clone(), deny: bot.network.deny.clone() }
  }
}

/// A plugin's network access, as the proxy takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedNetwork {
  /// Empty allows every public destination.
  pub allow: Vec<String>,
  /// The bot config's `network.allow`, when not empty a destination must match it as well as `allow`.
  pub bot_allow: Vec<String>,
  /// Always wins over `allow`, includes the bot config's `network.deny`.
  pub deny: Vec<String>,
  /// Whether the plugin's requests may use the response cache.
  pub cache: bool,
}

/// Everything needed to run a plugin, see [`resolve_plugin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPlugin {
  /// The plugin, its `with` holding placeholders where it referenced secrets.
  pub plugin: DoupRepoPlugin,
  /// The secrets its `with` references, for the proxy to swap their placeholders for the real values.
  pub secrets: Vec<SessionSecret>,
  /// `None` when the plugin gets no network access at all.
  pub network: Option<ResolvedNetwork>,
}

/// What a plugin sees instead of a secret: `doup_` & 40 random hex chars.
pub fn new_placeholder() -> String {
  let mut bytes = [0u8; 20];
  // The OS's CSPRNG failing leaves nothing sensible to fall back to.
  getrandom::fill(&mut bytes).expect("the OS's random number generator failed");
  format!("{PLACEHOLDER_PREFIX}{}", hex::encode(bytes))
}

/// Resolves a plugin of the resolved view of a repo config:
///
/// - Each `${secret:NAME}` in its `with` is replaced by a placeholder, fresh for every call & shared by every reference
///   to the same secret. `$${secret:` gives a literal `${secret:`.
/// - Its network defaults to every public destination with the cache on. The bot config's `network.deny` is always
///   added to its `deny`, & its `network.allow` is kept apart as a ceiling the plugin's `allow` can't widen.
///
/// # Errors
///
/// [`ConfigError::UnknownSecret`] for a reference to a secret the bot config doesn't have,
/// [`ConfigError::SecretsNeedNetwork`] when a plugin with `network: false` references any, or
/// [`ConfigError::InvalidInterpolation`] for a malformed reference.
pub fn resolve_plugin(plugin: &DoupRepoPlugin, context: &ResolveContext) -> Result<ResolvedPlugin, ConfigError> {
  let mut placeholders: HashMap<String, String> = HashMap::new();
  let mut order = Vec::new();
  let mut with = Value::Object(plugin.with.clone().unwrap_or_default());
  interpolate::replace_secret_refs(&mut with, "/with", &mut |name, pointer| {
    if !context.secrets.contains_key(name) {
      return Err(ConfigError::UnknownSecret {
        name: name.to_string(),
        plugin: plugin.plugin.clone(),
        pointer: pointer.to_string(),
      });
    }
    let placeholder = placeholders.entry(name.to_string()).or_insert_with(|| {
      order.push(name.to_string());
      new_placeholder()
    });
    Ok(placeholder.clone())
  })?;

  let network = match plugin.network.clone().unwrap_or_default() {
    PluginNetwork::Off if !order.is_empty() => {
      return Err(ConfigError::SecretsNeedNetwork { plugin: plugin.plugin.clone() });
    }
    PluginNetwork::Off => None,
    PluginNetwork::On(rules) => {
      let mut deny = rules.deny;
      deny.extend(context.deny.iter().filter(|rule| !deny.contains(rule)).cloned().collect::<Vec<_>>());
      Some(ResolvedNetwork {
        allow: rules.allow,
        bot_allow: context.allow.clone(),
        deny,
        cache: rules.cache.unwrap_or(true),
      })
    }
  };

  let secrets = order
    .into_iter()
    .map(|name| {
      let secret = &context.secrets[&name];
      SessionSecret {
        placeholder: placeholders[&name].clone(),
        hosts: secret.hosts.clone(),
        source: secret.source.clone(),
        name,
      }
    })
    .collect();

  let mut resolved = plugin.clone();
  resolved.with = match with {
    Value::Object(with) if plugin.with.is_some() => Some(with),
    _ => None,
  };
  Ok(ResolvedPlugin { plugin: resolved, secrets, network })
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::network::{NetworkRules, SecretSource};
  use serde_json::json;

  fn plugin(with: Value, network: Option<PluginNetwork>) -> DoupRepoPlugin {
    DoupRepoPlugin { plugin: "./p.wasm".into(), registry: None, with: with.as_object().cloned(), network }
  }

  fn context() -> ResolveContext {
    let secret = BotSecret { source: SecretSource::Value("ghp_real".into()), hosts: vec!["api.github.com".into()] };
    ResolveContext {
      secrets: BTreeMap::from([("github_token".into(), secret)]),
      allow: vec!["*.example.com".into()],
      deny: vec!["169.254.169.254".into()],
    }
  }

  #[test]
  fn secret_refs_become_placeholders() {
    let with = json!({ "a": "${secret:github_token}", "b": ["Bearer ${secret:github_token}"], "c": "$${secret:x}" });
    let resolved = resolve_plugin(&plugin(with, None), &context()).unwrap();
    let with = resolved.plugin.with.unwrap();
    let placeholder = with["a"].as_str().unwrap();
    assert!(placeholder.starts_with("doup_") && placeholder.len() == 45, "{placeholder}");
    assert_eq!(with["b"][0], format!("Bearer {placeholder}"));
    assert_eq!(with["c"], "${secret:x}");
    assert_eq!(resolved.secrets.len(), 1);
    assert_eq!(resolved.secrets[0].name, "github_token");
    assert_eq!(resolved.secrets[0].placeholder, placeholder);
    assert_eq!(resolved.secrets[0].source, SecretSource::Value("ghp_real".into()));

    let again = resolve_plugin(&plugin(json!({ "a": "${secret:github_token}" }), None), &context()).unwrap();
    assert_ne!(again.secrets[0].placeholder, placeholder, "placeholders are fresh every time");
  }

  #[test]
  fn networks_default_to_open_and_always_get_the_bots_rules() {
    let resolved = resolve_plugin(&plugin(json!({}), None), &context()).unwrap();
    let network = resolved.network.unwrap();
    assert_eq!(
      (network.allow.len(), network.bot_allow.as_slice(), network.deny.as_slice(), network.cache),
      (0, ["*.example.com".to_string()].as_slice(), ["169.254.169.254".to_string()].as_slice(), true)
    );
    assert!(resolved.secrets.is_empty());

    let rules = NetworkRules { allow: vec!["a.com".into()], deny: vec!["b.com".into()], cache: Some(false) };
    let network =
      resolve_plugin(&plugin(json!({}), Some(PluginNetwork::On(rules))), &context()).unwrap().network.unwrap();
    // The bot's allow is a ceiling of its own, never merged into the plugin's.
    assert_eq!(network.allow, ["a.com"]);
    assert_eq!(network.bot_allow, ["*.example.com"]);
    assert_eq!(network.deny, ["b.com", "169.254.169.254"]);
    assert!(!network.cache);

    assert_eq!(resolve_plugin(&plugin(json!({}), Some(PluginNetwork::Off)), &context()).unwrap().network, None);
  }

  #[test]
  fn unknown_secrets_and_secrets_without_network_are_errors() {
    let err = resolve_plugin(&plugin(json!({ "x": { "y": "${secret:nope}" } }), None), &context()).unwrap_err();
    assert!(
      matches!(err, ConfigError::UnknownSecret { ref name, ref pointer, .. } if name == "nope" && pointer == "/with/x/y")
    );

    let err = resolve_plugin(&plugin(json!({ "a": "${secret:github_token}" }), Some(PluginNetwork::Off)), &context())
      .unwrap_err();
    assert!(matches!(err, ConfigError::SecretsNeedNetwork { .. }), "{err}");
  }

  #[test]
  fn a_plugin_without_with_keeps_none() {
    let resolved = resolve_plugin(&DoupRepoPlugin { with: None, ..plugin(json!({}), None) }, &context()).unwrap();
    assert_eq!(resolved.plugin.with, None);
  }
}

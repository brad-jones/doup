//! Records what built a pull request, so doup can rebuild it when that changes.
//!
//! A pull request is built by the host, the platform plugin & the ecosystem plugin that applies the update, each
//! plugin with its own `with` config. Any of those may change how the pull request turns out (eg: a fix to how an
//! update is applied, or a new body template), even when the version it proposes hasn't. So every pull request
//! records a [`Fingerprint`] of them (see `pull-request.fingerprint` in the WIT) & is rebuilt when it no longer
//! matches, see [`UpdateReason::DoupChanged`](crate::reconcile::UpdateReason::DoupChanged).
//!
//! It is rendered as `host=<rev>,platform=<hash>,platform-with=<hash>,ecosystem=<hash>,ecosystem-with=<hash>`, where:
//!
//! - `host` is [`HOST_REVISION`]. The host is built from many crates, so rather than guess which of their changes
//!   matter it's bumped by hand.
//! - `platform` & `ecosystem` are the start of the plugin's wasm digest (see
//!   [`ResolvedModule::digest`](doup_plugin_host::ResolvedModule::digest)), so they change with the module itself
//!   rather than its version number, whether it's a package or a path.
//! - `platform-with` & `ecosystem-with` are a short hash of the plugin's `with` config, as written in the config file
//!   (the top-level `with` merged in, `${env:...}` references left unresolved & env overrides ignored). That way a
//!   secret being rotated never rebuilds every pull request.

use crate::reconcile::DoupChange;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fmt;

/// The revision of the host. **Bump it whenever a change to the host should rebuild every open pull request**,
/// eg: a change to the pull request body or commit message, or a fix to how updates are applied.
pub const HOST_REVISION: u32 = 1;

/// Number of hex chars each hash is cut down to. Plenty to tell one build from the next, while keeping the
/// fingerprint short.
const HASH_LEN: usize = 8;

const HOST: &str = "host";
const PLATFORM: &str = "platform";
const PLATFORM_WITH: &str = "platform-with";
const ECOSYSTEM: &str = "ecosystem";
const ECOSYSTEM_WITH: &str = "ecosystem-with";

/// What identifies one plugin in a [`Fingerprint`]: its wasm module & its config.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PluginFingerprint {
  module: String,
  config: String,
}

impl PluginFingerprint {
  /// The fingerprint of a plugin whose wasm module has `digest` (eg: `sha256:<hex>`) & whose literal `with` config
  /// is `with`. No `with` is the same as an empty one.
  pub fn new(digest: &str, with: Option<&Map<String, Value>>) -> Self {
    Self { module: short_digest(digest), config: config_hash(with) }
  }
}

/// What built a pull request, see the [module docs](self).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint {
  host: u32,
  platform: PluginFingerprint,
  ecosystem: PluginFingerprint,
}

impl Fingerprint {
  /// The fingerprint of this host, at [`HOST_REVISION`], with `platform` & `ecosystem`.
  pub fn new(platform: PluginFingerprint, ecosystem: PluginFingerprint) -> Self {
    Self::with_host_revision(HOST_REVISION, platform, ecosystem)
  }

  /// Like [`Self::new`] but for host revision `host`, eg: to test against another revision.
  pub fn with_host_revision(host: u32, platform: PluginFingerprint, ecosystem: PluginFingerprint) -> Self {
    Self { host, platform, ecosystem }
  }

  /// What changed since a pull request recorded `recorded` (a rendered fingerprint), empty when nothing did.
  ///
  /// It's lenient, so that a fingerprint from another doup can still be compared: unknown parts are ignored &
  /// a missing part counts as changed. A fingerprint with none of the known parts (eg: an empty one) is
  /// [`DoupChange::Unrecorded`].
  pub fn changes_since(&self, recorded: &str) -> Vec<DoupChange> {
    let recorded: Vec<(&str, &str)> = recorded.split(',').filter_map(|part| part.split_once('=')).collect();
    let get = |key: &str| recorded.iter().find(|(k, _)| *k == key).map(|(_, value)| *value);

    let host = self.host.to_string();
    let parts = [
      (HOST, host.as_str(), DoupChange::Host),
      (PLATFORM, &self.platform.module, DoupChange::PlatformPlugin),
      (PLATFORM_WITH, &self.platform.config, DoupChange::PlatformConfig),
      (ECOSYSTEM, &self.ecosystem.module, DoupChange::EcosystemPlugin),
      (ECOSYSTEM_WITH, &self.ecosystem.config, DoupChange::EcosystemConfig),
    ];
    if parts.iter().all(|(key, ..)| get(key).is_none()) {
      return vec![DoupChange::Unrecorded];
    }
    parts.into_iter().filter(|(key, current, _)| get(key) != Some(current)).map(|(.., change)| change).collect()
  }
}

impl fmt::Display for Fingerprint {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let Self { host, platform, ecosystem } = self;
    write!(
      f,
      "{HOST}={host},{PLATFORM}={},{PLATFORM_WITH}={},{ECOSYSTEM}={},{ECOSYSTEM_WITH}={}",
      platform.module, platform.config, ecosystem.module, ecosystem.config
    )
  }
}

/// The start of the hex of a `<algorithm>:<hex>` digest, or a hash of `digest` should it be anything else.
fn short_digest(digest: &str) -> String {
  match digest.split_once(':') {
    Some((_, hex)) if hex.len() >= HASH_LEN && hex.chars().all(|c| c.is_ascii_hexdigit()) => {
      hex[..HASH_LEN].to_ascii_lowercase()
    }
    _ => short_hash(digest.as_bytes()),
  }
}

/// A short hash of `with`, rendered as canonical JSON (object keys sorted) so that only a change to its values or
/// keys changes the hash, never the order they were written in.
fn config_hash(with: Option<&Map<String, Value>>) -> String {
  let canonical = with.map(|with| canonical(&Value::Object(with.clone()))).unwrap_or_else(|| Value::Object(Map::new()));
  short_hash(canonical.to_string().as_bytes())
}

/// `value` with the keys of every object in it sorted.
fn canonical(value: &Value) -> Value {
  match value {
    Value::Object(map) => {
      let mut entries: Vec<_> = map.iter().collect();
      entries.sort_by_key(|(key, _)| *key);
      Value::Object(entries.into_iter().map(|(key, value)| (key.clone(), canonical(value))).collect())
    }
    Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
    value => value.clone(),
  }
}

fn short_hash(content: &[u8]) -> String {
  let digest = format!("{:x}", Sha256::digest(content));
  digest[..HASH_LEN].to_string()
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  const DIGEST: &str = "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

  fn with(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
  }

  fn plugin(digest: &str, config: Value) -> PluginFingerprint {
    PluginFingerprint::new(digest, Some(&with(config)))
  }

  fn fingerprint() -> Fingerprint {
    Fingerprint::new(plugin(DIGEST, json!({ "a": 1 })), plugin("sha256:abcdef0123456789", json!({})))
  }

  #[test]
  fn renders_every_part_without_whitespace() {
    let rendered = fingerprint().to_string();
    let config = config_hash(Some(&with(json!({ "a": 1 }))));
    let empty = config_hash(None);
    assert_eq!(
      rendered,
      format!(
        "host={HOST_REVISION},platform=2cf24dba,platform-with={config},ecosystem=abcdef01,ecosystem-with={empty}"
      )
    );
    assert!(!rendered.chars().any(char::is_whitespace));
  }

  #[test]
  fn nothing_changed_since_itself() {
    assert_eq!(fingerprint().changes_since(&fingerprint().to_string()), []);
  }

  #[test]
  fn every_part_is_compared() {
    let recorded = fingerprint().to_string();
    let changed = |fingerprint: Fingerprint| fingerprint.changes_since(&recorded);
    let (platform, ecosystem) = (fingerprint().platform, fingerprint().ecosystem);

    assert_eq!(
      changed(Fingerprint::with_host_revision(HOST_REVISION + 1, platform.clone(), ecosystem.clone())),
      [DoupChange::Host]
    );
    assert_eq!(
      changed(Fingerprint::new(plugin("sha256:ffffffff", json!({ "a": 1 })), ecosystem.clone())),
      [DoupChange::PlatformPlugin]
    );
    assert_eq!(
      changed(Fingerprint::new(plugin(DIGEST, json!({ "a": 2 })), ecosystem.clone())),
      [DoupChange::PlatformConfig]
    );
    assert_eq!(
      changed(Fingerprint::new(platform.clone(), plugin("sha256:ffffffff", json!({})))),
      [DoupChange::EcosystemPlugin]
    );
    assert_eq!(
      changed(Fingerprint::new(platform, plugin("sha256:abcdef0123456789", json!({ "b": 1 })))),
      [DoupChange::EcosystemConfig]
    );
    assert_eq!(
      changed(Fingerprint::new(plugin("sha256:ffffffff", json!({})), plugin("sha256:ffffffff", json!({})))),
      [DoupChange::PlatformPlugin, DoupChange::PlatformConfig, DoupChange::EcosystemPlugin]
    );
  }

  #[test]
  fn an_unknown_fingerprint_is_unrecorded() {
    for recorded in ["", "garbage", "foo=bar,baz"] {
      assert_eq!(fingerprint().changes_since(recorded), [DoupChange::Unrecorded], "{recorded:?}");
    }
  }

  #[test]
  fn unknown_parts_are_ignored_and_missing_ones_changed() {
    let recorded = format!("{},future=1", fingerprint());
    assert_eq!(fingerprint().changes_since(&recorded), []);
    assert_eq!(fingerprint().changes_since(&format!("host={HOST_REVISION}")).len(), 4);
  }

  #[test]
  fn config_key_order_does_not_matter() {
    let a = with(json!({ "a": 1, "b": { "x": [1, { "p": 1, "q": 2 }], "y": null } }));
    let mut b = Map::new();
    b.insert("b".to_string(), json!({ "y": null, "x": [1, { "q": 2, "p": 1 }] }));
    b.insert("a".to_string(), json!(1));
    assert_eq!(config_hash(Some(&a)), config_hash(Some(&b)));
    assert_ne!(config_hash(Some(&a)), config_hash(None));
    assert_eq!(config_hash(Some(&Map::new())), config_hash(None));
  }

  #[test]
  fn odd_digests_are_hashed() {
    for digest in ["", "sha256:abc", "sha256:not-hex-at-all", "whatever"] {
      let short = short_digest(digest);
      assert_eq!(short.len(), HASH_LEN, "{digest:?}");
      assert!(short.chars().all(|c| c.is_ascii_hexdigit()), "{digest:?}");
    }
  }
}

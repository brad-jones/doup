//! Saves a config back to the YAML it was loaded from without losing the file's comments & formatting, see [`patch`].

use serde_json::{Map, Value};
use std::str::FromStr;
use yaml_edit::{Document, Mapping, Sequence, YamlNode};

/// `original` YAML edited so it reads the same as `new` (YAML too), touching only the values that differ, so
/// everything else (comments, blank lines, quoting, key order, ...) is kept as written. Values that are new or
/// replaced are copied from `new`, so they're formatted (& their keys ordered) the way `new` has them.
///
/// `None` when that isn't possible, eg: either doesn't parse or isn't a mapping, or the edited YAML doesn't read back
/// the same as `new`. The caller should then use `new` as is.
pub(crate) fn patch(original: &str, new: &str) -> Option<String> {
  let (Value::Object(old_value), Value::Object(new_value)) = (parse(original)?, parse(new)?) else {
    return None;
  };
  let doc = Document::from_str(original).ok()?;
  let new_doc = Document::from_str(new).ok()?;
  patch_mapping(&doc.as_mapping()?, &new_doc.as_mapping()?, &old_value, &new_value)?;

  // yaml-edit is a young crate, so only trust its edits when they read back as intended.
  let patched = doc.to_string();
  (parse(&patched)? == Value::Object(new_value)).then_some(patched)
}

fn parse(yaml: &str) -> Option<Value> {
  serde_saphyr::from_str(yaml).ok()
}

/// Edits `mapping` from `old` into `new`, the values of `new_mapping`.
fn patch_mapping(
  mapping: &Mapping,
  new_mapping: &Mapping,
  old: &Map<String, Value>,
  new: &Map<String, Value>,
) -> Option<()> {
  for key in old.keys().filter(|key| !new.contains_key(*key)) {
    mapping.remove(key.as_str());
  }
  // Walks `new_mapping` rather than `new` for its key order.
  for (key, new_node) in new_mapping.iter() {
    let key = key.as_scalar()?.as_string();
    let new = new.get(&key)?;
    match old.get(&key) {
      Some(old) if old == new => {}
      Some(old) if patch_in_place(&mapping.get(key.as_str())?, &new_node, old, new).is_some() => {}
      _ => mapping.set(key.as_str(), new_node),
    }
  }
  Some(())
}

/// Edits `sequence` from `old` into `new`, the values of `new_sequence`.
fn patch_sequence(sequence: &Sequence, new_sequence: &Sequence, old: &[Value], new: &[Value]) -> Option<()> {
  for (index, (old, new)) in old.iter().zip(new).enumerate() {
    if old == new {
      continue;
    }
    let new_node = new_sequence.get(index)?;
    if patch_in_place(&sequence.get(index)?, &new_node, old, new).is_none() {
      sequence.set(index, new_node);
    }
  }
  for index in old.len()..new.len() {
    sequence.push(new_sequence.get(index)?);
  }
  for index in (new.len()..old.len()).rev() {
    sequence.remove(index)?;
  }
  Some(())
}

/// Edits the collection `node` holds from `old` into `new`, the value of `new_node`.
/// `None` if they aren't all the same kind of collection.
fn patch_in_place(node: &YamlNode, new_node: &YamlNode, old: &Value, new: &Value) -> Option<()> {
  match (node, new_node, old, new) {
    (YamlNode::Mapping(mapping), YamlNode::Mapping(new_mapping), Value::Object(old), Value::Object(new)) => {
      patch_mapping(mapping, new_mapping, old, new)
    }
    (YamlNode::Sequence(sequence), YamlNode::Sequence(new_sequence), Value::Array(old), Value::Array(new)) => {
      patch_sequence(sequence, new_sequence, old, new)
    }
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn patched(original: &str, new: &str) -> String {
    let out = patch(original, new).expect("patch failed");
    assert_eq!(parse(&out), parse(new), "{out}");
    out
  }

  #[test]
  fn appends_to_a_sequence_keeping_comments_and_the_new_key_order() {
    let original = "# The repo's config.\n$schema: ./schema.json\n\nplatform:\n  use: doup:github # the platform\n\necosystems:\n  # Rust\n  - use: doup:cargo@1\n";
    let new = "$schema: ./schema.json\nplatform:\n  use: doup:github\necosystems:\n- use: doup:cargo@1\n- use: doup:npm@2\n  registry: ghcr.io/acme\n  with:\n    a: ${secret:b}\n";
    assert_eq!(
      patched(original, new),
      "# The repo's config.\n$schema: ./schema.json\n\nplatform:\n  use: doup:github # the platform\n\necosystems:\n  # Rust\n  - use: doup:cargo@1\n  - use: doup:npm@2\n    registry: ghcr.io/acme\n    with:\n      a: ${secret:b}\n"
    );
  }

  #[test]
  fn appends_to_a_flow_sequence() {
    let original = "platform: { use: doup:github }\necosystems: [{ use: doup:cargo }]\n";
    let new = "platform:\n  use: doup:github\necosystems:\n- use: doup:cargo\n- use: doup:npm\n";
    assert_eq!(
      patched(original, new),
      "platform: { use: doup:github }\necosystems: [{ use: doup:cargo }, {use: doup:npm}]\n"
    );
  }

  #[test]
  fn edits_removes_and_adds_values() {
    let original = "a: 1 # one\nb:\n  c: x # see\n  d: [1, 2]\ne: gone\nl:\n  - 1\n  - 2\n";
    let new = "a: 2\nb:\n  c: y\n  d: [1]\nf: true\nl: [1]\n";
    let out = patched(original, new);
    assert!(out.contains("# one") && out.contains("# see"), "{out}");
  }

  #[test]
  fn gives_up_without_a_mapping_on_both_sides() {
    assert_eq!(patch("- a\n", "a: 1\n"), None);
    assert_eq!(patch("a: 1\n", "- a\n"), None);
    assert_eq!(patch("a: [\n", "a: 1\n"), None);
  }
}

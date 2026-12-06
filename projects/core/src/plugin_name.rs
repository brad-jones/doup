//! How `doup add`, `doup remove` & `doup init` name plugins, so every command interprets names identically.

/// The namespace of the official doup plugins.
const OFFICIAL_NAMESPACE: &str = "doup";

/// What the package names of the official ecosystem & platform plugins start with.
const ECOSYSTEM_PREFIX: &str = "ecosystem-plugin-";
const PLATFORM_PREFIX: &str = "platform-plugin-";

/// Why a requested plugin isn't an ecosystem package reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rejected {
  /// It's a path to a wasm module.
  ModulePath,

  /// It's an official platform plugin.
  PlatformPlugin,
}

/// The package of the official ecosystem plugin for `ecosystem`, eg: `cargo` → `doup:ecosystem-plugin-cargo`.
pub(crate) fn official_ecosystem(ecosystem: &str) -> String {
  format!("{OFFICIAL_NAMESPACE}:{ECOSYSTEM_PREFIX}{ecosystem}")
}

/// The package of the official platform plugin for `platform`, eg: `github` → `doup:platform-plugin-github`.
pub(crate) fn official_platform(platform: &str) -> String {
  format!("{OFFICIAL_NAMESPACE}:{PLATFORM_PREFIX}{platform}")
}

/// `requested` as a package reference (`namespace:package[@requirement]`), expanding the short name of an official
/// ecosystem plugin, eg: `cargo@0.1` → `doup:ecosystem-plugin-cargo@0.1`.
pub(crate) fn expand(requested: &str) -> Result<String, Rejected> {
  if requested.ends_with(".wasm") {
    return Err(Rejected::ModulePath);
  }
  let expanded = match requested.contains(':') {
    true => requested.to_string(),
    false => official_ecosystem(requested),
  };
  let package = expanded.split_once('@').map_or(expanded.as_str(), |(package, _)| package);
  if package.strip_prefix(&format!("{OFFICIAL_NAMESPACE}:")).is_some_and(|name| name.starts_with(PLATFORM_PREFIX)) {
    return Err(Rejected::PlatformPlugin);
  }
  Ok(expanded)
}

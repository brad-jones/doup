//! How `doup add` & `doup remove` read the plugins they're given, so both commands interpret names identically.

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

/// `requested` as a package reference (`namespace:package[@requirement]`), expanding the short name of an official
/// ecosystem plugin, eg: `cargo@0.1` → `doup:ecosystem-plugin-cargo@0.1`.
pub(crate) fn expand(requested: &str) -> Result<String, Rejected> {
  if requested.ends_with(".wasm") {
    return Err(Rejected::ModulePath);
  }
  let expanded = match requested.contains(':') {
    true => requested.to_string(),
    false => format!("{OFFICIAL_NAMESPACE}:{ECOSYSTEM_PREFIX}{requested}"),
  };
  let package = expanded.split_once('@').map_or(expanded.as_str(), |(package, _)| package);
  if package.strip_prefix(&format!("{OFFICIAL_NAMESPACE}:")).is_some_and(|name| name.starts_with(PLATFORM_PREFIX)) {
    return Err(Rejected::PlatformPlugin);
  }
  Ok(expanded)
}

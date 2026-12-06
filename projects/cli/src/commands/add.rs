use anyhow::Result;
use clap::Args;
use doup_core::add::{AddRequest, AddStatus};
use doup_core::lock::PackageClient;
use std::path::PathBuf;

/// Adds ecosystem plugins to the repo's doup config & locks them into doup.lock
///
/// Each plugin is a wkg package reference (`namespace:package[@requirement]`) or, for an official doup plugin, just its
/// name, eg: `cargo` for `doup:ecosystem-plugin-cargo`. A plugin given without a requirement is pinned to its latest
/// published version. Plugins already in the config are left alone. Wasm module paths must be added by hand.
#[derive(Args)]
pub struct AddArgs {
  /// The plugins to add, eg: cargo, cargo@0.1 or acme:ecosystem-plugin-foo@1.
  #[arg(required = true, value_name = "PLUGIN")]
  plugins: Vec<String>,

  /// Downloads the plugins from this registry, rather than the one their namespace maps to.
  ///
  /// Either `host/prefix` (an OCI registry, eg: ghcr.io/acme) or a bare `host` (a wasm-pkg registry).
  #[arg(long)]
  registry: Option<String>,

  /// Look for the doup config in this dir (& its parents) instead of the current dir.
  #[arg(long, value_name = "DIR")]
  dir: Option<PathBuf>,

  /// Resolves the plugins & reports what would be added, without changing any file.
  #[arg(long)]
  dry_run: bool,
}

pub async fn add(args: AddArgs) -> Result<()> {
  let request = AddRequest::new(args.plugins).registry(args.registry).dry_run(args.dry_run);
  let report = doup_core::add::add(args.dir.as_deref(), &request, &PackageClient::new()).await?;
  for plugin in report.plugins() {
    let status = match (plugin.status(), args.dry_run) {
      (AddStatus::Added, true) => "would add",
      (AddStatus::Added, false) => "added",
      _ => "present",
    };
    println!("{status:<9} {} = {}", plugin.name(), plugin.plugin());
  }
  if report.written() {
    println!("wrote {}", report.config_file().display());
  }
  if let Some(lock) = report.lock().filter(|lock| lock.written()) {
    println!("wrote {}", lock.lock_file().display());
  }
  Ok(())
}

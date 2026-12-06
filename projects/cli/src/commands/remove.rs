use anyhow::Result;
use clap::Args;
use doup_core::lock::PackageClient;
use doup_core::remove::{RemoveRequest, RemoveStatus};
use std::path::PathBuf;

/// Removes ecosystem plugins from the repo's doup config & drops them from doup.lock
///
/// Each plugin is a wkg package name (`namespace:package`) or, for an official doup plugin, just its name, eg: `cargo`
/// for `doup:ecosystem-plugin-cargo`. A plugin is removed whatever its version, so none may be given. Plugins not in
/// the config are reported & skipped. Wasm module paths must be removed by hand, & the last ecosystem plugin can't be.
#[derive(Args)]
pub struct RemoveArgs {
  /// The plugins to remove, eg: cargo or acme:ecosystem-plugin-foo.
  #[arg(required = true, value_name = "PLUGIN")]
  plugins: Vec<String>,

  /// Look for the doup config in this dir (& its parents) instead of the current dir.
  #[arg(long, value_name = "DIR")]
  dir: Option<PathBuf>,

  /// Reports what would be removed, without changing any file.
  #[arg(long)]
  dry_run: bool,
}

pub async fn remove(args: RemoveArgs) -> Result<()> {
  let request = RemoveRequest::new(args.plugins).dry_run(args.dry_run);
  let report = doup_core::remove::remove(args.dir.as_deref(), &request, &PackageClient::new()).await?;
  for plugin in report.plugins() {
    match (plugin.status(), args.dry_run) {
      (RemoveStatus::NotPresent, _) => println!("{:<12} {}", "not present", plugin.name()),
      (_, dry_run) => {
        let status = if dry_run { "would remove" } else { "removed" };
        for removed in plugin.plugins() {
          println!("{status:<12} {} = {removed}", plugin.name());
        }
      }
    }
  }
  if report.written() {
    println!("wrote {}", report.config_file().display());
  }
  if let Some(lock) = report.lock().filter(|lock| lock.written()) {
    println!("wrote {}", lock.lock_file().display());
  }
  Ok(())
}

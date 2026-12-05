use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use doup_core::cache::Cache;

/// Shows or empties doup's caches: the plugins it downloaded & the responses its proxy cached
///
/// Both live in `$DOUP_CACHE_DIR`, by default the OS's cache dir, eg: `~/.cache/doup`, & are kept between runs.
#[derive(Args)]
pub struct CacheArgs {
  #[command(subcommand)]
  command: CacheCommand,
}

#[derive(Subcommand)]
enum CacheCommand {
  /// Shows where each cache is & how much it holds
  Info,

  /// Empties the caches, both unless one is chosen
  Clear {
    /// Only the responses the proxy cached for plugins.
    #[arg(long)]
    proxy: bool,

    /// Only the plugins downloaded from their registries.
    #[arg(long)]
    plugins: bool,
  },
}

pub async fn cache(args: CacheArgs) -> Result<()> {
  match args.command {
    CacheCommand::Info => {
      for cache in Cache::ALL {
        let stats = cache.stats().with_context(|| format!("failed to read the {cache} cache"))?;
        let dir =
          cache.dir().map_or_else(|| "(no cache dir, set DOUP_CACHE_DIR)".to_string(), |d| d.display().to_string());
        println!("{cache:<8} {:>6} entries {:>10}  {dir}", stats.entries, human_size(stats.size));
      }
    }
    CacheCommand::Clear { proxy, plugins } => {
      let all = !proxy && !plugins;
      for cache in Cache::ALL.into_iter().filter(|cache| all || (*cache == Cache::Proxy) == proxy) {
        cache.clear().with_context(|| format!("failed to clear the {cache} cache"))?;
        println!("cleared the {cache} cache");
      }
    }
  }
  Ok(())
}

fn human_size(bytes: u64) -> String {
  const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
  let mut size = bytes as f64;
  let mut unit = 0;
  while size >= 1024.0 && unit < UNITS.len() - 1 {
    size /= 1024.0;
    unit += 1;
  }
  if unit == 0 { format!("{bytes} B") } else { format!("{size:.1} {}", UNITS[unit]) }
}

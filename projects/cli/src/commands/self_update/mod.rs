use super::is_cancelled;
use anyhow::{Context, Result, bail};
use clap::Args;
use cliclack as ui;
use doup_core::lock::PackageClient;
use doup_core::upgrade::{self, UpgradeError, UpgradePlan, UpgradeRequest, UpgradeStatus, UpgradedPlugin};
use release::Github;
use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

mod release;

/// Updates doup to its latest release & upgrades the plugins of the repo you're in
///
/// First doup updates itself from its GitHub releases. Then, if a doup config is found in the current dir (or its
/// parents), the new doup upgrades every plugin the config uses & re-locks them into doup.lock. Plugins are upgraded
/// within their version requirements, raising a requirement like `@0.1.7` to the version used (as `cargo upgrade`
/// does), unless --latest is given. doup asks before changing anything, unless --yes is given.
#[derive(Args)]
pub struct SelfUpdateArgs {
  /// Upgrade every plugin to its latest stable version, even past the version requirements in the doup config.
  #[arg(long)]
  latest: bool,

  /// Don't ask before changing anything, eg: to run without a terminal.
  #[arg(short, long)]
  yes: bool,

  /// Look for the doup config in this dir (& its parents) instead of the current dir.
  #[arg(long, value_name = "DIR")]
  dir: Option<PathBuf>,

  /// Only upgrades the plugins. An old doup runs the new doup it installed with this, so the new doup upgrades the
  /// plugins, so every future release must keep accepting it.
  #[arg(long = "continue", hide = true)]
  continued: bool,
}

pub async fn self_update(args: SelfUpdateArgs) -> Result<()> {
  if !args.yes && (!io::stdin().is_terminal() || !io::stderr().is_terminal()) {
    bail!("doup self-update asks before changing anything, so needs a terminal, --yes skips asking");
  }
  match run(&args).await {
    Err(err) if is_cancelled(&err) => {
      ui::outro_cancel("Cancelled")?;
      Ok(())
    }
    result => result,
  }
}

async fn run(args: &SelfUpdateArgs) -> Result<()> {
  if !args.continued {
    ui::intro(" doup self-update ")?;
    if let Some(exe) = update_doup(args).await? {
      return hand_over(&exe);
    }
  }
  upgrade_plugins(args).await?;
  ui::outro("All done!")?;
  Ok(())
}

/// A cliclack spinner or progress bar. cliclack only draws them on a terminal, so elsewhere (eg: with --yes in CI)
/// how they ended is logged instead.
struct Activity(ui::ProgressBar);

impl Activity {
  fn spinner(message: impl Display) -> Self {
    let bar = ui::spinner();
    bar.start(message);
    Self(bar)
  }

  /// A progress bar for downloading `len` bytes.
  fn download(len: u64, message: impl Display) -> Self {
    let bar = ui::progress_bar(len).with_download_template();
    bar.start(message);
    Self(bar)
  }

  fn inc(&self, delta: u64) {
    self.0.inc(delta);
  }

  fn stop(&self, message: impl Display) -> Result<()> {
    self.0.stop(&message);
    if !io::stderr().is_terminal() {
      ui::log::step(message)?;
    }
    Ok(())
  }

  fn error(&self, message: impl Display) -> Result<()> {
    self.0.error(&message);
    if !io::stderr().is_terminal() {
      ui::log::error(message)?;
    }
    Ok(())
  }
}

/// Asks `prompt`, unless --yes was given.
fn confirm(args: &SelfUpdateArgs, prompt: impl Display, initial: bool) -> Result<bool> {
  Ok(args.yes || ui::confirm(prompt).initial_value(initial).interact()?)
}

/// Installs doup's latest release over the running doup, returning where it is when it did.
async fn update_doup(args: &SelfUpdateArgs) -> Result<Option<PathBuf>> {
  let current = release::current_version();
  let github = Github::new()?;
  let spinner = Activity::spinner("Checking for a newer doup");
  let latest = match github.latest_release().await {
    Ok(latest) if latest.version > current => latest,
    Ok(_) => {
      spinner.stop(format!("doup {current} is the latest version"))?;
      return Ok(None);
    }
    Err(err) => {
      spinner.error("Failed to check for a newer doup")?;
      return Err(err);
    }
  };
  spinner.stop(format!("doup {} is out, you have {current}, see {}", latest.version, latest.url))?;

  let Some(asset) = &latest.asset else {
    ui::log::warning(format!(
      "doup {} has no {} for your platform, download a build that suits it from {}",
      latest.version,
      release::asset_name(),
      latest.url
    ))?;
    return Ok(None);
  };
  // Found before replacing the executable, as once replaced Linux says it's `<path> (deleted)`.
  let exe = std::env::current_exe().context("failed to find the running doup")?;
  if !release::can_replace(&exe) {
    bail!(
      "doup can't replace {}, as you can't write to its dir, run doup as a user who can (eg: with sudo), or download \
       doup {} from {}",
      exe.display(),
      latest.version,
      latest.url
    );
  }
  let managed = release::managed_by(&exe);
  if let Some(manager) = managed {
    ui::log::warning(format!(
      "{} looks to be installed by {manager}, which won't know doup was updated, updating doup with {manager} may be \
       better",
      exe.display()
    ))?;
  }
  if !confirm(args, format!("Update doup {current} to {}?", latest.version), managed.is_none())? {
    ui::log::info(format!("Kept doup {current}"))?;
    return Ok(None);
  }

  let progress = Activity::download(asset.size, format!("Downloading {}", asset.name));
  let gzipped = match github.download(asset, |chunk| progress.inc(chunk)).await {
    Ok(gzipped) => gzipped,
    Err(err) => {
      progress.error(format!("Failed to download {}", asset.name))?;
      return Err(err);
    }
  };
  progress.stop(format!("Downloaded {}", asset.name))?;
  if asset.digest.is_none() {
    ui::log::warning(format!("GitHub gave no digest for {}, so it couldn't be verified", asset.name))?;
  }
  let executable = release::unpack(asset, &gzipped)?;
  release::install(&exe, &executable, &latest.version)?;
  ui::log::success(format!("Updated doup to {} at {}", latest.version, exe.display()))?;
  Ok(Some(exe))
}

/// Runs the new doup at `exe` with the same args plus `--continue`, so the plugins are upgraded with the logic of the
/// new release. On Unix it replaces this process, elsewhere this process waits for it & exits as it does.
fn hand_over(exe: &Path) -> Result<()> {
  let mut command = Command::new(exe);
  command.args(std::env::args_os().skip(1)).arg("--continue");
  io::stdout().flush().ok();
  io::stderr().flush().ok();
  let error = || format!("failed to run the new doup at {}, `doup self-update` again retries", exe.display());

  #[cfg(unix)]
  {
    use std::os::unix::process::CommandExt;
    Err(command.exec()).with_context(error)
  }

  #[cfg(windows)]
  {
    // Ctrl+C reaches both processes, so this one ignores it & leaves the new doup to handle it.
    let _ctrl_c = tokio::signal::windows::ctrl_c();
    let status = command.status().with_context(error)?;
    std::process::exit(status.code().unwrap_or(1));
  }
}

/// Upgrades the plugins of the doup config, if there is one.
async fn upgrade_plugins(args: &SelfUpdateArgs) -> Result<()> {
  let request = UpgradeRequest::new().latest(args.latest);
  let spinner = Activity::spinner("Checking for newer plugins");
  let plan = match upgrade::plan(args.dir.as_deref(), &request, &PackageClient::new()).await {
    Ok(plan) => plan,
    Err(UpgradeError::NoConfig { .. }) => {
      spinner.stop("Found no doup config, so there are no plugins to upgrade")?;
      return Ok(());
    }
    Err(err) => {
      spinner.error("Failed to check for newer plugins")?;
      return Err(err.into());
    }
  };
  spinner.stop(format!("Checked the plugins of {}", plan.config_file().display()))?;
  let root = plan.config_file().parent().unwrap_or(Path::new("")).to_path_buf();
  let relative = |path: &Path| path.strip_prefix(&root).unwrap_or(path).display().to_string();

  if !plan.has_changes() {
    ui::log::success("Every plugin is up to date")?;
    return Ok(());
  }
  ui::note("Plugin upgrades", summary(&plan))?;
  warn_incompatible(&plan)?;

  let files = plan.changed_files().into_iter().map(relative).collect::<Vec<_>>().join(" & ");
  if !confirm(args, format!("Write {files}?"), true)? {
    ui::log::info("Left the plugins as they were")?;
    return Ok(());
  }
  let report = plan.apply()?;
  let written: Vec<_> = report.written().iter().map(|path| relative(path)).collect();
  ui::log::success(format!("Wrote {}", written.join(" & ")))?;
  Ok(())
}

/// Warns about the plugins the running doup won't be able to load once upgraded.
fn warn_incompatible(plan: &UpgradePlan) -> Result<()> {
  let current = release::current_version();
  let incompatible: Vec<_> = plan
    .incompatible_with(&current)
    .iter()
    .map(|plugin| format!("{} {}", plugin.name(), plugin.to().map(ToString::to_string).unwrap_or_default()))
    .collect();
  if !incompatible.is_empty() {
    ui::log::warning(format!(
      "doup {current} can't load {}, update doup too, or upgrade without --latest",
      incompatible.join(", ")
    ))?;
  }
  Ok(())
}

/// What will happen to each plugin, for the user to confirm.
fn summary(plan: &UpgradePlan) -> String {
  let width = plan.plugins().iter().map(|plugin| plugin.name().len()).max().unwrap_or(0);
  plan
    .plugins()
    .iter()
    .map(|plugin| format!("{:<width$}  {}", plugin.name(), describe(plugin)))
    .collect::<Vec<_>>()
    .join("\n")
}

/// What will happen to `plugin`, eg: `0.1.7 → 0.1.9, requiring 0.1.9 instead of 0.1.7`.
fn describe(plugin: &UpgradedPlugin) -> String {
  let version = |version: Option<&semver::Version>| version.map_or("unlocked".to_string(), ToString::to_string);
  let requirement = |used: &str| used.split_once('@').map_or("*", |(_, requirement)| requirement).to_string();
  match plugin.status() {
    UpgradeStatus::Module => format!("{} is a wasm module, upgrade it by hand", plugin.from_use()),
    UpgradeStatus::UpToDate => format!("{} is up to date", version(plugin.to())),
    _ => {
      let mut description = match plugin.from() == plugin.to() {
        true => version(plugin.to()),
        false => format!("{} → {}", version(plugin.from()), version(plugin.to())),
      };
      if plugin.from_use() != plugin.to_use() {
        description.push_str(&format!(
          ", requiring {} instead of {}",
          requirement(plugin.to_use()),
          requirement(plugin.from_use())
        ));
      }
      description
    }
  }
}

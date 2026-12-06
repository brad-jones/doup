use super::update;
use anyhow::{Result, bail};
use clap::Args;
use cliclack as ui;
use doup_config::bot::DoupBotConfigFile;
use doup_config::network::{BotSecret, SecretSource};
use doup_core::Updater;
use doup_core::init::ecosystem::{DetectedEcosystem, ECOSYSTEMS, EcosystemInfo};
use doup_core::init::platform::{PLATFORMS, Platform, PlatformInfo, PlatformKind};
use doup_core::init::{self, CONFIG_FILE_NAME, Discovery, InitPlan, InitReport};
use doup_core::lock::PackageClient;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

mod github;

/// Guided onboarding, sets up the repo you're in to have its dependencies updated by doup
///
/// Asks a few questions, suggesting answers from what it finds in the repo (its origin, its manifests & its CI), then
/// writes doup.yaml, doup.lock & a CI workflow that runs doup on a schedule, & offers to do a dry run. It's for humans
/// at a terminal, so needs one; anything else can write a doup.yaml itself, see the README.
#[derive(Args)]
pub struct InitArgs {}

pub async fn init(_args: InitArgs) -> Result<()> {
  if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
    bail!(
      "doup init asks questions, so needs a terminal. Without one, write a {CONFIG_FILE_NAME} by hand, see \
       https://github.com/brad-jones/doup#readme"
    );
  }
  match run().await {
    Err(err) if is_cancelled(&err) => {
      ui::outro_cancel("Cancelled")?;
      Ok(())
    }
    result => result,
  }
}

/// Whether the user cancelled a prompt, eg: with Esc or Ctrl+C.
fn is_cancelled(err: &anyhow::Error) -> bool {
  err.downcast_ref::<io::Error>().is_some_and(|err| err.kind() == io::ErrorKind::Interrupted)
}

async fn run() -> Result<()> {
  ui::intro(" doup init ")?;
  let bot = DoupBotConfigFile::load_or_default(None, None)?.merged;
  let discovery = init::discover(Path::new("."), bot.git_backend).await?;
  ui::log::info(format!("Setting up the repo at {}", discovery.root().display()))?;

  if let Some(existing) = discovery.existing_config() {
    let prompt = format!("{} already exists, replace it?", relative(&discovery, existing));
    if !ui::confirm(prompt).initial_value(false).interact()? {
      ui::outro_cancel("Left the existing config alone, `doup add` & `doup remove` change its plugins")?;
      return Ok(());
    }
  }

  let platform = choose_platform(&discovery)?;
  let platform = match platform.kind {
    PlatformKind::Github => github::prompt(&discovery)?,
    _ => bail!("doup init can't set up {} yet", platform.label),
  };
  let plan = InitPlan { ecosystems: choose_ecosystems(&discovery)?, platform };

  ui::note("Ready to write", summary(&discovery, &plan))?;
  if !ui::confirm("Write these files?").initial_value(true).interact()? {
    ui::outro_cancel("Nothing was written")?;
    return Ok(());
  }
  let spinner = ui::spinner();
  spinner.start("Resolving the latest version of every plugin");
  let report = match init::write(&discovery, &plan, &PackageClient::new()).await {
    Ok(report) => {
      spinner.stop("Resolved the latest version of every plugin");
      report
    }
    Err(err) => {
      spinner.error("Failed to write the files");
      return Err(err.into());
    }
  };
  report_written(&discovery, &report)?;

  if discovery.origin().is_none() {
    ui::log::warning("Skipping the dry run, the repo has no origin remote for it to clone")?;
  } else if ui::confirm("Do a dry run now? Nothing is pushed & no pull request is touched")
    .initial_value(true)
    .interact()?
  {
    dry_run(&discovery, &plan.platform, bot).await?;
  }

  let mut steps = vec![format!("Commit {}", written_files(&discovery, &report).join(", "))];
  steps.extend(match &plan.platform {
    Platform::Github(settings) => github::next_steps(settings),
    _ => Vec::new(),
  });
  steps.push("Read more about doup at https://github.com/brad-jones/doup#readme".into());
  let steps: Vec<_> = steps.iter().enumerate().map(|(index, step)| format!("{}. {step}", index + 1)).collect();
  ui::note("Next steps", steps.join("\n"))?;
  ui::outro("All set!")?;
  Ok(())
}

fn choose_platform(discovery: &Discovery) -> Result<&'static PlatformInfo> {
  let supported = PLATFORMS.iter().map(|info| info.label).collect::<Vec<_>>().join(", ");
  match (discovery.platform(), discovery.origin()) {
    (Some(info), Some(origin)) => ui::log::info(format!("Detected {} from the origin {origin}", info.label))?,
    (None, Some(origin)) => ui::log::warning(format!(
      "Couldn't tell which platform hosts the origin {origin}, doup supports {supported} today, pick the one it is"
    ))?,
    (_, None) => ui::log::warning("The repo has no origin remote, so its platform couldn't be detected")?,
  }
  let mut select = ui::select("Which platform hosts the repo?");
  for info in PLATFORMS {
    let hint = if discovery.platform() == Some(info) { "detected" } else { "" };
    select = select.item(info, info.label, hint);
  }
  if let Some(detected) = discovery.platform() {
    select = select.initial_value(detected);
  }
  Ok(select.interact()?)
}

fn choose_ecosystems(discovery: &Discovery) -> Result<Vec<&'static EcosystemInfo>> {
  let detected = discovery.ecosystems();
  if detected.is_empty() {
    ui::log::warning("Found no manifests of an ecosystem doup supports, pick the ones the repo uses")?;
  }
  let mut select = ui::multiselect("Which kinds of dependencies should doup keep up to date?").required(true);
  for info in ECOSYSTEMS {
    let found = detected.iter().find(|found| found.info().name == info.name);
    select = select.item(info, info.label, found.map(found_hint).unwrap_or_default());
  }
  select = select.initial_values(detected.iter().map(DetectedEcosystem::info).collect());
  Ok(select.interact()?)
}

/// Where an ecosystem was found, eg: `found Cargo.toml & 9 more`.
fn found_hint(detected: &DetectedEcosystem) -> String {
  match detected.manifests() {
    [] => String::new(),
    [only] => format!("found {}", only.display()),
    [first, rest @ ..] => format!("found {} & {} more", first.display(), rest.len()),
  }
}

/// What's about to be written, for the user to confirm.
fn summary(discovery: &Discovery, plan: &InitPlan) -> String {
  let mut files = vec![CONFIG_FILE_NAME.to_owned(), "doup.lock".to_owned()];
  files.extend(plan.platform.ci_files().iter().map(|file| file.path.display().to_string()));
  let ecosystems: Vec<_> = plan.ecosystems.iter().map(|info| info.label).collect();

  let mut rows = vec![("Platform", plan.platform.info().label.to_owned())];
  rows.extend(match &plan.platform {
    Platform::Github(settings) => github::summary(settings),
    _ => Vec::new(),
  });
  rows.push(("Ecosystems", ecosystems.join(", ")));
  rows.push(("Files", files.join(", ")));
  if let Some(existing) = discovery.existing_config().filter(|existing| !existing.ends_with(CONFIG_FILE_NAME)) {
    rows.push(("Removes", relative(discovery, existing)));
  }
  let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
  rows.iter().map(|(label, value)| format!("{label:<width$}  {value}")).collect::<Vec<_>>().join("\n")
}

fn report_written(discovery: &Discovery, report: &InitReport) -> Result<()> {
  if let Some(replaced) = report.replaced_config() {
    ui::log::info(format!("Removed {}", relative(discovery, replaced)))?;
  }
  ui::log::success(format!(
    "Wrote {}\nwith {}",
    written_files(discovery, report).join(", "),
    report.plugins().join(", ")
  ))?;
  Ok(())
}

fn written_files(discovery: &Discovery, report: &InitReport) -> Vec<String> {
  let files: Vec<PathBuf> = [report.config_file(), report.lock().lock_file()]
    .into_iter()
    .map(Path::to_path_buf)
    .chain(report.ci_files().iter().cloned())
    .collect();
  files.iter().map(|file| relative(discovery, file)).collect()
}

/// `path` relative to the repo's root, for display.
fn relative(discovery: &Discovery, path: &Path) -> String {
  path.strip_prefix(discovery.root()).unwrap_or(path).display().to_string()
}

/// Runs `doup update --local --dry-run` on the repo, with a token for the platform if the bot config has none.
async fn dry_run(discovery: &Discovery, platform: &Platform, mut bot: DoupBotConfigFile) -> Result<()> {
  if let Some(secret) = platform.local_secret().filter(|secret| !bot.secrets.contains_key(secret.name)) {
    let token = match platform {
      Platform::Github(settings) => github::local_token(discovery, settings, &secret.hosts).await?,
      _ => None,
    };
    let Some(token) = token else {
      ui::log::warning("Skipped the dry run, it needs a token to reach the platform")?;
      return Ok(());
    };
    bot.secrets.insert(secret.name.to_owned(), BotSecret { source: SecretSource::Value(token), hosts: secret.hosts });
  }

  let spinner = ui::spinner();
  spinner.start("Doing a dry run, the same as `doup update --local --dry-run`");
  let report = match Updater::from_config(&bot).local(discovery.root()).await {
    Ok(updater) => updater.dry_run(true).run().await,
    Err(err) => {
      spinner.error("The dry run failed");
      return Err(err.into());
    }
  };
  let failed = report.failed_repos().count() > 0;
  match failed {
    false => spinner.stop("Did a dry run"),
    true => spinner.error("The dry run failed"),
  }
  ui::note("Dry run", update::render(&report, update::Detail::Brief).trim())?;
  match failed {
    false => ui::log::success("doup is ready to go, `doup update --local --dry-run` shows why it would do the above")?,
    true => ui::log::error("`doup update --local --dry-run -v` tries again, with more detail")?,
  }
  Ok(())
}

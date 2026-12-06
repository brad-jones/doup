use anyhow::{Result, bail};
use clap::Args;
use doup_config::{bot::DoupBotConfigFile, file::ConfigFile};
use doup_core::{ActionOutcome, RepoReport, UpdateReport, Updater};
use std::error::Error;
use std::fmt::Write;
use std::path::PathBuf;

/// Runs the doup update process
#[derive(Args)]
pub struct UpdateArgs {
  /// Does not make any changes or create any PRs, only reports what actions would be taken.
  #[arg(long)]
  dry_run: bool,

  /// Updates only the git repo checked out at DIR (default: the current dir), instead of the bot config's repos.
  ///
  /// The repo's doup config & lock file are read from the checkout as they are, uncommitted changes included, while
  /// its dependencies are updated from a fresh clone of its origin's default branch. The bot config is optional.
  /// Without --dry-run pull requests really are opened, so the platform plugin needs credentials, eg:
  /// DOUP_REPO_PLATFORM__WITH__GITHUB_TOKEN.
  #[arg(long, value_name = "DIR", num_args = 0..=1, default_missing_value = ".")]
  local: Option<PathBuf>,
}

pub async fn update(args: UpdateArgs) -> Result<()> {
  // Load the bot config. This controls settings that affect the
  // overall operation of doup - eg: which git backend to use.
  let updater = match &args.local {
    None => Updater::from_config(&DoupBotConfigFile::load(None, None)?.merged),
    Some(dir) => {
      let config = DoupBotConfigFile::load_or_default(None, None)?.merged;
      Updater::from_config(&config).local(dir).await?
    }
  };
  let report = updater.dry_run(args.dry_run).run().await;
  print!("{}", render(&report, Detail::Full));

  let failed = report.failed_repos().count();
  if failed > 0 {
    bail!("{failed} repo(s) failed to update");
  }
  Ok(())
}

/// How much of an [`UpdateReport`] [`render`] shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Detail {
  /// Every action, why it was taken & any errors.
  Full,

  /// Every action & any errors, but not why, for a quick overview.
  Brief,
}

/// A summary of `report` for humans: every action taken (or planned) in each repo, why (see [`Detail`]), & any errors.
pub(crate) fn render(report: &UpdateReport, detail: Detail) -> String {
  let mut out = String::new();
  for repo in report.repos() {
    render_repo(&mut out, repo, detail);
  }
  out
}

fn render_repo(out: &mut String, repo: &RepoReport, detail_level: Detail) {
  let _ = writeln!(out, "\n{}", repo.origin());
  for err in repo.dependency_errors() {
    let _ = writeln!(out, "  {:<13} {}", "error", chain(err));
  }
  for report in repo.actions() {
    let (status, detail) = match report.outcome() {
      ActionOutcome::Planned => ("planned", None),
      ActionOutcome::Skipped => ("skipped", None),
      ActionOutcome::Done { url: Some(url) } => ("done", Some(url.clone())),
      ActionOutcome::Done { url: None } => ("done", None),
      ActionOutcome::Failed(err) => ("failed", Some(chain(err))),
      ActionOutcome::NotAttempted => ("not attempted", None),
      _ => ("unknown", None),
    };
    let _ = writeln!(out, "  {status:<13} {}", report.action());
    if detail_level == Detail::Full {
      let _ = writeln!(out, "  {:<13} {}", "", report.action().reason());
    }
    if let Some(detail) = detail {
      let _ = writeln!(out, "  {:<13} {detail}", "");
    }
  }
  if let Some(err) = repo.error() {
    let _ = writeln!(out, "  {:<13} {}", "error", chain(err));
  } else if repo.actions().is_empty() && repo.dependency_errors().is_empty() {
    let _ = writeln!(out, "  nothing to do");
  }
}

/// `err` and its sources, joined like anyhow's `{:#}`.
fn chain(err: &dyn Error) -> String {
  let mut out = err.to_string();
  let mut source = err.source();
  while let Some(err) = source {
    let _ = write!(out, ": {err}");
    source = err.source();
  }
  out
}

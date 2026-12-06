//! The questions `doup init` asks to set up GitHub.

use anyhow::Result;
use cliclack as ui;
use doup_core::init::Discovery;
use doup_core::init::platform::Platform;
use doup_core::init::platform::github::{
  ActionsAuth, ActionsRef, ActionsScope, DEFAULT_HOST, GithubActions, GithubSettings, WORKFLOW_PATH, default_api_url,
  discover_app_secrets, validate_api_url, validate_repository, validate_timezone,
};
use doup_core::init::schedule::{Schedule, Weekday, validate_cron};

/// Asks for the repository, the API of a GitHub Enterprise Server & how GitHub Actions should run doup.
pub fn prompt(discovery: &Discovery) -> Result<Platform> {
  let location = discovery.location();
  let repository = ui::input("Which repository should doup open pull requests in?")
    .validate(|value: &String| validate_repository(value.trim()));
  let mut repository =
    match location.map(|location| location.path.as_str()).filter(|path| validate_repository(path).is_ok()) {
      Some(path) => repository.default_input(path),
      None => repository.placeholder("owner/name"),
    };
  let repository = repository.interact::<String>()?.trim().to_owned();

  let api_url = match location.map(|location| location.host.as_str()) {
    Some(DEFAULT_HOST) => None,
    Some(host) => Some(ask_api_url(Some(&default_api_url(host)))?),
    None if ui::confirm("Is the repo on github.com?").initial_value(true).interact()? => None,
    None => Some(ask_api_url(None)?),
  };

  let workflow = discovery.root().join(WORKFLOW_PATH);
  let mut use_actions = ui::confirm("Run doup on a schedule with GitHub Actions?").initial_value(true).interact()?;
  if use_actions && workflow.exists() {
    use_actions =
      ui::confirm(format!("{WORKFLOW_PATH} already exists, replace it?")).initial_value(false).interact()?;
  }
  let actions = match use_actions {
    true => Some(GithubActions { schedule: ask_schedule()?, timezone: ask_timezone()?, auth: ask_auth(discovery)? }),
    false => None,
  };
  Ok(Platform::Github(GithubSettings { repository, api_url, actions }))
}

fn ask_api_url(suggestion: Option<&str>) -> Result<String> {
  let input = ui::input("Where is the REST API of your GitHub Enterprise Server?")
    .validate(|value: &String| validate_api_url(value.trim()));
  let mut input = match suggestion {
    Some(suggestion) => input.default_input(suggestion),
    None => input.placeholder("https://github.example.com/api/v3"),
  };
  Ok(input.interact::<String>()?.trim().to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frequency {
  Hourly,
  Daily,
  Weekly,
  Custom,
}

fn ask_schedule() -> Result<Schedule> {
  let frequency = ui::select("How often should doup look for updates?")
    .item(Frequency::Daily, "Daily", "")
    .item(Frequency::Weekly, "Weekly", "")
    .item(Frequency::Hourly, "Hourly", "")
    .item(Frequency::Custom, "Custom", "your own cron expression")
    .initial_value(Frequency::Daily)
    .interact()?;
  Ok(match frequency {
    Frequency::Hourly => Schedule::Hourly,
    Frequency::Daily => Schedule::Daily { hour: ask_hour()? },
    Frequency::Weekly => {
      let mut day = ui::select("On which day?");
      for weekday in Weekday::ALL {
        day = day.item(weekday, weekday, "");
      }
      Schedule::Weekly { day: day.initial_value(Weekday::Monday).interact()?, hour: ask_hour()? }
    }
    Frequency::Custom => {
      let cron: String = ui::input("Which cron expression?")
        .placeholder("0 4 * * 1-5")
        .validate(|value: &String| validate_cron(value))
        .interact()?;
      Schedule::Cron(cron.trim().to_owned())
    }
  })
}

fn ask_hour() -> Result<u8> {
  let hour: String = ui::input("At what hour (0-23)? doup picks the minute, so not every repo runs at once")
    .default_input("4")
    .validate(|value: &String| match value.trim().parse::<u8>() {
      Ok(hour) if hour < 24 => Ok(()),
      _ => Err("pick an hour from 0 to 23"),
    })
    .interact()?;
  Ok(hour.trim().parse()?)
}

/// The IANA time zone of the schedule, `None` for UTC.
fn ask_timezone() -> Result<Option<String>> {
  let local = iana_time_zone::get_timezone().ok().filter(|timezone| validate_timezone(timezone).is_ok());
  let timezone: String = ui::input("Which time zone is the schedule in?")
    .default_input(local.as_deref().unwrap_or("UTC"))
    .validate(|value: &String| validate_timezone(value.trim()))
    .interact()?;
  let timezone = timezone.trim();
  Ok((!matches!(timezone, "UTC" | "Etc/UTC")).then(|| timezone.to_owned()))
}

fn ask_auth(discovery: &Discovery) -> Result<ActionsAuth> {
  let existing = discover_app_secrets(discovery.root());
  if let Some((client_id, private_key)) = &existing {
    ui::log::info(format!("Found a GitHub App used by another workflow, with {client_id} & {private_key}"))?;
  }
  let use_app = ui::confirm("Do you have a GitHub App for doup to open pull requests as?")
    .initial_value(existing.is_some())
    .interact()?;
  if !use_app {
    ui::log::warning(
      "Using the workflow's own token then. Pull requests opened with it don't trigger other workflows, so their \
       checks won't run. A GitHub App fixes that, rerun doup init to switch",
    )?;
    return Ok(ActionsAuth::DefaultToken);
  }
  let (client_id, private_key) =
    existing.unwrap_or_else(|| (ActionsRef::secret("DOUP_APP_CLIENT_ID"), ActionsRef::secret("DOUP_APP_PRIVATE_KEY")));
  Ok(ActionsAuth::App {
    client_id: ask_ref("Which secret (or vars.NAME variable) holds the app's client ID?", &client_id)?,
    private_key: ask_ref("Which secret holds the app's private key?", &private_key)?,
  })
}

fn ask_ref(prompt: &str, default: &ActionsRef) -> Result<ActionsRef> {
  let value: String = ui::input(prompt)
    .default_input(&default.to_string())
    .validate(|value: &String| value.parse::<ActionsRef>().map(drop))
    .interact()?;
  value.parse().map_err(anyhow::Error::msg)
}

/// The GitHub settings, for the summary of what's about to be written.
pub fn summary(settings: &GithubSettings) -> Vec<(&'static str, String)> {
  let mut rows = vec![("Repository", settings.repository.clone())];
  if let Some(api_url) = &settings.api_url {
    rows.push(("API", api_url.clone()));
  }
  let Some(actions) = &settings.actions else {
    rows.push(("CI", "none".to_owned()));
    return rows;
  };
  let timezone = actions.timezone.as_deref().unwrap_or("UTC");
  rows.push(("CI", format!("GitHub Actions, {} {timezone}", actions.schedule)));
  let token = match &actions.auth {
    ActionsAuth::App { .. } => "a GitHub App's",
    _ => "the workflow's own, PR checks won't run",
  };
  rows.push(("Token", token.to_owned()));
  rows
}

/// What's left for the user to do on GitHub.
pub fn next_steps(settings: &GithubSettings) -> Vec<String> {
  let Some(actions) = &settings.actions else {
    return vec!["Run doup somewhere, eg: with its GitHub Action, see the README".into()];
  };
  let mut steps = Vec::new();
  match &actions.auth {
    ActionsAuth::App { client_id, private_key } => {
      steps.push(format!("Make sure {client_id} & {private_key} are set, eg: `{}`", set_command(private_key)));
      steps.push("Give the app read & write access to Contents & Pull requests, & install it on the repo".into());
    }
    _ => steps
      .push("Allow GitHub Actions to create pull requests: Settings > Actions > General > Workflow permissions".into()),
  }
  steps.push("Once pushed, run it with `gh workflow run doup.yaml` or wait for its schedule".into());
  steps
}

fn set_command(reference: &ActionsRef) -> String {
  match reference.scope {
    ActionsScope::Secrets => format!("gh secret set {}", reference.name),
    ActionsScope::Vars => format!("gh variable set {}", reference.name),
  }
}

/// A token for a local run, from `GITHUB_TOKEN`, `GH_TOKEN` or the GitHub CLI, or pasted, as the user chooses.
pub async fn local_token(discovery: &Discovery, settings: &GithubSettings, hosts: &[String]) -> Result<Option<String>> {
  ui::log::info(format!(
    "The dry run needs a GitHub token. Only doup's proxy ever sees it, which only sends it to {}",
    hosts.join(", ")
  ))?;
  for var in ["GITHUB_TOKEN", "GH_TOKEN"] {
    if let Some(token) = std::env::var(var).ok().filter(|token| !token.trim().is_empty())
      && ui::confirm(format!("Use the token in ${var}?")).initial_value(true).interact()?
    {
      return Ok(Some(token.trim().to_owned()));
    }
  }

  let host = match &settings.api_url {
    None => DEFAULT_HOST,
    Some(_) => discovery.location().map_or(DEFAULT_HOST, |location| location.host.as_str()),
  };
  let gh = tokio::process::Command::new("gh").args(["auth", "token", "--hostname", host]).output().await;
  if let Ok(output) = gh
    && output.status.success()
  {
    let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !token.is_empty()
      && ui::confirm("Use the token of the GitHub CLI (`gh auth token`)?").initial_value(true).interact()?
    {
      return Ok(Some(token));
    }
  }

  let token =
    ui::password("Paste a GitHub token (leave empty to skip the dry run)").mask('▪').allow_empty().interact()?;
  Ok(Some(token.trim().to_owned()).filter(|token| !token.is_empty()))
}

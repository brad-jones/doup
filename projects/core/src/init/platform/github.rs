//! What `doup init` sets up for GitHub: the `doup:platform-plugin-github` config & a GitHub Actions workflow.

use super::{CiFile, LocalSecret};
use crate::init::schedule::{Schedule, spread_minute};
use crate::init::{DOUP_VERSION, yaml_scalar};
use std::fmt::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tracing::debug;

/// The host of github.com, the one host GitHub is detected for.
pub const DEFAULT_HOST: &str = "github.com";

/// Where `doup init` writes the workflow that runs doup.
pub const WORKFLOW_PATH: &str = ".github/workflows/doup.yaml";

/// The secret the token is shared with every plugin as, `${secret:github_token}`.
const TOKEN_SECRET: &str = "github_token";

/// The GitHub settings `doup init` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubSettings {
  /// The repository pull requests are opened in, eg: `brad-jones/doup`, see [`validate_repository`].
  pub repository: String,

  /// The REST API of a GitHub Enterprise Server, eg: `https://github.example.com/api/v3`, `None` for github.com.
  pub api_url: Option<String>,

  /// The GitHub Actions workflow to run doup with, `None` to not write one.
  pub actions: Option<GithubActions>,
}

/// How the GitHub Actions workflow runs doup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubActions {
  pub schedule: Schedule,

  /// The IANA time zone the schedule is in, eg: `Australia/Sydney`, `None` for UTC. See [`validate_timezone`].
  pub timezone: Option<String>,

  pub auth: ActionsAuth,
}

/// The token the workflow runs doup with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionsAuth {
  /// A token minted for a GitHub App, from its client ID & private key. Pull requests it opens run their checks.
  App { client_id: ActionsRef, private_key: ActionsRef },

  /// The workflow's own `github.token`. Pull requests opened with it don't trigger other workflows, so their checks
  /// never run, & the repo must allow GitHub Actions to create pull requests.
  DefaultToken,
}

/// Where a workflow reads a value from: a secret or a configuration variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionsScope {
  Secrets,
  Vars,
}

/// A secret or configuration variable of GitHub Actions, eg: `secrets.DOUP_APP_PRIVATE_KEY`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActionsRef {
  pub scope: ActionsScope,
  pub name: String,
}

impl ActionsRef {
  pub fn secret(name: impl Into<String>) -> Self {
    Self { scope: ActionsScope::Secrets, name: name.into() }
  }

  /// The workflow expression that reads it, eg: `${{ secrets.NAME }}`.
  pub fn expression(&self) -> String {
    format!("${{{{ {self} }}}}")
  }
}

impl fmt::Display for ActionsRef {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let scope = match self.scope {
      ActionsScope::Secrets => "secrets",
      ActionsScope::Vars => "vars",
    };
    write!(f, "{scope}.{}", self.name)
  }
}

impl FromStr for ActionsRef {
  type Err = String;

  /// Reads `NAME` (a secret), `secrets.NAME`, `vars.NAME` or any of those as an expression, eg: `${{ vars.NAME }}`.
  fn from_str(value: &str) -> Result<Self, Self::Err> {
    let value = value.trim();
    let inner = value.strip_prefix("${{").and_then(|v| v.strip_suffix("}}")).map_or(value, str::trim);
    let (scope, name) = match inner.split_once('.') {
      Some(("secrets", name)) => (ActionsScope::Secrets, name),
      Some(("vars", name)) => (ActionsScope::Vars, name),
      Some(_) => return Err(format!("'{value}' is neither a secret nor a variable, eg: secrets.NAME or vars.NAME")),
      None => (ActionsScope::Secrets, inner),
    };
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
      && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
      return Err(format!("'{name}' is not a valid name, use letters, digits & underscores"));
    }
    Ok(Self { scope, name: name.to_owned() })
  }
}

impl GithubSettings {
  /// Settings for `repository` on github.com, without a workflow.
  pub fn new(repository: impl Into<String>) -> Self {
    Self { repository: repository.into(), api_url: None, actions: None }
  }

  pub(crate) fn shared_with(&self) -> Vec<(&'static str, String)> {
    vec![(TOKEN_SECRET, format!("${{secret:{TOKEN_SECRET}}}"))]
  }

  pub(crate) fn with(&self) -> Vec<(&'static str, String)> {
    let mut with = vec![("repository", self.repository.clone())];
    if let Some(api_url) = &self.api_url {
      with.push(("api_url", api_url.clone()));
    }
    with
  }

  /// The host of the API, eg: `api.github.com`.
  fn api_host(&self) -> String {
    let host = self.api_url.as_deref().and_then(|url| url.split_once("://")).map(|(_, rest)| {
      let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
      authority.rsplit_once('@').map_or(authority, |(_, host)| host).to_ascii_lowercase()
    });
    host.unwrap_or_else(|| format!("api.{DEFAULT_HOST}"))
  }

  pub(crate) fn local_secret(&self) -> LocalSecret {
    let mut hosts = vec![self.api_host()];
    if self.api_url.is_none() {
      hosts.extend([DEFAULT_HOST.to_owned(), "*.githubusercontent.com".to_owned()]);
    }
    LocalSecret { name: TOKEN_SECRET, hosts }
  }

  pub(crate) fn ci_files(&self) -> Vec<CiFile> {
    match &self.actions {
      Some(actions) => vec![CiFile { path: PathBuf::from(WORKFLOW_PATH), contents: self.render_workflow(actions) }],
      None => Vec::new(),
    }
  }

  /// The GitHub Actions workflow, modelled on the one doup updates itself with.
  fn render_workflow(&self, actions: &GithubActions) -> String {
    let cron = actions.schedule.cron(spread_minute(&self.repository));
    let mut out = String::new();
    out
      .push_str("# Keeps the dependencies of this repo up to date with doup, see https://github.com/brad-jones/doup\n");
    out.push_str("name: Update Dependencies\n\non:\n  workflow_dispatch:\n  schedule:\n");
    let _ = writeln!(out, "    - cron: \"{cron}\"");
    if let Some(timezone) = &actions.timezone {
      let _ = writeln!(out, "      timezone: {}", yaml_scalar(timezone));
    }
    out.push('\n');
    if actions.auth == ActionsAuth::DefaultToken {
      out.push_str(concat!(
        "# Lets the default token push doup's branches & open its pull requests. Pull requests opened with it don't\n",
        "# trigger other workflows though, so their checks won't run, use a GitHub App token for that.\n",
        "permissions:\n  contents: write\n  pull-requests: write\n\n",
      ));
    }
    out.push_str("jobs:\n  update:\n    runs-on: ubuntu-latest\n    steps:\n");
    if let ActionsAuth::App { client_id, private_key } = &actions.auth {
      out.push_str(concat!(
        "      - name: 🔑 Authenticate as Github App\n",
        "        uses: actions/create-github-app-token@v3\n",
        "        id: app-token\n",
        "        with:\n",
      ));
      let _ = writeln!(out, "          client-id: {}", client_id.expression());
      let _ = writeln!(out, "          private-key: {}\n", private_key.expression());
    }
    out.push_str("      - name: 🚀 Update Dependencies with Doup\n");
    let _ = writeln!(out, "        uses: brad-jones/doup@v{DOUP_VERSION}");
    if matches!(actions.auth, ActionsAuth::App { .. }) {
      out.push_str("        with:\n          token: ${{ steps.app-token.outputs.token }}\n");
    }
    out
  }
}

/// Checks `repository` is an `owner/name`, as the platform plugin requires.
///
/// # Errors
///
/// A message for humans saying what's wrong.
pub fn validate_repository(repository: &str) -> Result<(), String> {
  let valid_part =
    |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
  match repository.split_once('/') {
    Some((owner, name)) if valid_part(owner) && valid_part(name) => Ok(()),
    _ => Err(format!("'{repository}' is not an owner/name, eg: brad-jones/doup")),
  }
}

/// The REST API a GitHub Enterprise Server at `host` usually serves, a suggestion only.
pub fn default_api_url(host: &str) -> String {
  format!("https://{host}/api/v3")
}

/// Checks `api_url` is an `http(s)://` URL, as the platform plugin requires.
///
/// # Errors
///
/// A message for humans saying what's wrong.
pub fn validate_api_url(api_url: &str) -> Result<(), String> {
  let rest = api_url.strip_prefix("https://").or_else(|| api_url.strip_prefix("http://"));
  match rest {
    Some(rest) if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_graphic()) => Ok(()),
    _ => Err(format!("'{api_url}' is not an http(s):// URL, eg: https://github.example.com/api/v3")),
  }
}

/// Checks `timezone` looks like an IANA time zone, eg: `Australia/Sydney` or `UTC`.
///
/// # Errors
///
/// A message for humans saying what's wrong.
pub fn validate_timezone(timezone: &str) -> Result<(), String> {
  let valid =
    !timezone.is_empty() && timezone.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'));
  match valid {
    true => Ok(()),
    false => Err(format!("'{timezone}' is not an IANA time zone, eg: Australia/Sydney")),
  }
}

/// The client ID & private key of the first GitHub App token minted by an existing workflow of the repo at `root`, ie:
/// a step using `actions/create-github-app-token`, so the same app can be suggested for doup.
pub fn discover_app_secrets(root: &Path) -> Option<(ActionsRef, ActionsRef)> {
  let mut workflows: Vec<_> = std::fs::read_dir(root.join(".github/workflows"))
    .ok()?
    .filter_map(Result::ok)
    .map(|entry| entry.path())
    .filter(|path| matches!(path.extension().and_then(|e| e.to_str()), Some("yaml" | "yml")))
    .collect();
  workflows.sort();
  workflows.iter().find_map(|path| {
    let yaml = std::fs::read_to_string(path).ok()?;
    match serde_saphyr::from_str::<serde_json::Value>(&yaml) {
      Ok(workflow) => app_secrets(&workflow),
      Err(err) => {
        debug!(path = %path.display(), error = %err, "skipping an unparsable workflow");
        None
      }
    }
  })
}

fn app_secrets(workflow: &serde_json::Value) -> Option<(ActionsRef, ActionsRef)> {
  let jobs = workflow.get("jobs")?.as_object()?;
  let steps = jobs.values().filter_map(|job| job.get("steps")?.as_array()).flatten();
  steps
    .filter(|step| {
      step
        .get("uses")
        .and_then(|uses| uses.as_str())
        .is_some_and(|uses| uses.starts_with("actions/create-github-app-token"))
    })
    .find_map(|step| {
      let with = step.get("with")?;
      let read = |key: &str| with.get(key)?.as_str()?.parse::<ActionsRef>().ok();
      Some((read("client-id")?, read("private-key")?))
    })
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::init::schedule::Weekday;
  use tempfile::TempDir;

  fn actions(auth: ActionsAuth) -> GithubSettings {
    GithubSettings {
      actions: Some(GithubActions {
        schedule: Schedule::Weekly { day: Weekday::Monday, hour: 4 },
        timezone: Some("Australia/Sydney".into()),
        auth,
      }),
      ..GithubSettings::new("brad-jones/doup")
    }
  }

  fn app() -> ActionsAuth {
    ActionsAuth::App { client_id: "vars.APP_CLIENT_ID".parse().unwrap(), private_key: ActionsRef::secret("APP_KEY") }
  }

  #[test]
  fn reads_secret_and_variable_references() {
    for (value, expected) in [
      ("DOUP_KEY", "secrets.DOUP_KEY"),
      ("secrets.DOUP_KEY", "secrets.DOUP_KEY"),
      (" vars._ID ", "vars._ID"),
      ("${{ secrets.DOUP_KEY }}", "secrets.DOUP_KEY"),
      ("${{vars.ID}}", "vars.ID"),
    ] {
      assert_eq!(value.parse::<ActionsRef>().unwrap().to_string(), expected, "{value}");
    }
    for value in ["", "env.KEY", "secrets.", "1KEY", "MY-KEY", "${{ secrets.A || secrets.B }}"] {
      assert!(value.parse::<ActionsRef>().is_err(), "{value}");
    }
    assert_eq!(ActionsRef::secret("KEY").expression(), "${{ secrets.KEY }}");
  }

  #[test]
  fn renders_a_workflow_that_mints_an_app_token() {
    let files = actions(app()).ci_files();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, PathBuf::from(".github/workflows/doup.yaml"));
    let minute = spread_minute("brad-jones/doup");
    assert_eq!(
      files[0].contents,
      format!(
        "# Keeps the dependencies of this repo up to date with doup, see https://github.com/brad-jones/doup
name: Update Dependencies

on:
  workflow_dispatch:
  schedule:
    - cron: \"{minute} 4 * * 1\"
      timezone: Australia/Sydney

jobs:
  update:
    runs-on: ubuntu-latest
    steps:
      - name: 🔑 Authenticate as Github App
        uses: actions/create-github-app-token@v3
        id: app-token
        with:
          client-id: ${{{{ vars.APP_CLIENT_ID }}}}
          private-key: ${{{{ secrets.APP_KEY }}}}

      - name: 🚀 Update Dependencies with Doup
        uses: brad-jones/doup@v{DOUP_VERSION}
        with:
          token: ${{{{ steps.app-token.outputs.token }}}}
"
      )
    );
  }

  #[test]
  fn renders_a_workflow_that_uses_the_default_token() {
    let mut settings = actions(ActionsAuth::DefaultToken);
    settings.actions.as_mut().unwrap().timezone = None;
    let workflow = &settings.ci_files()[0].contents;
    assert!(workflow.contains("permissions:\n  contents: write\n  pull-requests: write\n"), "{workflow}");
    assert!(!workflow.contains("timezone") && !workflow.contains("app-token"), "{workflow}");
    assert!(workflow.ends_with(&format!("uses: brad-jones/doup@v{DOUP_VERSION}\n")), "{workflow}");
    let parsed: serde_json::Value = serde_saphyr::from_str(workflow).unwrap();
    assert_eq!(parsed["permissions"]["pull-requests"], "write");
  }

  #[test]
  fn writes_no_workflow_unless_asked() {
    assert!(GithubSettings::new("a/b").ci_files().is_empty());
  }

  #[test]
  fn discovers_the_app_of_an_existing_workflow() {
    let repo = TempDir::new().unwrap();
    assert_eq!(discover_app_secrets(repo.path()), None);

    let workflows = repo.path().join(".github/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(workflows.join("a.yaml"), "jobs: [not, valid").unwrap();
    std::fs::write(workflows.join("b.yml"), "jobs:\n  x:\n    steps:\n      - uses: actions/checkout@v5\n").unwrap();
    assert_eq!(discover_app_secrets(repo.path()), None);

    // The repo's own workflow that doup updates itself with.
    let ours = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.github/workflows/update.yaml"));
    std::fs::write(workflows.join("c.yaml"), ours.unwrap()).unwrap();
    std::fs::write(workflows.join("d.yaml"), &actions(app()).ci_files()[0].contents).unwrap();
    assert_eq!(
      discover_app_secrets(repo.path()),
      Some((ActionsRef::secret("RENOVATE_CLIENT_ID"), ActionsRef::secret("RENOVATE_PRIVATE_KEY")))
    );
  }

  #[test]
  fn local_runs_send_the_token_to_the_api_only() {
    let hosts = |api_url: Option<&str>| {
      let settings = GithubSettings { api_url: api_url.map(Into::into), ..GithubSettings::new("a/b") };
      settings.local_secret().hosts
    };
    assert_eq!(hosts(None), ["api.github.com", "github.com", "*.githubusercontent.com"]);
    assert_eq!(hosts(Some("https://user@GHE.example.com:8443/api/v3")), ["ghe.example.com:8443"]);
  }

  #[test]
  fn validates_what_the_plugin_requires() {
    assert!(validate_repository("brad-jones/doup.rs").is_ok());
    for repository in ["", "a", "a/", "/b", "a/b/c", "a b/c"] {
      assert!(validate_repository(repository).is_err(), "{repository}");
    }
    assert!(validate_api_url("https://github.example.com/api/v3").is_ok());
    for api_url in ["", "https://", "ftp://example.com", "https://a b"] {
      assert!(validate_api_url(api_url).is_err(), "{api_url}");
    }
    assert!(validate_timezone("America/Argentina/Buenos_Aires").is_ok());
    for timezone in ["", "Australia Sydney", "a:b"] {
      assert!(validate_timezone(timezone).is_err(), "{timezone}");
    }
  }
}

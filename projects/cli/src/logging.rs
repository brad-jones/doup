//! Sets up `tracing` so the logs of doup (& its crates) are written to stderr.
//!
//! When stderr is a terminal & logs are human readable, spans marked with `indicatif.pb_show` (eg: plugin
//! downloads) are also rendered as progress bars, see `tracing-indicatif`.

use clap::{ArgAction, Args, ValueEnum};
use std::io::IsTerminal;
use tracing::level_filters::LevelFilter;
use tracing_indicatif::IndicatifLayer;
use tracing_indicatif::filter::{IndicatifFilter, hide_indicatif_span_fields};
use tracing_subscriber::fmt::format::DefaultFields;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

/// Overrides the log filter entirely. A bare level, eg: `debug`, acts like `-v` & only applies to doup's own crates,
/// anything else is `tracing_subscriber`'s `EnvFilter` syntax, eg: `doup_core=trace,rustls=debug,warn`.
pub const LOG_ENV: &str = "DOUP_LOG";

/// The crates whose logs are shown at the chosen verbosity, every other crate only logs warnings & errors, unless
/// `-vvv` is given.
const CRATES: &[&str] = &["doup", "doup_core", "doup_config", "doup_git", "doup_plugin_host", "wasm_pkg_client"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum LogFormat {
  /// Human readable lines.
  #[default]
  Human,

  /// One JSON object per line, for log aggregators.
  Json,
}

#[derive(Debug, Args)]
pub struct LogArgs {
  /// Log more: -v for debug & -vv for trace logs. -vvv & -vvvv also enable the (very noisy) logs of third party crates
  /// at debug & trace. Ignored when DOUP_LOG is set.
  #[arg(short, long, action = ArgAction::Count, global = true, conflicts_with = "quiet")]
  verbose: u8,

  /// Log less: -q for only warnings & -qq for only errors. Ignored when DOUP_LOG is set.
  #[arg(short, long, action = ArgAction::Count, global = true)]
  quiet: u8,

  /// How logs are written to stderr.
  #[arg(long, value_enum, default_value_t, global = true)]
  log_format: LogFormat,
}

impl LogArgs {
  /// Shows only warnings & errors unless asked otherwise (`-v`, `-q` or [`LOG_ENV`]), for interactive commands whose
  /// own output reads better without INFO logs mixed into it.
  pub fn prefer_quiet(&mut self) {
    if self.verbose == 0 && self.quiet == 0 {
      self.quiet = 1;
    }
  }

  /// The default filter for the chosen verbosity.
  fn filter(&self) -> String {
    let (doup, others) = match (self.verbose, self.quiet) {
      (0, 0) => (LevelFilter::INFO, LevelFilter::WARN),
      (1, _) => (LevelFilter::DEBUG, LevelFilter::WARN),
      (2, _) => (LevelFilter::TRACE, LevelFilter::WARN),
      (3, _) => (LevelFilter::TRACE, LevelFilter::DEBUG),
      (_, 0) => (LevelFilter::TRACE, LevelFilter::TRACE),
      (_, 1) => (LevelFilter::WARN, LevelFilter::WARN),
      _ => (LevelFilter::ERROR, LevelFilter::ERROR),
    };
    scoped_filter(doup, others)
  }
}

/// Shows `doup` level logs of doup's crates & `others` level logs of every other crate.
fn scoped_filter(doup: LevelFilter, others: LevelFilter) -> String {
  let crates = CRATES.iter().map(|name| format!("{name}={doup}"));
  std::iter::once(others.to_string()).chain(crates).collect::<Vec<_>>().join(",")
}

/// The directives to filter logs with for the given [`LOG_ENV`] value.
fn env_directives(value: &str) -> String {
  match value.trim().parse::<LevelFilter>() {
    Ok(level) => scoped_filter(level, level.min(LevelFilter::WARN)),
    Err(_) => value.to_owned(),
  }
}

/// Installs the global subscriber, using the filter in [`LOG_ENV`] when set & valid.
pub fn init(args: &LogArgs) {
  let (filter, invalid_env) = match std::env::var(LOG_ENV) {
    Ok(value) => match EnvFilter::try_new(env_directives(&value)) {
      Ok(filter) => (filter, None),
      Err(err) => (EnvFilter::new(args.filter()), Some(err)),
    },
    Err(_) => (EnvFilter::new(args.filter()), None),
  };

  let registry = tracing_subscriber::registry().with(filter);
  let installed = match args.log_format {
    LogFormat::Human if std::io::stderr().is_terminal() => {
      let progress = IndicatifLayer::new().with_span_field_formatter(hide_indicatif_span_fields(DefaultFields::new()));
      let logs = fmt::layer().with_target(false).with_ansi(true).with_writer(progress.get_stderr_writer());
      registry.with(logs).with(progress.with_filter(IndicatifFilter::new(false))).try_init()
    }
    LogFormat::Human => {
      registry.with(fmt::layer().with_target(false).with_ansi(false).with_writer(std::io::stderr)).try_init()
    }
    LogFormat::Json => registry
      .with(fmt::layer().json().with_current_span(true).with_span_list(true).with_writer(std::io::stderr))
      .try_init(),
  };
  if installed.is_ok()
    && let Some(err) = invalid_env
  {
    tracing::warn!(error = &err as &dyn std::error::Error, "ignoring the invalid filter in {LOG_ENV}");
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use clap::Parser;

  #[derive(Parser)]
  struct Cli {
    #[command(flatten)]
    log: LogArgs,
  }

  fn filter(args: &[&str]) -> String {
    Cli::parse_from(std::iter::once("doup").chain(args.iter().copied())).log.filter()
  }

  #[test]
  fn verbosity_sets_the_level_of_doups_crates_only() {
    assert_eq!(
      filter(&[]),
      "warn,doup=info,doup_core=info,doup_config=info,doup_git=info,doup_plugin_host=info,wasm_pkg_client=info"
    );
    assert!(filter(&["-v"]).contains("doup_core=debug"));
    assert!(filter(&["-vv"]).contains("doup_core=trace"));
    assert!(filter(&["-q"]).contains("doup_core=warn"));
    assert!(filter(&["-qqq"]).contains("doup_core=error"));
    assert!(filter(&["-v"]).starts_with("warn,"));
    assert!(filter(&["-vv"]).starts_with("warn,"));
  }

  #[test]
  fn third_party_crates_are_only_verbose_from_three_vs() {
    assert!(filter(&["-vvv"]).starts_with("debug,doup=trace"));
    assert!(filter(&["-vvvv"]).starts_with("trace,doup=trace"));
    assert!(filter(&["-qq"]).starts_with("error,"));
  }

  #[test]
  fn a_bare_level_in_the_environment_only_applies_to_doups_crates() {
    assert_eq!(env_directives("debug"), filter(&["-v"]));
    assert_eq!(env_directives(" TRACE "), filter(&["-vv"]));
    assert!(env_directives("error").starts_with("error,"));
  }

  #[test]
  fn directives_in_the_environment_are_used_as_they_are() {
    assert_eq!(env_directives("doup_core=trace,rustls=debug,warn"), "doup_core=trace,rustls=debug,warn");
  }

  #[test]
  fn verbose_and_quiet_conflict() {
    assert!(Cli::try_parse_from(["doup", "-v", "-q"]).is_err());
  }

  #[test]
  fn prefer_quiet_only_applies_without_verbosity_flags() {
    let preferring_quiet = |args: &[&str]| {
      let mut log = Cli::parse_from(std::iter::once("doup").chain(args.iter().copied())).log;
      log.prefer_quiet();
      log.filter()
    };
    assert_eq!(preferring_quiet(&[]), filter(&["-q"]));
    assert_eq!(preferring_quiet(&["-v"]), filter(&["-v"]));
    assert_eq!(preferring_quiet(&["-qq"]), filter(&["-qq"]));
  }
}

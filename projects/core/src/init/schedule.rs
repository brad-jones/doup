//! How often doup runs in CI, as a cron expression.

use sha2::{Digest, Sha256};
use std::fmt;

/// A day of the week, as cron numbers them: Sunday is `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weekday {
  Sunday,
  Monday,
  Tuesday,
  Wednesday,
  Thursday,
  Friday,
  Saturday,
}

impl Weekday {
  pub const ALL: [Weekday; 7] = [
    Weekday::Sunday,
    Weekday::Monday,
    Weekday::Tuesday,
    Weekday::Wednesday,
    Weekday::Thursday,
    Weekday::Friday,
    Weekday::Saturday,
  ];

  /// The day's number in a cron expression.
  pub fn cron(self) -> u8 {
    self as u8
  }
}

impl fmt::Display for Weekday {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Debug::fmt(self, f)
  }
}

/// How often doup runs. The minute of the hour isn't chosen, see [`Schedule::cron`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Schedule {
  Hourly,

  /// Every day, at `hour` (`0..=23`).
  Daily {
    hour: u8,
  },

  /// Every week, on `day` at `hour` (`0..=23`).
  Weekly {
    day: Weekday,
    hour: u8,
  },

  /// A cron expression of its own, used as is, see [`validate_cron`].
  Cron(String),
}

impl Schedule {
  /// The schedule as a cron expression. Every run starts at `minute` past the hour, see [`spread_minute`].
  pub fn cron(&self, minute: u8) -> String {
    match self {
      Self::Hourly => format!("{minute} * * * *"),
      Self::Daily { hour } => format!("{minute} {hour} * * *"),
      Self::Weekly { day, hour } => format!("{minute} {hour} * * {}", day.cron()),
      Self::Cron(cron) => cron.trim().to_owned(),
    }
  }
}

impl fmt::Display for Schedule {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::Hourly => write!(f, "hourly"),
      Self::Daily { hour } => write!(f, "daily at {hour:02}:xx"),
      Self::Weekly { day, hour } => write!(f, "every {day} at {hour:02}:xx"),
      Self::Cron(cron) => write!(f, "{}", cron.trim()),
    }
  }
}

/// A minute of the hour (`0..=59`) derived from `seed` (eg: the repo's name), so the many repos that run doup don't
/// all hit the CI runners & registries at the top of the hour, while each repo keeps a stable schedule.
pub fn spread_minute(seed: &str) -> u8 {
  let digest = Sha256::digest(seed.as_bytes());
  (u16::from_be_bytes([digest[0], digest[1]]) % 60) as u8
}

/// Checks `cron` looks like a standard 5 field cron expression (minute, hour, day of month, month & day of week).
///
/// Only the shape is checked, the CI platform has the final say on what it accepts.
///
/// # Errors
///
/// A message for humans saying what's wrong.
pub fn validate_cron(cron: &str) -> Result<(), String> {
  let fields: Vec<_> = cron.split_whitespace().collect();
  if fields.len() != 5 {
    return Err(format!("expected 5 fields (minute hour day month weekday), found {}", fields.len()));
  }
  let valid = |field: &&str| field.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '*' | '/' | ',' | '-'));
  match fields.iter().find(|field| !valid(field)) {
    Some(field) => Err(format!("'{field}' is not a valid cron field")),
    None => Ok(()),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn schedules_become_cron_expressions() {
    assert_eq!(Schedule::Hourly.cron(7), "7 * * * *");
    assert_eq!(Schedule::Daily { hour: 4 }.cron(30), "30 4 * * *");
    assert_eq!(Schedule::Weekly { day: Weekday::Monday, hour: 23 }.cron(0), "0 23 * * 1");
    assert_eq!(Schedule::Weekly { day: Weekday::Sunday, hour: 1 }.cron(5), "5 1 * * 0");
    assert_eq!(Schedule::Cron(" */30 * * * 1-5 ".into()).cron(7), "*/30 * * * 1-5");
  }

  #[test]
  fn the_minute_is_stable_per_seed_and_spread_across_the_hour() {
    assert_eq!(spread_minute("brad-jones/doup"), spread_minute("brad-jones/doup"));
    let minutes: std::collections::HashSet<_> = (0..200).map(|i| spread_minute(&format!("owner/repo-{i}"))).collect();
    assert!(minutes.iter().all(|minute| *minute < 60));
    assert!(minutes.len() > 30, "{minutes:?}");
  }

  #[test]
  fn validates_the_shape_of_cron_expressions() {
    for cron in ["0 4 * * *", "*/15 * * * *", "0 9-17 * * MON-FRI", "0 0 1,15 * *"] {
      assert_eq!(validate_cron(cron), Ok(()), "{cron}");
    }
    for cron in ["", "0 4 * *", "0 4 * * * *", "0 4 * * ?", "@daily"] {
      assert!(validate_cron(cron).is_err(), "{cron}");
    }
  }
}

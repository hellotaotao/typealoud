//! Local tally of AI polish (polish.rs): how often it ran, how often it changed
//! the text, and what it cost the user. On an OpenRouter key that is the
//! `usage.cost` OpenRouter returns, the amount taken from the user's credit; on
//! an OpenAI key the answer's token counts at list price; polish through
//! TypeAloud's relay is free and adds nothing. A request that timed out on our
//! side may still have been charged; those are counted apart so the shortfall
//! is visible.
//!
//! Counts per local calendar day in `polish-stats.json`. Only numbers, never
//! text, and nothing here is sent anywhere.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::Result;
use chrono::{Duration, Local, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::settings;

pub const FILE_NAME: &str = "polish-stats.json";
/// Days older than this are dropped on the next write.
const KEEP_DAYS: i64 = 90;

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
  LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
  /// Not sent: too short, too long, or nothing to tidy.
  Skipped,
  /// Answered and accepted, and the text changed.
  Changed,
  /// Answered and accepted, but nothing changed.
  Unchanged,
  /// Answered, but the answer failed the local checks.
  Rejected,
  /// The request failed (network, key, provider).
  Failed,
  /// No answer within the time limit.
  TimedOut,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Tally {
  #[serde(default)]
  pub sent: u32,
  #[serde(default)]
  pub changed: u32,
  #[serde(default)]
  pub skipped: u32,
  #[serde(default)]
  pub failed: u32,
  #[serde(default)]
  pub timed_out: u32,
  /// US dollars (OpenRouter credits) charged for the answered requests.
  #[serde(default)]
  pub cost: f64,
}

impl Tally {
  fn add(&mut self, outcome: Outcome, cost: Option<f64>) {
    match outcome {
      Outcome::Skipped => self.skipped += 1,
      Outcome::Changed => {
        self.sent += 1;
        self.changed += 1;
      }
      Outcome::Unchanged | Outcome::Rejected => self.sent += 1,
      Outcome::Failed => {
        self.sent += 1;
        self.failed += 1;
      }
      Outcome::TimedOut => {
        self.sent += 1;
        self.timed_out += 1;
      }
    }
    self.cost += cost.filter(|cost| cost.is_finite() && *cost > 0.0).unwrap_or(0.0);
  }

  fn merge(&mut self, other: &Tally) {
    self.sent += other.sent;
    self.changed += other.changed;
    self.skipped += other.skipped;
    self.failed += other.failed;
    self.timed_out += other.timed_out;
    self.cost += other.cost;
  }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
  /// Keyed by local date, `YYYY-MM-DD`.
  #[serde(default)]
  days: BTreeMap<String, Tally>,
}

fn read_store(path: &Path) -> Store {
  std::fs::read_to_string(path)
    .ok()
    .and_then(|text| serde_json::from_str(&text).ok())
    .unwrap_or_default()
}

fn record_in(path: &Path, today: NaiveDate, outcome: Outcome, cost: Option<f64>) -> Result<()> {
  let _guard = lock();
  let mut store = read_store(path);
  store.days.entry(today.format("%Y-%m-%d").to_string()).or_default().add(outcome, cost);
  let oldest = (today - Duration::days(KEEP_DAYS)).format("%Y-%m-%d").to_string();
  store.days.retain(|day, _| *day >= oldest);
  settings::atomic_write(path, &serde_json::to_string_pretty(&store)?)
}

/// The last `days` local days, today included.
fn summary_in(path: &Path, today: NaiveDate, days: i64) -> Tally {
  let _guard = lock();
  let first = (today - Duration::days(days - 1)).format("%Y-%m-%d").to_string();
  let mut total = Tally::default();
  for (_, tally) in read_store(path).days.range(first..) {
    total.merge(tally);
  }
  total
}

pub fn record(outcome: Outcome, cost: Option<f64>) {
  let result = settings::app_data_dir()
    .and_then(|dir| record_in(&dir.join(FILE_NAME), Local::now().date_naive(), outcome, cost));
  if let Err(error) = result {
    log::warn!("polish stats: could not record: {error:#}");
  }
}

pub fn summary(days: i64) -> Tally {
  match settings::app_data_dir() {
    Ok(dir) => summary_in(&dir.join(FILE_NAME), Local::now().date_naive(), days),
    Err(_) => Tally::default(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use tempfile::TempDir;

  fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
  }

  #[test]
  fn tallies_outcomes_and_charges_per_day() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join(FILE_NAME);
    let today = day("2026-11-28");
    record_in(&path, today, Outcome::Changed, Some(0.00012)).unwrap();
    record_in(&path, today, Outcome::Unchanged, Some(0.00008)).unwrap();
    record_in(&path, today, Outcome::Rejected, Some(0.0001)).unwrap();
    record_in(&path, today, Outcome::Skipped, None).unwrap();
    record_in(&path, today, Outcome::Failed, None).unwrap();
    record_in(&path, today, Outcome::TimedOut, Some(f64::NAN)).unwrap();
    let tally = summary_in(&path, today, 7);
    assert_eq!((tally.sent, tally.changed, tally.skipped, tally.failed, tally.timed_out), (5, 1, 1, 1, 1));
    assert!((tally.cost - 0.0003).abs() < 1e-12);
  }

  #[test]
  fn summary_covers_the_window_and_old_days_are_dropped() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join(FILE_NAME);
    record_in(&path, day("2026-08-01"), Outcome::Changed, Some(1.0)).unwrap();
    record_in(&path, day("2026-11-21"), Outcome::Changed, Some(0.5)).unwrap();
    record_in(&path, day("2026-11-22"), Outcome::Changed, Some(0.25)).unwrap();
    record_in(&path, day("2026-11-28"), Outcome::Changed, Some(0.125)).unwrap();
    let week = summary_in(&path, day("2026-11-28"), 7);
    assert_eq!(week.changed, 2);
    assert!((week.cost - 0.375).abs() < 1e-12);
    assert!(!read_store(&path).days.contains_key("2026-08-01"));
  }
}

//! Anonymous usage statistics (PRIVACY.md is the public description).
//!
//! Counts are kept per local calendar day in `usage-stats.json` and sent to
//! PostHog as one `daily_usage` event per finished day, one `app_active`
//! event on each day the app runs (sent that day), plus a handful of
//! one-off onboarding events. Only counts and fixed labels ever enter this
//! file: never transcript text, audio, dictionary entries, paths or API keys.
//! Every row also carries the computer's time zone name, a rough hint about
//! where TypeAloud is used (IP geolocation stays off).
//!
//! Only official builds with a compiled-in PostHog key send anything, and only
//! after the user has passed the onboarding privacy page (or finished
//! onboarding). Turning the setting off deletes the file, install ID included.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::download_diag::{self, DownloadError, DownloadTrace};
use crate::settings::{self, AppConfig};

pub const USAGE_FILE_NAME: &str = "usage-stats.json";
const POSTHOG_HOST: &str = "https://eu.i.posthog.com";
const POSTHOG_KEY: Option<&str> = option_env!("TYPEALOUD_POSTHOG_KEY");
/// Days that could not be sent (offline, endpoint down) are kept this long.
const MAX_UNSENT_DAYS: usize = 30;
const MAX_QUEUED_EVENTS: usize = 50;
const STARTUP_SEND_DELAY: Duration = Duration::from_secs(60);
const SEND_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SEND_TIMEOUT: Duration = Duration::from_secs(20);

const ONBOARDING_STEPS: &[&str] =
  &["welcome", "privacy", "engine", "polish", "microphone", "accessibility", "shortcut", "practice"];
/// Reaching any of these means the privacy page, which describes these
/// statistics and carries their switch, has been shown.
const STEPS_BEFORE_DISCLOSURE: &[&str] = &["welcome", "privacy"];

/// The results of first-time setup. They go out as they happen: someone who
/// quits within the hour and never comes back would otherwise look stuck.
/// The start of a download counts too, or quitting halfway through would leave
/// no trace. Passing the privacy page also wakes the loop
/// (`apply_onboarding_step`): what was queued before it could not go out yet.
const SEND_NOW_EVENTS: &[&str] =
  &["model_download_started", "model_download", "first_dictation", "first_success", "onboarding_completed"];

static USAGE_LOCK: Mutex<()> = Mutex::new(());

/// Wakes the one upload loop early. Nothing else may call `send_pending`: two
/// uploads at once would send rows twice and drop events that were not sent.
static SEND_NOW: Notify = Notify::const_new();

fn usage_lock() -> MutexGuard<'static, ()> {
  USAGE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageStore {
  #[serde(default)]
  install_id: String,
  #[serde(default)]
  disclosure_seen: bool,
  #[serde(default)]
  first_dictation_recorded: bool,
  /// The version whose `setup_baseline` was queued; one per install and version.
  #[serde(default)]
  baseline_version: String,
  /// The version whose `first_success` was queued; one per install and version.
  #[serde(default)]
  first_success_version: String,
  /// The local date whose `app_active` was queued; one per install and day.
  #[serde(default)]
  active_event_date: String,
  #[serde(default)]
  onboarding_steps: Vec<String>,
  /// Keyed by local date, `YYYY-MM-DD`.
  #[serde(default)]
  days: BTreeMap<String, DayUsage>,
  #[serde(default)]
  events: Vec<QueuedEvent>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DayUsage {
  #[serde(default)]
  dictations: u32,
  #[serde(default)]
  failures: u32,
  #[serde(default)]
  inserted_chars: u64,
  #[serde(default)]
  engine: String,
  #[serde(default)]
  app_version: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct QueuedEvent {
  event: String,
  timestamp: String,
  properties: Map<String, Value>,
}

fn usage_path() -> Result<PathBuf> {
  Ok(settings::app_data_dir()?.join(USAGE_FILE_NAME))
}

fn read_store(path: &Path) -> UsageStore {
  let Ok(text) = std::fs::read_to_string(path) else {
    return UsageStore::default();
  };
  serde_json::from_str(&text).unwrap_or_default()
}

fn write_store(path: &Path, store: &UsageStore) -> Result<()> {
  settings::atomic_write(path, &serde_json::to_string_pretty(store)?)
}

fn new_install_id() -> String {
  uuid::Uuid::new_v4().to_string()
}

fn engine_label(config: &AppConfig) -> String {
  format!("{}/{}", config.provider, config.model)
}

fn app_version() -> &'static str {
  env!("CARGO_PKG_VERSION")
}

fn today() -> NaiveDate {
  Local::now().date_naive()
}

/// Apply `change` to the store when statistics are enabled. Stats are
/// best-effort: a failure is logged and never reaches the dictation path.
fn update(change: impl FnOnce(&mut UsageStore, &AppConfig)) {
  let result = usage_path().and_then(|path| {
    // Read the setting under the lock: turning statistics off saves the
    // config first and then deletes the file under this lock, so a write
    // that waited here sees the new setting instead of recreating the file.
    let _guard = usage_lock();
    let config = settings::read_config()?;
    update_if_enabled(&path, &config, change)
  });
  if let Err(error) = result {
    log::warn!("usage: could not update stats: {error:#}");
  }
}

/// With statistics off nothing is recorded, not even locally.
fn update_if_enabled(
  path: &Path,
  config: &AppConfig,
  change: impl FnOnce(&mut UsageStore, &AppConfig),
) -> Result<()> {
  if !config.usage_stats {
    return Ok(());
  }
  update_at(path, config, change)
}

fn update_at(
  path: &Path,
  config: &AppConfig,
  change: impl FnOnce(&mut UsageStore, &AppConfig),
) -> Result<()> {
  let mut store = read_store(path);
  if store.install_id.is_empty() {
    store.install_id = new_install_id();
  }
  change(&mut store, config);
  prune(&mut store);
  write_store(path, &store)
}

fn prune(store: &mut UsageStore) {
  while store.days.len() > MAX_UNSENT_DAYS {
    let oldest = store.days.keys().next().cloned().unwrap();
    store.days.remove(&oldest);
  }
  let excess = store.events.len().saturating_sub(MAX_QUEUED_EVENTS);
  store.events.drain(..excess);
}

fn day_entry<'a>(store: &'a mut UsageStore, date: NaiveDate, config: &AppConfig) -> &'a mut DayUsage {
  let day = store.days.entry(date.to_string()).or_default();
  day.engine = engine_label(config);
  day.app_version = app_version().into();
  day
}

fn queue_event(store: &mut UsageStore, event: &str, properties: Value) {
  let properties = match properties {
    Value::Object(map) => map,
    _ => Map::new(),
  };
  // The version that queued it: an event can wait for the next upload, which
  // may come from a newer version.
  let mut properties = properties;
  properties.entry("app_version").or_insert_with(|| json!(app_version()));
  store.events.push(QueuedEvent {
    event: event.into(),
    timestamp: Utc::now().to_rfc3339(),
    properties,
  });
  // The store is not on disk yet, but the caller holds the usage lock until it
  // is, and the upload waits for that lock.
  if SEND_NOW_EVENTS.contains(&event) {
    SEND_NOW.notify_one();
  }
}

/// The app ran today, whether or not anything was dictated.
pub fn record_active_day() {
  update(|store, config| apply_active_day(store, config, today()));
}

/// Besides the day's counts, queue one `app_active` per day. It goes out on
/// this tick, so a day is counted as active without waiting for its
/// `daily_usage` row, which is only sent once the app runs on a later day.
fn apply_active_day(store: &mut UsageStore, config: &AppConfig, date: NaiveDate) {
  day_entry(store, date, config);
  let date_text = date.to_string();
  if store.active_event_date != date_text {
    store.active_event_date = date_text.clone();
    queue_event(store, "app_active", json!({ "date": date_text }));
  }
}

/// One finished hotkey session: the recording reached a final result or failed.
pub fn record_dictation(succeeded: bool) {
  update(|store, config| apply_dictation(store, config, today(), succeeded));
}

fn apply_dictation(store: &mut UsageStore, config: &AppConfig, date: NaiveDate, succeeded: bool) {
  let day = day_entry(store, date, config);
  if succeeded {
    day.dictations += 1;
  } else {
    day.failures += 1;
  }
  apply_first_dictation(store, config, if succeeded { "ok" } else { "error" });
  // The first session that worked on this version, so a setup whose first try
  // failed still shows when it started working.
  if succeeded && store.first_success_version != app_version() {
    store.first_success_version = app_version().into();
    queue_event(store, "first_success", json!({ "engine": engine_label(config) }));
  }
}

/// The very first session, whatever its result.
fn apply_first_dictation(store: &mut UsageStore, config: &AppConfig, result: &str) {
  if !store.first_dictation_recorded {
    store.first_dictation_recorded = true;
    queue_event(store, "first_dictation", json!({ "result": result, "engine": engine_label(config) }));
  }
}

/// A session that ended without text: a muted microphone, silence, or an
/// accidental press. Neither a dictation nor a failure in the day's counts,
/// and never a first success.
pub fn record_empty_dictation() {
  update(|store, config| apply_first_dictation(store, config, "empty"));
}

/// Characters typed into another app by a successful insertion.
pub fn record_inserted_chars(count: usize) {
  update(|store, config| {
    day_entry(store, today(), config).inserted_chars += count as u64;
  });
}

/// The onboarding wizard showed `step`. Each step is recorded once per install.
pub fn record_onboarding_step(step: &str) -> Result<(), String> {
  if !ONBOARDING_STEPS.contains(&step) {
    return Err(format!("unknown onboarding step: {step}"));
  }
  // Help replays the wizard on finished installs; those views are not onboarding.
  update(|store, config| {
    if !config.onboarding_completed {
      apply_onboarding_step(store, step);
    }
  });
  Ok(())
}

fn mark_disclosure(store: &mut UsageStore, step: &str) {
  if !store.disclosure_seen && !STEPS_BEFORE_DISCLOSURE.contains(&step) {
    store.disclosure_seen = true;
    SEND_NOW.notify_one();
  }
}

fn apply_onboarding_step(store: &mut UsageStore, step: &str) {
  mark_disclosure(store, step);
  if store.onboarding_steps.iter().any(|seen| seen == step) {
    return;
  }
  store.onboarding_steps.push(step.into());
  queue_event(store, "onboarding_step", json!({ "step": step }));
}

pub fn record_onboarding_completed() {
  update(|store, _| queue_event(store, "onboarding_completed", json!({})));
}

/// Records the version that last ran, kept whether or not statistics are on:
/// it is how a later launch tells an upgrade from a fresh install.
const LAST_RUN_VERSION_FILE: &str = "last-run-version";

/// How the app came to be running this version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallContext {
  /// Nothing of an earlier install was on disk.
  Fresh,
  /// An earlier version ran here. `from` is unknown for installs that last ran
  /// a version from before the version record existed.
  Upgrade { from: Option<String> },
  /// No version record and no settings, but other data was left behind
  /// (partly cleared app data, say): neither fresh nor upgrade can be claimed.
  Unknown,
}

impl InstallContext {
  fn label(&self) -> &'static str {
    match self {
      Self::Fresh => "fresh",
      Self::Upgrade { .. } => "upgrade",
      Self::Unknown => "unknown",
    }
  }
}

/// What was on disk before this launch wrote anything.
#[derive(Debug, Clone, Default)]
pub struct LaunchSnapshot {
  previous_version: Option<String>,
  config_existed: bool,
  other_data_existed: bool,
}

/// Take this at the very start of setup, before anything creates settings,
/// History or model files.
pub fn snapshot_launch() -> Option<LaunchSnapshot> {
  let dir = match settings::app_data_dir() {
    Ok(dir) => dir,
    Err(error) => {
      eprintln!("usage: no data directory for the launch snapshot: {error:#}");
      return None;
    }
  };
  let previous_version = std::fs::read_to_string(dir.join(LAST_RUN_VERSION_FILE))
    .ok()
    .map(|text| text.trim().to_owned())
    .filter(|text| is_version(text));
  let models = [
    crate::local_asr::QWEN_MODEL_ID,
    crate::local_asr::QWEN_LARGE_MODEL_ID,
    crate::local_asr::NEMOTRON_MODEL_ID,
  ];
  let other_data_existed = dir.join(settings::HISTORY_FILE_NAME).exists()
    || dir.join(USAGE_FILE_NAME).exists()
    || models.iter().any(|model| crate::local_asr::earlier_download_on_disk(model));
  Some(LaunchSnapshot {
    previous_version,
    config_existed: dir.join(settings::CONFIG_FILE_NAME).exists(),
    other_data_existed,
  })
}

/// Only a plain version number is ever reported back from the record file.
fn is_version(text: &str) -> bool {
  !text.is_empty() && text.len() <= 20 && text.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.')
}

/// `None` when this version already ran here: only its first launch has a
/// baseline, so restarts and late opt-ins never make one up.
fn launch_context(snapshot: &LaunchSnapshot, current: &str) -> Option<InstallContext> {
  match snapshot.previous_version.as_deref() {
    Some(previous) if previous == current => None,
    Some(previous) => Some(InstallContext::Upgrade { from: Some(previous.to_owned()) }),
    None if snapshot.config_existed => Some(InstallContext::Upgrade { from: None }),
    None if snapshot.other_data_existed => Some(InstallContext::Unknown),
    None => Some(InstallContext::Fresh),
  }
}

/// Whether the selected engine can dictate right now, by the same check that
/// drives Settings and Home (`engineBlocker`).
fn model_state(engine_blocker: &str) -> &'static str {
  match engine_blocker {
    "" => "ready",
    "local-model-missing" => "needs_download",
    "api-key-missing" => "needs_key",
    _ => "unknown",
  }
}

/// Once per version, at startup and before any download can start: record the
/// version for the next launch and, with statistics on, queue `setup_baseline`.
pub fn record_launch(snapshot: Option<LaunchSnapshot>) {
  let Some(snapshot) = snapshot else { return };
  let current = app_version();
  let context = launch_context(&snapshot, current);
  let marker = settings::app_data_dir().and_then(|dir| settings::atomic_write(&dir.join(LAST_RUN_VERSION_FILE), current));
  if let Err(error) = marker {
    log::warn!("usage: could not record the running version: {error:#}");
  }
  let Some(context) = context else { return };
  update(|store, config| {
    let blocker = settings::SettingsPayload::from_config(config).engine_blocker;
    apply_setup_baseline(store, config, &context, model_state(blocker));
  });
}

fn apply_setup_baseline(store: &mut UsageStore, config: &AppConfig, context: &InstallContext, model_state: &str) {
  if store.baseline_version == app_version() {
    return;
  }
  store.baseline_version = app_version().into();
  let mut properties = json!({
    "install_context": context.label(),
    "model_state": model_state,
    "engine": engine_label(config),
  });
  if let InstallContext::Upgrade { from: Some(previous) } = context {
    properties["previous_version"] = json!(previous);
  }
  queue_event(store, "setup_baseline", properties);
}

/// A user-started download begins. Paired with the terminal `model_download`,
/// it shows attempts that never reported a result (the app quit or crashed
/// mid-download). A mirror switch inside the attempt is not a new start.
pub fn record_model_download_started(model: &str, trigger: download_diag::Trigger) {
  update(|store, _| apply_model_download_started(store, model, trigger));
}

fn apply_model_download_started(store: &mut UsageStore, model: &str, trigger: download_diag::Trigger) {
  queue_event(store, "model_download_started", json!({ "model": model, "trigger": trigger.label() }));
}

/// One event per download attempt, whatever its outcome. The diagnostic
/// fields are fixed labels and numbers (download_diag.rs); the readable error
/// stays in the Settings message and the local log.
pub fn record_model_download(model: &str, result: &Result<(), DownloadError>, trace: &DownloadTrace) {
  update(|store, _| apply_model_download(store, model, result, trace));
}

fn apply_model_download(
  store: &mut UsageStore,
  model: &str,
  result: &Result<(), DownloadError>,
  trace: &DownloadTrace,
) {
  let mut properties = download_diag::event_properties(result, trace);
  properties.insert("model".into(), json!(model));
  queue_event(store, "model_download", Value::Object(properties));
}

/// One auto-update run that downloaded an update, failed, or needed a backup
/// source; plain "nothing new" checks are not reported. The properties are
/// fixed labels, a version and HTTP status codes built by updater.rs; never a
/// URL, host or error text.
pub fn record_app_update(properties: Map<String, Value>) {
  update(|store, _| queue_event(store, "app_update", Value::Object(properties)));
}

/// Called when the user turns statistics off: nothing unsent survives, and a
/// later opt-in starts with a new install ID.
pub fn delete_local_data() {
  let _guard = usage_lock();
  match usage_path() {
    Ok(path) => match std::fs::remove_file(&path) {
      Ok(()) => log::info!("usage: statistics turned off, local data deleted"),
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
      Err(error) => log::warn!("usage: could not delete local data: {error}"),
    },
    Err(error) => log::warn!("usage: could not resolve data path: {error:#}"),
  }
}

/// The time zone as sent: an IANA name such as `Asia/Shanghai`, or `unknown`.
/// On Linux it can come from a hand-edited file, so anything that doesn't look
/// like a zone name (a path, free text) is not passed on. Windows can report
/// `Asia/Shanghai` for Hong Kong too.
fn time_zone_label(zone: Option<String>) -> String {
  zone
    .filter(|name| {
      name.len() <= 64
        && name.starts_with(|first: char| first.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
    })
    .unwrap_or_else(|| "unknown".into())
}

fn common_properties() -> Map<String, Value> {
  let mut properties = Map::new();
  properties.insert("app_version".into(), json!(app_version()));
  properties.insert("os".into(), json!(std::env::consts::OS));
  properties.insert(
    "os_version".into(),
    json!(sysinfo::System::os_version().unwrap_or_default()),
  );
  properties.insert("arch".into(), json!(std::env::consts::ARCH));
  properties.insert("time_zone".into(), json!(time_zone_label(iana_time_zone::get_timezone().ok())));
  // No person profiles and no IP geolocation: events stay anonymous rows.
  properties.insert("$process_person_profile".into(), json!(false));
  properties.insert("$geoip_disable".into(), json!(true));
  properties
}

fn day_timestamp(date: NaiveDate) -> String {
  let noon = date.and_hms_opt(12, 0, 0).unwrap();
  Local
    .from_local_datetime(&noon)
    .earliest()
    .map(|time| time.to_rfc3339())
    .unwrap_or_else(|| Utc.from_utc_datetime(&noon).to_rfc3339())
}

/// What is sent next: every finished day and every queued event. With
/// `include_today`, today's running count is added so Settings can show it.
fn build_batch(store: &UsageStore, today: NaiveDate, include_today: bool) -> (Vec<Value>, Vec<String>, usize) {
  let common = common_properties();
  let mut batch = Vec::new();
  let mut sent_days = Vec::new();
  for (date_text, day) in &store.days {
    let Ok(date) = NaiveDate::parse_from_str(date_text, "%Y-%m-%d") else {
      continue;
    };
    let finished = date < today;
    if !finished && !(include_today && date == today) {
      continue;
    }
    let mut properties = common.clone();
    properties.insert("date".into(), json!(date_text));
    properties.insert("dictations".into(), json!(day.dictations));
    properties.insert("failures".into(), json!(day.failures));
    properties.insert("inserted_chars".into(), json!(day.inserted_chars));
    properties.insert("engine".into(), json!(day.engine));
    // The version that ran that day, not the one sending it.
    properties.insert("app_version".into(), json!(day.app_version));
    batch.push(json!({
      "event": "daily_usage",
      "distinct_id": store.install_id,
      "timestamp": day_timestamp(date),
      "properties": properties,
    }));
    if finished {
      sent_days.push(date_text.clone());
    }
  }
  for event in &store.events {
    let mut properties = common.clone();
    properties.extend(event.properties.clone());
    batch.push(json!({
      "event": event.event,
      "distinct_id": store.install_id,
      "timestamp": event.timestamp,
      "properties": properties,
    }));
  }
  (batch, sent_days, store.events.len())
}

/// Settings' "view what is sent": the exact rows of the next upload, with
/// today's running count included. The PostHog key is left out.
pub fn preview() -> Value {
  let enabled = settings::read_config().map(|config| config.usage_stats).unwrap_or(false);
  let store = usage_path()
    .map(|path| {
      let _guard = usage_lock();
      read_store(&path)
    })
    .unwrap_or_default();
  let (batch, _, _) = build_batch(&store, today(), true);
  json!({
    "enabled": enabled,
    "endpoint": format!("{POSTHOG_HOST}/batch/"),
    "batch": batch,
  })
}

fn sending_configured() -> Option<&'static str> {
  if env!("TYPEALOUD_BUILD_CHANNEL") != "official" {
    return None;
  }
  POSTHOG_KEY.filter(|key| !key.trim().is_empty())
}

async fn send_pending() -> Result<()> {
  let Some(key) = sending_configured() else {
    return Ok(());
  };
  let path = usage_path()?;
  let (batch, sent_days, sent_events) = {
    // The setting is read under the lock, like `update`. A batch already on
    // its way when statistics are turned off still goes out: it was built
    // while they were on.
    let _guard = usage_lock();
    let config = settings::read_config()?;
    if !config.usage_stats {
      return Ok(());
    }
    let store = read_store(&path);
    if store.install_id.is_empty() || !(config.onboarding_completed || store.disclosure_seen) {
      return Ok(());
    }
    build_batch(&store, today(), false)
  };
  if batch.is_empty() {
    return Ok(());
  }

  let response = crate::http::client()
    .post(format!("{POSTHOG_HOST}/batch/"))
    .timeout(SEND_TIMEOUT)
    .json(&json!({ "api_key": key, "batch": batch }))
    .send()
    .await
    .context("usage upload failed")?;
  if !response.status().is_success() {
    anyhow::bail!("usage upload returned {}", response.status());
  }

  // Remove exactly what was sent. Events queued meanwhile sit after them, and
  // a finished day is never written again. The setting may have been turned
  // off during the upload; then the file is already gone and stays gone.
  let _guard = usage_lock();
  if !settings::read_config().map(|config| config.usage_stats).unwrap_or(false) {
    return Ok(());
  }
  let mut store = read_store(&path);
  for date in &sent_days {
    store.days.remove(date);
  }
  let sent_events = sent_events.min(store.events.len());
  store.events.drain(..sent_events);
  write_store(&path, &store)?;
  log::info!("usage: sent {} rows", batch.len());
  Ok(())
}

/// Wait for the scheduled time or an earlier wake-up. True when the time came.
/// A wake-up during an upload is kept, so the next wait returns at once.
async fn wait_for_tick(tick: Instant, send_now: &Notify) -> bool {
  tokio::time::timeout_at(tick, send_now.notified()).await.is_err()
}

/// Mark today active a minute after startup and then hourly, and upload
/// whatever is due. The events in `SEND_NOW_EVENTS` start an upload right away
/// without moving that schedule; one that fails is retried at the next upload.
pub fn spawn_periodic_sends() {
  tauri::async_runtime::spawn(async {
    let mut tick = Instant::now() + STARTUP_SEND_DELAY;
    loop {
      if wait_for_tick(tick, &SEND_NOW).await {
        record_active_day();
        tick = Instant::now() + SEND_INTERVAL;
      }
      if let Err(error) = send_pending().await {
        log::warn!("usage: {error:#}");
      }
    }
  });
}

/// Queues one attempt's event in a usage file at `path`, as the app does, and
/// returns everything that would be sent next.
#[cfg(test)]
pub(crate) fn queue_download_for_test(
  path: &Path,
  usage_stats: bool,
  model: &str,
  result: &Result<(), DownloadError>,
  trace: &DownloadTrace,
) -> Vec<Value> {
  let config = AppConfig { usage_stats, ..AppConfig::default() };
  update_if_enabled(path, &config, |store, _| apply_model_download(store, model, result, trace)).unwrap();
  if !path.exists() {
    return Vec::new();
  }
  build_batch(&read_store(path), today(), false).0
}

#[cfg(test)]
mod tests {
  use super::*;

  fn config() -> AppConfig {
    let mut config = AppConfig::default();
    config.provider = "local".into();
    config.model = "qwen3-asr-0.6b-q8_0".into();
    config
  }

  fn date(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
  }

  #[test]
  fn counts_land_on_their_day_and_only_finished_days_are_sent() {
    let config = config();
    let mut store = UsageStore { install_id: "id".into(), ..Default::default() };
    apply_dictation(&mut store, &config, date("2026-09-28"), true);
    apply_dictation(&mut store, &config, date("2026-09-28"), false);
    apply_dictation(&mut store, &config, date("2026-09-29"), true);

    let (batch, sent_days, _) = build_batch(&store, date("2026-09-29"), false);
    let daily: Vec<_> = batch.iter().filter(|row| row["event"] == "daily_usage").collect();
    assert_eq!(daily.len(), 1);
    assert_eq!(daily[0]["properties"]["date"], "2026-09-28");
    assert_eq!(daily[0]["properties"]["dictations"], 1);
    assert_eq!(daily[0]["properties"]["failures"], 1);
    assert_eq!(daily[0]["properties"]["engine"], "local/qwen3-asr-0.6b-q8_0");
    assert_eq!(sent_days, vec!["2026-09-28".to_string()]);

    let (preview, sent_with_today, _) = build_batch(&store, date("2026-09-29"), true);
    assert_eq!(preview.iter().filter(|row| row["event"] == "daily_usage").count(), 2);
    // Today shows in the preview but is never marked as sent.
    assert_eq!(sent_with_today, vec!["2026-09-28".to_string()]);
  }

  #[test]
  fn each_active_day_is_reported_the_same_day_once() {
    let config = config();
    let mut store = UsageStore { install_id: "id".into(), ..Default::default() };
    apply_active_day(&mut store, &config, date("2026-09-28"));
    apply_active_day(&mut store, &config, date("2026-09-28"));
    apply_active_day(&mut store, &config, date("2026-09-29"));
    let active: Vec<_> = store.events.iter().filter(|event| event.event == "app_active").collect();
    assert_eq!(active.len(), 2);
    assert_eq!(active[0].properties["date"], "2026-09-28");
    assert_eq!(active[1].properties["date"], "2026-09-29");

    // Unlike `daily_usage`, today's `app_active` is in the next upload.
    let (batch, _, _) = build_batch(&store, date("2026-09-29"), false);
    let rows: Vec<_> = batch.iter().filter(|row| row["event"] == "app_active").collect();
    assert_eq!(rows.len(), 2);
    let mut keys: Vec<_> = rows[1]["properties"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
      keys,
      ["$geoip_disable", "$process_person_profile", "app_version", "arch", "date", "os", "os_version", "time_zone"]
    );
  }

  #[tokio::test]
  async fn a_wake_up_starts_an_upload_before_the_scheduled_time() {
    let send_now = Notify::new();
    let later = Instant::now() + Duration::from_secs(60 * 60);
    // Signalled while an upload was running: not lost, and several are one.
    send_now.notify_one();
    send_now.notify_one();
    assert!(!wait_for_tick(later, &send_now).await);
    assert!(wait_for_tick(Instant::now() + Duration::from_millis(20), &send_now).await);
  }

  #[tokio::test]
  async fn setup_results_wake_the_upload_loop() {
    // Other tests may signal the shared notifier too, so this only checks that
    // each event does wake it, never that something else does not.
    for event in ["model_download_started", "model_download", "first_dictation", "first_success", "onboarding_completed"] {
      queue_event(&mut UsageStore::default(), event, json!({}));
      let wait = Instant::now() + Duration::from_secs(5);
      assert!(!wait_for_tick(wait, &SEND_NOW).await, "{event}");
    }
    assert!(!SEND_NOW_EVENTS.contains(&"onboarding_step"));
    assert!(!SEND_NOW_EVENTS.contains(&"app_active"));
  }

  #[tokio::test]
  async fn passing_the_privacy_page_wakes_the_upload_loop() {
    mark_disclosure(&mut UsageStore::default(), "engine");
    assert!(!wait_for_tick(Instant::now() + Duration::from_secs(5), &SEND_NOW).await);
  }

  #[test]
  fn a_silent_first_recording_is_not_a_success() {
    let config = config();
    let mut store = UsageStore::default();
    apply_first_dictation(&mut store, &config, "empty");
    assert!(store.days.is_empty());
    assert_eq!(store.events.len(), 1);
    assert_eq!(store.events[0].event, "first_dictation");
    assert_eq!(store.events[0].properties["result"], "empty");
    apply_dictation(&mut store, &config, date("2026-12-31"), true);
    let names: Vec<_> = store.events.iter().map(|event| event.event.as_str()).collect();
    assert_eq!(names, ["first_dictation", "first_success"]);
  }

  #[test]
  fn first_dictation_is_queued_once() {
    let config = config();
    let mut store = UsageStore::default();
    apply_dictation(&mut store, &config, date("2026-09-29"), false);
    apply_dictation(&mut store, &config, date("2026-09-29"), true);
    let firsts: Vec<_> = store.events.iter().filter(|event| event.event == "first_dictation").collect();
    assert_eq!(firsts.len(), 1);
    assert_eq!(firsts[0].properties["result"], "error");
  }

  #[test]
  fn onboarding_steps_dedupe_and_mark_disclosure_after_the_privacy_page() {
    let mut store = UsageStore::default();
    apply_onboarding_step(&mut store, "welcome");
    apply_onboarding_step(&mut store, "privacy");
    assert!(!store.disclosure_seen);
    apply_onboarding_step(&mut store, "engine");
    apply_onboarding_step(&mut store, "engine");
    assert!(store.disclosure_seen);
    assert_eq!(store.events.len(), 3);
    assert!(record_onboarding_step("private text").is_err());
  }

  #[test]
  fn rows_carry_only_counts_and_fixed_labels() {
    let config = config();
    let mut store = UsageStore { install_id: "id".into(), ..Default::default() };
    apply_dictation(&mut store, &config, date("2026-09-28"), true);
    let (batch, _, _) = build_batch(&store, date("2026-09-29"), false);
    let mut keys: Vec<_> = batch[0]["properties"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
      keys,
      [
        "$geoip_disable", "$process_person_profile", "app_version", "arch", "date", "dictations",
        "engine", "failures", "inserted_chars", "os", "os_version", "time_zone",
      ]
    );
  }

  #[test]
  fn only_a_time_zone_name_is_sent_as_the_time_zone() {
    for zone in ["Asia/Shanghai", "America/Argentina/Buenos_Aires", "Etc/GMT+8", "America/Port-au-Prince", "UTC"] {
      assert_eq!(time_zone_label(Some(zone.into())), zone);
    }
    for other in ["", "/home/someone/zone", "my own zone", "C:\\zone"] {
      assert_eq!(time_zone_label(Some(other.into())), "unknown", "{other}");
    }
    assert_eq!(time_zone_label(Some("A".repeat(65))), "unknown");
    assert_eq!(time_zone_label(None), "unknown");
  }

  #[test]
  fn unsent_backlog_is_capped() {
    let config = config();
    let mut store = UsageStore::default();
    let start = date("2026-01-01");
    for offset in 0..40 {
      apply_dictation(&mut store, &config, start + chrono::Days::new(offset), true);
    }
    for _ in 0..60 {
      queue_event(&mut store, "onboarding_completed", json!({}));
    }
    prune(&mut store);
    assert_eq!(store.days.len(), MAX_UNSENT_DAYS);
    assert_eq!(store.days.keys().next().unwrap(), "2026-01-11");
    assert_eq!(store.events.len(), MAX_QUEUED_EVENTS);
  }

  #[test]
  fn each_download_attempt_queues_exactly_one_terminal_event() {
    use crate::download_diag::{ErrorKind, Failure, Stage};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    let trace = DownloadTrace::new(100);
    trace.switched_source();
    let ok: Result<(), DownloadError> = Ok(());
    update_if_enabled(&path, &config, |store, _| apply_model_download(store, "qwen3-asr-0.6b-q8_0", &ok, &trace)).unwrap();
    let failed: Result<(), DownloadError> =
      Err(Failure::new(Stage::Extract, ErrorKind::ExecutableMissing, "C:\\Users\\x\\bin missing").into());
    update_if_enabled(&path, &config, |store, _| apply_model_download(store, "nemotron", &failed, &trace)).unwrap();
    let store = read_store(&path);
    assert_eq!(store.events.len(), 2, "one event per attempt");
    assert_eq!(store.events[0].properties["result"], "ok");
    assert_eq!(store.events[0].properties["mirror_switched"], true, "a fallback success stays ok");
    assert_eq!(store.events[1].properties["result"], "error");
    assert_eq!(store.events[1].properties["stage"], "extract");
    assert_eq!(store.events[1].properties["error_kind"], "executable_missing");
    let (batch, _, _) = build_batch(&store, date("2026-09-29"), false);
    let text = serde_json::to_string(&batch).unwrap();
    assert!(!text.contains("Users") && !text.contains("bin missing"), "the readable error stays local: {text}");
  }

  #[test]
  fn nothing_is_recorded_while_statistics_are_off() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let mut config = config();
    config.usage_stats = false;
    let trace = DownloadTrace::new(100);
    update_if_enabled(&path, &config, |store, _| {
      apply_model_download(store, "qwen3-asr-0.6b-q8_0", &Err(DownloadError::Cancelled), &trace)
    })
    .unwrap();
    assert!(!path.exists());
  }

  fn snapshot(previous: Option<&str>, config_existed: bool, other_data_existed: bool) -> LaunchSnapshot {
    LaunchSnapshot { previous_version: previous.map(str::to_owned), config_existed, other_data_existed }
  }

  /// What `record_launch` queues, against a usage file at `path`.
  fn launch(path: &Path, config: &AppConfig, snapshot: &LaunchSnapshot, model_state: &str) {
    if let Some(context) = launch_context(snapshot, app_version()) {
      update_if_enabled(path, config, |store, config| apply_setup_baseline(store, config, &context, model_state)).unwrap();
    }
  }

  fn dictate(path: &Path, config: &AppConfig, succeeded: bool) {
    update_if_enabled(path, config, |store, config| apply_dictation(store, config, date("2026-12-11"), succeeded)).unwrap();
  }

  fn download(path: &Path, config: &AppConfig, result: Result<(), DownloadError>) {
    let trace = DownloadTrace::new(100);
    update_if_enabled(path, config, |store, _| {
      apply_model_download_started(store, "qwen3-asr-0.6b-q8_0", download_diag::Trigger::Unknown);
      apply_model_download(store, "qwen3-asr-0.6b-q8_0", &result, &trace);
    })
    .unwrap();
  }

  fn queued(path: &Path) -> Vec<(String, Map<String, Value>)> {
    read_store(path).events.into_iter().map(|event| (event.event, event.properties)).collect()
  }

  fn names(events: &[(String, Map<String, Value>)]) -> Vec<&str> {
    events.iter().map(|(name, _)| name.as_str()).collect()
  }

  #[test]
  fn a_fresh_install_without_a_model_shows_the_whole_setup_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    launch(&path, &config, &snapshot(None, false, false), "needs_download");
    download(&path, &config, Ok(()));
    dictate(&path, &config, true);
    let events = queued(&path);
    assert_eq!(
      names(&events),
      ["setup_baseline", "model_download_started", "model_download", "first_dictation", "first_success"]
    );
    let baseline = &events[0].1;
    assert_eq!(baseline["install_context"], "fresh");
    assert_eq!(baseline["model_state"], "needs_download");
    assert_eq!(baseline["engine"], "local/qwen3-asr-0.6b-q8_0");
    assert!(baseline.get("previous_version").is_none());
    assert_eq!(events[1].1["trigger"], "unknown");
    for (name, properties) in &events {
      assert_eq!(properties["app_version"], app_version(), "{name} carries the version that queued it");
    }
  }

  #[test]
  fn an_upgrade_that_kept_its_model_dictates_without_entering_the_download_funnel() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    launch(&path, &config, &snapshot(Some("1.0.0"), true, true), "ready");
    for _ in 0..3 {
      dictate(&path, &config, true);
    }
    let events = queued(&path);
    assert_eq!(names(&events), ["setup_baseline", "first_dictation", "first_success"]);
    assert_eq!(events[0].1["install_context"], "upgrade");
    assert_eq!(events[0].1["previous_version"], "1.0.0");
    assert_eq!(events[0].1["model_state"], "ready");
  }

  #[test]
  fn an_upgrade_that_still_needs_a_model_is_counted_apart_from_new_installs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    launch(&path, &config, &snapshot(Some("1.0.0"), true, false), "needs_download");
    download(&path, &config, Err(DownloadError::Cancelled));
    let events = queued(&path);
    assert_eq!(names(&events), ["setup_baseline", "model_download_started", "model_download"]);
    assert_eq!(events[0].1["install_context"], "upgrade");
    assert_eq!(events[0].1["model_state"], "needs_download");
    assert_eq!(events[2].1["result"], "cancelled");
  }

  #[test]
  fn a_first_dictation_that_fails_still_reports_the_first_success_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    dictate(&path, &config, false);
    dictate(&path, &config, true);
    dictate(&path, &config, true);
    let events = queued(&path);
    assert_eq!(names(&events), ["first_dictation", "first_success"]);
    assert_eq!(events[0].1["result"], "error");
  }

  #[test]
  fn the_install_context_is_only_claimed_on_evidence() {
    let current = app_version();
    assert_eq!(launch_context(&snapshot(None, false, false), current), Some(InstallContext::Fresh));
    assert_eq!(
      launch_context(&snapshot(None, true, true), current),
      Some(InstallContext::Upgrade { from: None }),
      "settings from a version that predates the version record"
    );
    assert_eq!(
      launch_context(&snapshot(None, false, true), current),
      Some(InstallContext::Unknown),
      "settings gone but History or models left: partly cleared, not new"
    );
    assert_eq!(
      launch_context(&snapshot(Some("1.0.0"), false, false), current),
      Some(InstallContext::Upgrade { from: Some("1.0.0".into()) })
    );
    assert_eq!(launch_context(&snapshot(Some(current), true, true), current), None, "not this version's first launch");
    assert!(is_version("1.0.0"));
    assert!(!is_version("C:\\Users\\x") && !is_version("") && !is_version("1.2.3-beta"));
    assert_eq!(model_state(""), "ready");
    assert_eq!(model_state("local-model-missing"), "needs_download");
    assert_eq!(model_state("api-key-missing"), "needs_key");
    assert_eq!(model_state("provider-invalid"), "unknown");
  }

  #[test]
  fn an_unknown_first_launch_is_reported_as_unknown_and_never_as_new() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    launch(&path, &config(), &snapshot(None, false, true), "needs_download");
    let events = queued(&path);
    assert_eq!(events[0].1["install_context"], "unknown");
  }

  #[test]
  fn statistics_turned_on_after_the_first_launch_make_up_no_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let mut config = config();
    // First launch of this version with statistics off: nothing is kept.
    config.usage_stats = false;
    launch(&path, &config, &snapshot(None, false, false), "needs_download");
    dictate(&path, &config, true);
    assert!(!path.exists());
    // Turned on later; the next launch finds this version already recorded.
    config.usage_stats = true;
    launch(&path, &config, &snapshot(Some(app_version()), true, true), "ready");
    download(&path, &config, Ok(()));
    let events = queued(&path);
    assert_eq!(names(&events), ["model_download_started", "model_download"], "no invented baseline");
  }

  #[test]
  fn restarts_do_not_repeat_the_baseline_or_the_first_success() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    // A launch whose version record could not be written looks like a first
    // launch again; the usage file's own marker still holds it to one.
    launch(&path, &config, &snapshot(Some("1.0.0"), true, true), "ready");
    launch(&path, &config, &snapshot(Some("1.0.0"), true, true), "ready");
    launch(&path, &config, &snapshot(Some(app_version()), true, true), "ready");
    dictate(&path, &config, true);
    dictate(&path, &config, true);
    let events = queued(&path);
    assert_eq!(names(&events), ["setup_baseline", "first_dictation", "first_success"]);
  }

  #[test]
  fn setup_events_carry_only_fixed_labels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    launch(&path, &config, &snapshot(Some("1.0.0"), true, true), "needs_download");
    download(&path, &config, Ok(()));
    dictate(&path, &config, true);
    let allowed: &[(&str, &[&str])] = &[
      ("setup_baseline", &["app_version", "engine", "install_context", "model_state", "previous_version"]),
      ("model_download_started", &["app_version", "model", "trigger"]),
      ("first_success", &["app_version", "engine"]),
    ];
    for (name, properties) in queued(&path) {
      let Some((_, keys)) = allowed.iter().find(|(event, _)| *event == name) else { continue };
      let mut found: Vec<_> = properties.keys().map(String::as_str).collect();
      found.sort();
      assert_eq!(found, *keys, "{name}");
    }
  }

  #[test]
  fn update_at_creates_an_install_id_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(USAGE_FILE_NAME);
    let config = config();
    update_at(&path, &config, |store, config| apply_dictation(store, config, date("2026-09-29"), true)).unwrap();
    let store = read_store(&path);
    assert_eq!(store.install_id.len(), 36);
    assert_eq!(store.days["2026-09-29"].dictations, 1);
  }
}

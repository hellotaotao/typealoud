use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

use crate::state::AppState;
use crate::tray;

/// How long after startup the first automatic check runs.
const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(30);
/// Interval between automatic checks while the app stays running.
const PERIODIC_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Waits after the first, second and third failed check in a row. Later
/// failures wait `PERIODIC_CHECK_INTERVAL`, so a machine that stays offline
/// doesn't keep retrying and reporting.
const FAILED_CHECK_RETRIES: [Duration; 3] =
  [Duration::from_secs(15 * 60), Duration::from_secs(60 * 60), Duration::from_secs(4 * 60 * 60)];
/// How often the background loop looks at the clock. Timers stop while a Mac
/// sleeps, so one long sleep would stretch a day into several; short ones
/// notice an overdue check within this long of waking.
const CLOCK_POLL_INTERVAL: Duration = Duration::from_secs(60);
/// A host that never completes the connection fails after this long instead
/// of waiting for the operating system's own, much longer, connect timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// A host that accepts the connection and then sends nothing for this long
/// fails, so the next source gets its turn. It applies per read, not to the
/// whole request, so a slow but moving package download is never cut off.
/// The plugin has no timeout of its own.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Subfolder under `app_data_dir()` storing a downloaded update across restarts.
const UPDATE_CACHE_DIR: &str = "updates";
const UPDATE_PACKAGE_FILE: &str = "pending.bin";
const UPDATE_META_FILE: &str = "pending.json";
/// Maximum number of automatic startup install attempts before discarding the cache.
const MAX_STARTUP_INSTALL_ATTEMPTS: u32 = 2;

/// Metadata persisted alongside `pending.bin` in `updates/pending.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct CachedUpdateMeta {
  raw_json: Value,
  version: String,
  signature: String,
  install_attempts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CachedState {
  Missing,
  UnreadableOrCorrupt,
  Ready {
    restored_newer: Option<bool>,
    install_attempts: u32,
    metadata_matches: bool,
    package_valid: bool,
  },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscardReason {
  CorruptMetadata,
  RestoreFailed,
  NotNewer,
  TooManyAttempts,
  MetadataMismatch,
  InvalidPackage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheDecision {
  NothingCached,
  Discard(DiscardReason),
  Install,
}

fn decide_cached_update(state: CachedState) -> CacheDecision {
  match state {
    CachedState::Missing => CacheDecision::NothingCached,
    CachedState::UnreadableOrCorrupt => CacheDecision::Discard(DiscardReason::CorruptMetadata),
    CachedState::Ready {
      restored_newer,
      install_attempts,
      metadata_matches,
      package_valid,
    } => match restored_newer {
      None => CacheDecision::Discard(DiscardReason::RestoreFailed),
      Some(false) => CacheDecision::Discard(DiscardReason::NotNewer),
      Some(true) if install_attempts >= MAX_STARTUP_INSTALL_ATTEMPTS => {
        CacheDecision::Discard(DiscardReason::TooManyAttempts)
      }
      Some(true) if !metadata_matches => CacheDecision::Discard(DiscardReason::MetadataMismatch),
      Some(true) if !package_valid => CacheDecision::Discard(DiscardReason::InvalidPackage),
      Some(true) => CacheDecision::Install,
    },
  }
}

enum LoadedMeta {
  Missing,
  Corrupt(String),
  Valid(CachedUpdateMeta),
}

fn update_cache_dir(app: &AppHandle) -> Option<std::path::PathBuf> {
  match app.path().app_data_dir() {
    Ok(dir) => Some(dir.join(UPDATE_CACHE_DIR)),
    Err(error) => {
      log::warn!("updater:app-data-dir-failed error={error}");
      None
    }
  }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
  use std::sync::atomic::{AtomicU64, Ordering};
  static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent)?;
  }
  let file_name = path
    .file_name()
    .and_then(|name| name.to_str())
    .unwrap_or("cache");
  let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
  let tmp_path = path.with_file_name(format!("{file_name}.{}.{seq}.tmp", std::process::id()));
  std::fs::write(&tmp_path, bytes)?;
  if let Err(err) = crate::settings::rename_replacing(&tmp_path, path) {
    let _ = std::fs::remove_file(&tmp_path);
    return Err(err);
  }
  Ok(())
}

fn save_cached_meta(dir: &Path, meta: &CachedUpdateMeta) -> std::io::Result<()> {
  let meta_bytes = serde_json::to_vec_pretty(meta)
    .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
  atomic_write_bytes(&dir.join(UPDATE_META_FILE), &meta_bytes)
}

fn save_cached_update(dir: &Path, meta: &CachedUpdateMeta, bytes: &[u8]) -> std::io::Result<()> {
  // Package first, metadata last so a crash mid-write never leaves fresh metadata
  // pointing at stale bytes without failing verification.
  atomic_write_bytes(&dir.join(UPDATE_PACKAGE_FILE), bytes)?;
  save_cached_meta(dir, meta)?;
  Ok(())
}

fn load_cached_meta(dir: &Path) -> LoadedMeta {
  let path = dir.join(UPDATE_META_FILE);
  let bytes = match std::fs::read(&path) {
    Ok(bytes) => bytes,
    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return LoadedMeta::Missing,
    Err(err) => return LoadedMeta::Corrupt(err.to_string()),
  };
  match serde_json::from_slice::<CachedUpdateMeta>(&bytes) {
    Ok(meta) => LoadedMeta::Valid(meta),
    Err(err) => LoadedMeta::Corrupt(err.to_string()),
  }
}

fn load_cached_package(dir: &Path) -> std::io::Result<Vec<u8>> {
  std::fs::read(dir.join(UPDATE_PACKAGE_FILE))
}

fn delete_cached_update(dir: &Path) {
  for name in [UPDATE_META_FILE, UPDATE_PACKAGE_FILE] {
    let path = dir.join(name);
    if let Err(err) = std::fs::remove_file(&path) {
      if err.kind() != std::io::ErrorKind::NotFound {
        log::warn!("updater:cache-delete-failed file={name} error={err}");
      }
    }
  }
}

/// A fully-downloaded update waiting for the user to restart.
pub struct PendingUpdate {
  pub update: tauri_plugin_updater::Update,
  pub bytes: Vec<u8>,
}

/// Status payload shared with the settings page via the `update-status` event
/// and the `get_update_status` command.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
  /// idle | checking | downloading | ready | upToDate | error | storeManaged
  pub state: String,
  /// Version of the available/downloaded update, when known.
  pub version: Option<String>,
  /// Human-readable error message when state == "error".
  pub message: Option<String>,
}

impl UpdateStatus {
  pub fn new(state: &str, version: Option<String>, message: Option<String>) -> Self {
    Self {
      state: state.into(),
      version,
      message,
    }
  }
}

impl Default for UpdateStatus {
  fn default() -> Self {
    Self::new("idle", None, None)
  }
}

/// Store the new status and broadcast it to the frontend.
fn set_status(app: &AppHandle, status: UpdateStatus) {
  *app.state::<AppState>().update_status.lock().unwrap() = status.clone();
  let _ = app.emit("update-status", status);
}

pub fn current_status(app: &AppHandle) -> UpdateStatus {
  app.state::<AppState>().update_status.lock().unwrap().clone()
}

/// The configured manifest endpoints, with the mainland-China mirror moved to
/// the front on machines in a mainland time zone. The plugin tries endpoints in
/// order and has no ordering of its own; GitHub leads everywhere else. Each
/// manifest points at packages on its own host, and every package is
/// minisign-verified whichever host served it.
fn ordered_endpoints(configured: &[String], prefer_cn: bool) -> Vec<String> {
  let mut ordered = configured.to_vec();
  if prefer_cn {
    // Stable sort keeps the configured order within each group.
    ordered.sort_by_key(|url| !crate::local_asr::is_cn_mirror(url));
  }
  ordered
}

/// The manifest endpoints from `tauri.conf.json`, in the order to try them.
fn manifest_endpoints(app: &AppHandle, prefer_cn: bool) -> Vec<tauri::Url> {
  let configured: Vec<String> = app
    .config()
    .plugins
    .0
    .get("updater")
    .and_then(|updater| updater.get("endpoints"))
    .and_then(|endpoints| serde_json::from_value(endpoints.clone()).ok())
    .unwrap_or_default();
  ordered_endpoints(&configured, prefer_cn).iter().filter_map(|url| url.parse().ok()).collect()
}

/// An updater that reads one manifest. Endpoints are tried one at a time by
/// `check_and_download` rather than by the plugin, because the plugin stops at
/// the first manifest that answers and then downloads only the package that
/// manifest names: a package that fails on that host would never be fetched
/// from the other one. The timeouts carry over to the package download.
fn updater_for(app: &AppHandle, endpoint: tauri::Url) -> tauri_plugin_updater::Result<tauri_plugin_updater::Updater> {
  app
    .updater_builder()
    .endpoints(vec![endpoint])?
    .configure_client(|builder| builder.connect_timeout(CONNECT_TIMEOUT).read_timeout(READ_TIMEOUT))
    .build()
}

/// Which kind of host a manifest or package URL is on, as a fixed label for
/// the `app_update` statistics event. Never the host itself.
fn source_label(url: &str) -> &'static str {
  let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("").to_ascii_lowercase();
  let under = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
  if under("github.com") || under("githubusercontent.com") {
    "github"
  } else if under("typealoud.app") {
    "typealoud"
  } else {
    "other"
  }
}

/// A fixed label (and HTTP status, when there is one) for an updater error.
fn error_label(error: &tauri_plugin_updater::Error) -> (&'static str, Option<u16>) {
  use tauri_plugin_updater::Error;
  match error {
    Error::Reqwest(error) => {
      let label = if error.is_timeout() {
        "timeout"
      } else if error.is_connect() {
        "connect"
      } else if error.is_status() {
        "http_status"
      } else if error.is_body() || error.is_decode() {
        "body"
      } else {
        "request"
      };
      (label, error.status().map(|status| status.as_u16()))
    }
    // The plugin reports a failed package request only as text.
    Error::Network(message) => ("http_status", status_in_message(message)),
    // A manifest endpoint that answered with an error status: the plugin logs
    // the status and keeps only this.
    Error::ReleaseNotFound => ("no_manifest", None),
    Error::Serialization(_) => ("invalid_manifest", None),
    Error::TargetNotFound(_) | Error::TargetsNotFound(_) => ("no_platform", None),
    Error::Minisign(_)
    | Error::Base64(_)
    | Error::SignatureUtf8(_)
    | Error::SignedVersionMismatch { .. }
    | Error::MissingSignedVersion => ("signature", None),
    Error::Io(_) => ("io", None),
    _ => ("other", None),
  }
}

/// The status code in the plugin's "Download request failed with status: 404 Not Found".
fn status_in_message(message: &str) -> Option<u16> {
  let rest = message.split("status: ").nth(1)?;
  let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
  digits.parse().ok()
}

/// One manifest read or package download in an update run.
#[derive(Debug, Clone, PartialEq)]
struct Attempt {
  source: &'static str,
  /// check | download | install
  stage: &'static str,
  /// update | no_update | downloaded | skipped, or an error label from `error_label`.
  outcome: &'static str,
  http_status: Option<u16>,
}

impl Attempt {
  fn failed(&self) -> bool {
    !matches!(self.outcome, "update" | "no_update" | "downloaded" | "skipped")
  }

  fn error(source: &'static str, stage: &'static str, error: &tauri_plugin_updater::Error) -> Self {
    let (outcome, http_status) = error_label(error);
    Self { source, stage, outcome, http_status }
  }
}

/// Everything one `check_and_download` tried, for the `app_update` event.
#[derive(Debug, Default)]
struct UpdateRun {
  attempts: Vec<Attempt>,
  to_version: Option<String>,
}

impl UpdateRun {
  /// Runs where every source answered and there was nothing new are the
  /// daily norm and aren't reported; anything else is.
  fn worth_reporting(&self, result: &str) -> bool {
    result != "up_to_date" || self.attempts.iter().any(Attempt::failed)
  }

  fn event_properties(&self, result: &str, prefer_cn: bool) -> Map<String, Value> {
    let mut properties = Map::new();
    properties.insert("result".into(), json!(result));
    if let Some(version) = &self.to_version {
      properties.insert("to_version".into(), json!(version));
    }
    let succeeded = matches!(result, "downloaded" | "up_to_date");
    properties.insert("recovered".into(), json!(succeeded && self.attempts.iter().any(Attempt::failed)));
    properties.insert("prefer_cn".into(), json!(prefer_cn));
    let attempts: Vec<Value> = self
      .attempts
      .iter()
      .map(|attempt| {
        let mut row = json!({ "source": attempt.source, "stage": attempt.stage, "outcome": attempt.outcome });
        if let Some(status) = attempt.http_status {
          row["http_status"] = json!(status);
        }
        row
      })
      .collect();
    properties.insert("attempts".into(), json!(attempts));
    properties
  }
}

fn report_run(run: &UpdateRun, result: &str, prefer_cn: bool) {
  if run.worth_reporting(result) {
    crate::usage::record_app_update(run.event_properties(result, prefer_cn));
  }
}

/// Check the manifest and, if a newer version exists, download it fully.
/// Returns the final status (also stored + emitted as `update-status`).
pub async fn check_and_download(app: &AppHandle) -> UpdateStatus {
  // The Microsoft Store owns updates of its package; ours can't replace files
  // under WindowsApps anyway.
  if crate::platform::is_store_install() {
    let status = UpdateStatus::new("storeManaged", None, None);
    set_status(app, status.clone());
    return status;
  }

  // Already downloaded and waiting? Don't re-check or re-download.
  // (Clone the version out so the pending_update guard is released before
  // set_status takes the update_status lock.)
  let already_ready = app
    .state::<AppState>()
    .pending_update
    .lock()
    .unwrap()
    .as_ref()
    .map(|pending| pending.update.version.clone());
  if let Some(version) = already_ready {
    let status = UpdateStatus::new("ready", Some(version), None);
    set_status(app, status.clone());
    return status;
  }

  set_status(app, UpdateStatus::new("checking", None, None));

  let prefer_cn = crate::local_asr::prefers_cn_mirrors();
  let mut run = UpdateRun::default();
  // The latest failure, shown in Settings if no source works.
  let mut last_error: Option<String> = None;
  // A source announced an update. A later manifest that knows no update (a
  // mirror still on the previous version) must not turn this into "up to date".
  let mut update_announced = false;
  // Package URLs that already failed. Two manifests can name the same package
  // (the mirror's Linux entries did up to 1.31.0), and trying it twice is no use.
  let mut failed_packages: Vec<tauri::Url> = Vec::new();

  for endpoint in manifest_endpoints(app, prefer_cn) {
    let source = source_label(endpoint.as_str());
    let checked = match updater_for(app, endpoint) {
      Ok(updater) => updater.check().await,
      Err(error) => Err(error),
    };
    let update = match checked {
      Ok(Some(update)) => update,
      Ok(None) => {
        run.attempts.push(Attempt { source, stage: "check", outcome: "no_update", http_status: None });
        if update_announced {
          continue;
        }
        report_run(&run, "up_to_date", prefer_cn);
        let status = UpdateStatus::new("upToDate", None, None);
        set_status(app, status.clone());
        return status;
      }
      Err(error) => {
        log::warn!("updater:check-failed source={source} error={error}");
        run.attempts.push(Attempt::error(source, "check", &error));
        last_error = Some(error.to_string());
        continue;
      }
    };
    run.attempts.push(Attempt { source, stage: "check", outcome: "update", http_status: None });
    update_announced = true;

    let version = update.version.clone();
    run.to_version = Some(version.clone());
    let package_source = source_label(update.download_url.as_str());
    if failed_packages.contains(&update.download_url) {
      run.attempts.push(Attempt { source: package_source, stage: "download", outcome: "skipped", http_status: None });
      continue;
    }
    log::info!("updater:found version={version} source={source}");
    set_status(app, UpdateStatus::new("downloading", Some(version.clone()), None));

    match update.download(|_chunk, _total| {}, || {}).await {
      Ok(bytes) => {
        run.attempts.push(Attempt { source: package_source, stage: "download", outcome: "downloaded", http_status: None });
        report_run(&run, "downloaded", prefer_cn);
        if let Some(cache_dir) = update_cache_dir(app) {
          let meta = CachedUpdateMeta {
            raw_json: update.raw_json.clone(),
            version: update.version.clone(),
            signature: update.signature.clone(),
            install_attempts: 0,
          };
          if let Err(error) = save_cached_update(&cache_dir, &meta, &bytes) {
            log::warn!("updater:cache-save-failed version={version} error={error}");
          } else {
            log::info!("updater:cache-saved version={version}");
          }
        }
        *app.state::<AppState>().pending_update.lock().unwrap() = Some(PendingUpdate { update, bytes });
        // pending_update is stored above, so the rebuilt menu picks up the entry.
        tray::refresh_menu(app);
        let status = UpdateStatus::new("ready", Some(version), None);
        set_status(app, status.clone());
        return status;
      }
      Err(error) => {
        log::warn!("updater:download-failed version={version} source={package_source} error={error}");
        run.attempts.push(Attempt::error(package_source, "download", &error));
        failed_packages.push(update.download_url.clone());
        last_error = Some(error.to_string());
      }
    }
  }

  let result = if update_announced { "download_failed" } else { "check_failed" };
  report_run(&run, result, prefer_cn);
  let message = last_error.unwrap_or_else(|| "no update source is configured".into());
  let status = UpdateStatus::new("error", run.to_version.clone(), Some(message));
  set_status(app, status.clone());
  status
}

/// Check for a cached update downloaded in an earlier session and install it
/// before the app finishes starting. Runs once on launch (skipped in debug
/// builds and Microsoft Store installs). Never blocks on the network and never
/// panics: any error logs and falls back to normal startup.
pub fn install_cached_update_on_launch(app: &AppHandle) {
  if crate::platform::is_store_install() || cfg!(debug_assertions) {
    return;
  }
  let Some(cache_dir) = update_cache_dir(app) else {
    return;
  };

  let mut meta = match load_cached_meta(&cache_dir) {
    LoadedMeta::Valid(meta) => meta,
    loaded => {
      let state = match loaded {
        LoadedMeta::Corrupt(error) => {
          log::warn!("updater:cache-corrupt error={error}");
          CachedState::UnreadableOrCorrupt
        }
        _ => CachedState::Missing,
      };
      if let CacheDecision::Discard(reason) = decide_cached_update(state) {
        log::info!("updater:cache-discard reason={reason:?}");
      }
      // Nothing usable: also removes an orphaned package left by an interrupted save.
      delete_cached_update(&cache_dir);
      return;
    }
  };

  let Some(endpoint) = manifest_endpoints(app, false).into_iter().next() else {
    log::warn!("updater:cache-no-endpoint");
    delete_cached_update(&cache_dir);
    return;
  };
  let restored = updater_for(app, endpoint).and_then(|updater| updater.restore_update(meta.raw_json.clone()));
  let (restored_newer, restored_update) = match restored {
    Ok(Some(update)) => (Some(true), Some(update)),
    Ok(None) => (Some(false), None),
    Err(error) => {
      log::warn!("updater:cache-restore-failed version={} error={error}", meta.version);
      (None, None)
    }
  };
  let metadata_matches = restored_update
    .as_ref()
    .is_some_and(|update| update.version == meta.version && update.signature == meta.signature);

  match decide_cached_update(CachedState::Ready {
    restored_newer,
    install_attempts: meta.install_attempts,
    metadata_matches,
    package_valid: true,
  }) {
    CacheDecision::Discard(reason) => {
      log::info!("updater:cache-discard version={} reason={reason:?}", meta.version);
      delete_cached_update(&cache_dir);
      return;
    }
    CacheDecision::NothingCached => return,
    CacheDecision::Install => {}
  }

  let Some(update) = restored_update else {
    delete_cached_update(&cache_dir);
    return;
  };

  let bytes = match load_cached_package(&cache_dir) {
    Ok(bytes) => bytes,
    Err(error) => {
      log::warn!("updater:cache-package-read-failed version={} error={error}", meta.version);
      delete_cached_update(&cache_dir);
      return;
    }
  };

  let package_valid = match update.verify(&bytes) {
    Ok(()) => true,
    Err(error) => {
      log::warn!("updater:cache-verify-failed version={} error={error}", meta.version);
      false
    }
  };
  if decide_cached_update(CachedState::Ready {
    restored_newer: Some(true),
    install_attempts: meta.install_attempts,
    metadata_matches: true,
    package_valid,
  }) != CacheDecision::Install
  {
    delete_cached_update(&cache_dir);
    return;
  }

  // Persist the incremented attempt counter before calling install() so a crash
  // inside the installer still counts toward the loop guard.
  meta.install_attempts += 1;
  if let Err(error) = save_cached_meta(&cache_dir, &meta) {
    log::warn!("updater:cache-attempt-save-failed version={} error={error}", meta.version);
    return;
  }

  log::info!("updater:startup-install version={} attempt={}", update.version, meta.install_attempts);
  if let Err(error) = update.install(&bytes) {
    let message = error.to_string();
    log::error!("updater:startup-install-failed version={} error={message}", update.version);
    let run = UpdateRun {
      attempts: vec![Attempt::error(source_label(update.download_url.as_str()), "install", &error)],
      to_version: Some(update.version.clone()),
    };
    report_run(&run, "install_failed", crate::local_asr::prefers_cn_mirrors());
    let version = update.version.clone();
    *app.state::<AppState>().pending_update.lock().unwrap() = Some(PendingUpdate { update, bytes });
    // pending_update is stored above, so the rebuilt menu picks up the entry.
    tray::refresh_menu(app);
    set_status(app, UpdateStatus::new("ready", Some(version), None));
    return;
  }

  // On Windows install() exits the process itself; on macOS/Linux we relaunch.
  app.restart();
}

/// Install the downloaded update and relaunch. On Windows the installer kills
/// the process itself; on macOS/Linux we restart explicitly.
pub fn install_pending_and_restart(app: &AppHandle) -> Result<(), String> {
  let pending = app
    .state::<AppState>()
    .pending_update
    .lock()
    .unwrap()
    .take()
    .ok_or_else(|| "no update downloaded".to_string())?;

  log::info!("updater:install version={}", pending.update.version);
  if let Err(error) = pending.update.install(&pending.bytes) {
    let message = error.to_string();
    log::error!("updater:install-failed error={message}");
    let run = UpdateRun {
      attempts: vec![Attempt::error(source_label(pending.update.download_url.as_str()), "install", &error)],
      to_version: Some(pending.update.version.clone()),
    };
    report_run(&run, "install_failed", crate::local_asr::prefers_cn_mirrors());
    // Put it back so the user can retry from the tray/settings.
    *app.state::<AppState>().pending_update.lock().unwrap() = Some(pending);
    set_status(app, UpdateStatus::new("error", None, Some(message.clone())));
    return Err(message);
  }
  app.restart();
}

/// How long to wait for the next automatic check after `failures` failed ones in a row.
fn next_check_wait(failures: usize) -> Duration {
  match failures {
    0 => PERIODIC_CHECK_INTERVAL,
    _ => FAILED_CHECK_RETRIES.get(failures - 1).copied().unwrap_or(PERIODIC_CHECK_INTERVAL),
  }
}

/// Whether `wait` has passed on the wall clock since `last`. A clock set back
/// by at least `wait` also counts, or checks would stop until it caught up.
fn check_due(last: SystemTime, now: SystemTime, wait: Duration) -> bool {
  match now.duration_since(last) {
    Ok(passed) => passed >= wait,
    Err(set_back) => set_back.duration() >= wait,
  }
}

/// Automatic background checks: once shortly after startup, then daily by the
/// wall clock (time asleep counts), and sooner after a failed check.
/// Stops once an update is downloaded (the user restarts whenever they like).
/// Dev builds never self-update.
pub fn spawn_periodic_checks(app: AppHandle) {
  if crate::platform::is_store_install() {
    // Stored so the pages that ask later (`get_update_status`) hide their
    // update controls.
    log::info!("updater:store-managed");
    set_status(&app, UpdateStatus::new("storeManaged", None, None));
    return;
  }
  if cfg!(debug_assertions) {
    return;
  }
  tauri::async_runtime::spawn(async move {
    tokio::time::sleep(STARTUP_CHECK_DELAY).await;
    let mut failures = 0;
    loop {
      let status = check_and_download(&app).await;
      if status.state == "ready" {
        return;
      }
      failures = if status.state == "error" { failures + 1 } else { 0 };
      let wait = next_check_wait(failures);
      let last = SystemTime::now();
      while !check_due(last, SystemTime::now(), wait) {
        tokio::time::sleep(CLOCK_POLL_INTERVAL).await;
      }
    }
  });
}

#[cfg(test)]
mod tests {
  use super::UpdateStatus;

  // The settings page reads these exact JSON keys over IPC — the shape is a
  // wire contract, not an implementation detail.
  #[test]
  fn update_status_serializes_expected_keys() {
    let status = UpdateStatus::new("ready", Some("1.4.0".into()), None);
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["state"], "ready");
    assert_eq!(json["version"], "1.4.0");
    assert_eq!(json["message"], serde_json::Value::Null);
  }

  #[test]
  fn update_status_default_is_idle() {
    let status = UpdateStatus::default();
    assert_eq!(status.state, "idle");
    assert!(status.version.is_none());
  }
}

/// The GitHub release page for `version`, or `None` when the string is not a
/// plain release version. The repository comes from Cargo.toml's `repository`
/// field, and the version is checked character by character, so the page the
/// Home update card opens can never be steered to another URL.
pub fn release_page_url(version: &str) -> Option<String> {
  let version = version.trim().trim_start_matches('v');
  let valid = !version.is_empty()
    && version.len() <= 64
    && version.starts_with(|c: char| c.is_ascii_digit())
    && version.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
  if !valid {
    return None;
  }
  let repository = env!("CARGO_PKG_REPOSITORY").trim_end_matches('/');
  Some(format!("{repository}/releases/tag/v{version}"))
}

#[cfg(test)]
mod endpoint_order_tests {
  use super::ordered_endpoints;

  #[test]
  fn the_china_mirror_leads_only_when_preferred() {
    let configured = vec![
      "https://github.com/hellotaotao/typealoud/releases/latest/download/latest.json".to_string(),
      "https://typealoud.app/download/latest.json".to_string(),
    ];
    assert_eq!(ordered_endpoints(&configured, false), configured);
    assert_eq!(ordered_endpoints(&configured, true), vec![configured[1].clone(), configured[0].clone()]);
    // The localhost e2e harness has no mirror to move.
    let local = vec!["http://127.0.0.1:8765/latest.json".to_string()];
    assert_eq!(ordered_endpoints(&local, true), local);
  }

  #[test]
  fn the_shipped_config_lists_github_first_and_the_mirror_second() {
    let config: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let endpoints: Vec<String> = serde_json::from_value(config["plugins"]["updater"]["endpoints"].clone()).unwrap();
    assert!(endpoints[0].starts_with("https://github.com/"), "{endpoints:?}");
    assert!(endpoints.iter().any(|url| crate::local_asr::is_cn_mirror(url)), "{endpoints:?}");
  }
}

#[cfg(test)]
mod check_schedule_tests {
  use super::{check_due, next_check_wait};
  use std::time::{Duration, SystemTime};

  const MINUTE: Duration = Duration::from_secs(60);
  const HOUR: Duration = Duration::from_secs(60 * 60);

  #[test]
  fn failed_checks_retry_soon_then_fall_back_to_daily() {
    let waits: Vec<Duration> = (0..=5).map(next_check_wait).collect();
    assert_eq!(waits, [24 * HOUR, 15 * MINUTE, HOUR, 4 * HOUR, 24 * HOUR, 24 * HOUR]);
  }

  #[test]
  fn a_check_is_due_by_the_wall_clock() {
    let last = SystemTime::UNIX_EPOCH + 1000 * HOUR;
    assert!(!check_due(last, last, HOUR));
    assert!(!check_due(last, last + 59 * MINUTE, HOUR));
    assert!(check_due(last, last + HOUR, HOUR));
    // Woken after days asleep.
    assert!(check_due(last, last + 72 * HOUR, 24 * HOUR));
  }

  #[test]
  fn a_clock_set_back_neither_triggers_nor_blocks_checks() {
    let last = SystemTime::UNIX_EPOCH + 1000 * HOUR;
    assert!(!check_due(last, last - MINUTE, HOUR));
    assert!(check_due(last, last - 100 * HOUR, 24 * HOUR));
  }
}

#[cfg(test)]
mod update_run_tests {
  use super::{source_label, status_in_message, Attempt, UpdateRun};

  fn attempt(source: &'static str, stage: &'static str, outcome: &'static str, http_status: Option<u16>) -> Attempt {
    Attempt { source, stage, outcome, http_status }
  }

  #[test]
  fn sources_are_labelled_by_host_never_named() {
    assert_eq!(source_label("https://github.com/hellotaotao/typealoud/releases/latest/download/latest.json"), "github");
    assert_eq!(source_label("https://release-assets.githubusercontent.com/x/TypeAloud.app.tar.gz"), "github");
    assert_eq!(source_label("https://typealoud.app/download/latest.json"), "typealoud");
    assert_eq!(source_label("http://127.0.0.1:8765/latest.json"), "other");
    assert_eq!(source_label("https://evilgithub.com/latest.json"), "other");
  }

  #[test]
  fn reads_the_status_from_the_plugins_download_error() {
    assert_eq!(status_in_message("Download request failed with status: 404 Not Found"), Some(404));
    assert_eq!(status_in_message("Download request failed with status: 503"), Some(503));
    assert_eq!(status_in_message("connection reset"), None);
  }

  #[test]
  fn a_clean_up_to_date_check_is_not_reported() {
    let clean = UpdateRun { attempts: vec![attempt("github", "check", "no_update", None)], to_version: None };
    assert!(!clean.worth_reporting("up_to_date"));

    let rescued = UpdateRun {
      attempts: vec![attempt("github", "check", "timeout", None), attempt("typealoud", "check", "no_update", None)],
      to_version: None,
    };
    assert!(rescued.worth_reporting("up_to_date"));
    assert!(clean.worth_reporting("check_failed"));
  }

  #[test]
  fn a_package_rescued_by_the_mirror_is_recovered_and_lists_each_try() {
    let run = UpdateRun {
      attempts: vec![
        attempt("github", "check", "update", None),
        attempt("github", "download", "http_status", Some(403)),
        attempt("typealoud", "check", "update", None),
        attempt("typealoud", "download", "downloaded", None),
      ],
      to_version: Some("1.28.0".into()),
    };
    let properties = run.event_properties("downloaded", true);
    assert_eq!(properties["result"], "downloaded");
    assert_eq!(properties["to_version"], "1.28.0");
    assert_eq!(properties["recovered"], true);
    assert_eq!(properties["prefer_cn"], true);
    let attempts = properties["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 4);
    assert_eq!(attempts[1]["outcome"], "http_status");
    assert_eq!(attempts[1]["http_status"], 403);
    assert!(attempts[0].get("http_status").is_none());

    let mut keys: Vec<_> = properties.keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["attempts", "prefer_cn", "recovered", "result", "to_version"]);
  }

  #[test]
  fn a_failed_run_is_never_recovered() {
    let run = UpdateRun {
      attempts: vec![attempt("github", "check", "update", None), attempt("github", "download", "timeout", None)],
      to_version: Some("1.28.0".into()),
    };
    assert_eq!(run.event_properties("download_failed", false)["recovered"], false);
  }
}

#[cfg(test)]
mod release_page_tests {
  use super::release_page_url;

  #[test]
  fn builds_the_tag_page_for_a_release_version() {
    let url = release_page_url("1.15.6").unwrap();
    assert!(url.starts_with("https://github.com/"), "{url}");
    assert!(url.ends_with("/releases/tag/v1.15.6"), "{url}");
    assert_eq!(release_page_url("v1.15.6"), Some(url));
    assert!(release_page_url("1.16.0-beta.1").unwrap().ends_with("/tag/v1.16.0-beta.1"));
  }

  #[test]
  fn refuses_anything_that_could_change_the_url() {
    for bad in ["", "v", "latest", "../evil", "1.2.3/../../x", "1.2.3 && open x", "1.2.3?x=1", "1.2.3#x"] {
      assert_eq!(release_page_url(bad), None, "{bad:?}");
    }
  }
}

#[cfg(test)]
mod update_cache_tests {
  use serde_json::json;

  use super::{
    decide_cached_update, delete_cached_update, load_cached_meta, load_cached_package, save_cached_meta,
    save_cached_update, CacheDecision, CachedState, CachedUpdateMeta, DiscardReason, LoadedMeta,
    MAX_STARTUP_INSTALL_ATTEMPTS, UPDATE_META_FILE, UPDATE_PACKAGE_FILE,
  };

  fn sample_meta(version: &str, install_attempts: u32) -> CachedUpdateMeta {
    CachedUpdateMeta {
      raw_json: json!({
        "version": version,
        "url": format!("https://example.com/TypeAloud-{version}.tar.gz"),
        "signature": format!("sig-{version}"),
      }),
      version: version.into(),
      signature: format!("sig-{version}"),
      install_attempts,
    }
  }

  #[test]
  fn decision_handles_missing_and_corrupt_metadata() {
    assert_eq!(decide_cached_update(CachedState::Missing), CacheDecision::NothingCached);
    assert_eq!(
      decide_cached_update(CachedState::UnreadableOrCorrupt),
      CacheDecision::Discard(DiscardReason::CorruptMetadata)
    );
  }

  #[test]
  fn decision_discards_not_newer_restore_errors_mismatches_and_bad_packages() {
    assert_eq!(
      decide_cached_update(CachedState::Ready {
        restored_newer: None,
        install_attempts: 0,
        metadata_matches: false,
        package_valid: true,
      }),
      CacheDecision::Discard(DiscardReason::RestoreFailed)
    );
    assert_eq!(
      decide_cached_update(CachedState::Ready {
        restored_newer: Some(false),
        install_attempts: 0,
        metadata_matches: false,
        package_valid: true,
      }),
      CacheDecision::Discard(DiscardReason::NotNewer)
    );
    assert_eq!(
      decide_cached_update(CachedState::Ready {
        restored_newer: Some(true),
        install_attempts: 0,
        metadata_matches: false,
        package_valid: true,
      }),
      CacheDecision::Discard(DiscardReason::MetadataMismatch)
    );
    assert_eq!(
      decide_cached_update(CachedState::Ready {
        restored_newer: Some(true),
        install_attempts: 0,
        metadata_matches: true,
        package_valid: false,
      }),
      CacheDecision::Discard(DiscardReason::InvalidPackage)
    );
  }

  #[test]
  fn decision_enforces_attempt_limit_and_allows_valid_cache() {
    for attempts in 0..MAX_STARTUP_INSTALL_ATTEMPTS {
      assert_eq!(
        decide_cached_update(CachedState::Ready {
          restored_newer: Some(true),
          install_attempts: attempts,
          metadata_matches: true,
          package_valid: true,
        }),
        CacheDecision::Install
      );
    }
    for attempts in [MAX_STARTUP_INSTALL_ATTEMPTS, MAX_STARTUP_INSTALL_ATTEMPTS + 1] {
      assert_eq!(
        decide_cached_update(CachedState::Ready {
          restored_newer: Some(true),
          install_attempts: attempts,
          metadata_matches: true,
          package_valid: true,
        }),
        CacheDecision::Discard(DiscardReason::TooManyAttempts)
      );
    }
  }

  #[test]
  fn save_and_load_round_trip_and_atomic_overwrite() {
    let temp = tempfile::tempdir().unwrap();
    let cache_dir = temp.path().join("updates");

    let meta_v1 = sample_meta("1.28.0", 0);
    let bytes_v1 = b"first-package-payload";
    save_cached_update(&cache_dir, &meta_v1, bytes_v1).unwrap();

    match load_cached_meta(&cache_dir) {
      LoadedMeta::Valid(loaded) => assert_eq!(loaded, meta_v1),
      LoadedMeta::Missing => panic!("expected metadata"),
      LoadedMeta::Corrupt(err) => panic!("unexpected corrupt metadata: {err}"),
    }
    assert_eq!(load_cached_package(&cache_dir).unwrap(), bytes_v1);

    // Overwrite with a newer cached update.
    let meta_v2 = sample_meta("1.29.0", 0);
    let bytes_v2 = b"second-package-payload-longer";
    save_cached_update(&cache_dir, &meta_v2, bytes_v2).unwrap();

    match load_cached_meta(&cache_dir) {
      LoadedMeta::Valid(loaded) => assert_eq!(loaded, meta_v2),
      LoadedMeta::Missing => panic!("expected metadata"),
      LoadedMeta::Corrupt(err) => panic!("unexpected corrupt metadata: {err}"),
    }
    assert_eq!(load_cached_package(&cache_dir).unwrap(), bytes_v2);

    // Incrementing attempts updates metadata without disturbing package bytes.
    let mut bumped = meta_v2.clone();
    bumped.install_attempts = 1;
    save_cached_meta(&cache_dir, &bumped).unwrap();
    match load_cached_meta(&cache_dir) {
      LoadedMeta::Valid(loaded) => assert_eq!(loaded, bumped),
      other => panic!("unexpected load result: {}", matches!(other, LoadedMeta::Missing)),
    }
    assert_eq!(load_cached_package(&cache_dir).unwrap(), bytes_v2);

    let mut names: Vec<String> = std::fs::read_dir(&cache_dir)
      .unwrap()
      .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
      .collect();
    names.sort();
    assert_eq!(names, [UPDATE_PACKAGE_FILE, UPDATE_META_FILE]);
  }

  #[test]
  fn handles_missing_corrupt_metadata_and_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let cache_dir = temp.path().join("updates");

    assert!(matches!(load_cached_meta(&cache_dir), LoadedMeta::Missing));

    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(cache_dir.join(UPDATE_META_FILE), b"{corrupt json").unwrap();
    std::fs::write(cache_dir.join(UPDATE_PACKAGE_FILE), b"stale-bytes").unwrap();
    assert!(matches!(load_cached_meta(&cache_dir), LoadedMeta::Corrupt(_)));

    // Missing required fields are also rejected as corrupt metadata.
    std::fs::write(cache_dir.join(UPDATE_META_FILE), br#"{"version":"1.28.0"}"#).unwrap();
    assert!(matches!(load_cached_meta(&cache_dir), LoadedMeta::Corrupt(_)));

    delete_cached_update(&cache_dir);
    assert!(!cache_dir.join(UPDATE_META_FILE).exists());
    assert!(!cache_dir.join(UPDATE_PACKAGE_FILE).exists());
    // Deleting again when already empty is a no-op.
    delete_cached_update(&cache_dir);
  }
}

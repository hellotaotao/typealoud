//! Wayland desktop portal integration via `ashpd`.

use anyhow::{anyhow, Context, Result};
use ashpd::desktop::remote_desktop::{
  DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions, StartOptions,
};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use ashpd::enumflags2::BitFlags;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

const PORTAL_STATE_FILE: &str = "linux-portal.json";
const KEY_LEFTCTRL: i32 = 29;
const KEY_LEFTSHIFT: i32 = 42;
const KEY_V: i32 = 47;

fn runtime() -> &'static tokio::runtime::Runtime {
  static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
  RT.get_or_init(|| {
    // ashpd caches one D-Bus connection per process, tied to the tokio runtime
    // that created it, so this runtime must be shared and never dropped.
    tokio::runtime::Builder::new_multi_thread()
      .worker_threads(1)
      .enable_all()
      .thread_name("linux-portal")
      .build()
      .expect("failed to build linux-portal tokio runtime")
  })
}

pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
  F: Future + Send + 'static,
  F::Output: Send + 'static,
{
  runtime().spawn(future)
}

pub fn run<T: Send + 'static>(
  timeout: Duration,
  future: impl Future<Output = T> + Send + 'static,
) -> Result<T> {
  let (tx, rx) = mpsc::sync_channel(1);
  let handle = runtime().spawn(async move {
    let value = future.await;
    let _ = tx.send(value);
  });
  match rx.recv_timeout(timeout) {
    Ok(value) => Ok(value),
    Err(mpsc::RecvTimeoutError::Timeout) => {
      handle.abort();
      Err(anyhow!("portal call timed out after {} ms", timeout.as_millis()))
    }
    Err(mpsc::RecvTimeoutError::Disconnected) => {
      Err(anyhow!("portal task terminated without a result"))
    }
  }
}

pub async fn register_app() {
  static DESKTOP_ENSURED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
  DESKTOP_ENSURED
    .get_or_init(|| async {
      if super::ensure_desktop_entry() {
        // The portal daemon indexes newly written desktop files asynchronously.
        tokio::time::sleep(Duration::from_millis(1500)).await;
      }
    })
    .await;

  let Ok(app_id) = ashpd::AppID::try_from(crate::settings::APP_IDENTIFIER) else {
    return;
  };
  // "Already registered" and "no Registry interface" are both normal.
  if let Err(err) = ashpd::register_host_app(app_id).await {
    log::debug!("portal register_app ignored: {err}");
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionKind {
  X11,
  Wayland,
  WaylandUnsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HotkeyStatus {
  Ready,
  Pending,
  Declined,
  Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TypingStatus {
  Ready,
  NotGranted,
  Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputStatus {
  pub session: SessionKind,
  pub hotkey: HotkeyStatus,
  pub hotkey_label: String,
  pub typing: TypingStatus,
}

impl InputStatus {
  const fn x11_default() -> Self {
    Self {
      session: SessionKind::X11,
      hotkey: HotkeyStatus::Ready,
      hotkey_label: String::new(),
      typing: TypingStatus::Ready,
    }
  }
}

static STATUS: Mutex<InputStatus> = Mutex::new(InputStatus::x11_default());
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static HOTKEY_REQUEST: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn status() -> InputStatus {
  STATUS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

pub fn update_status(change: impl FnOnce(&mut InputStatus)) {
  let next = {
    let mut guard = STATUS.lock().unwrap_or_else(|p| p.into_inner());
    let before = guard.clone();
    change(&mut guard);
    if *guard == before {
      None
    } else {
      Some(guard.clone())
    }
  };
  if let Some(next) = next {
    if let Some(app) = APP_HANDLE.get() {
      let _ = app.emit("linux-input-status", next);
    }
  }
}

pub fn init(app: &AppHandle) {
  let _ = APP_HANDLE.set(app.clone());
  let initial = if super::is_wayland_session() {
    let typing = if load().restore_token.is_some() {
      TypingStatus::Ready
    } else {
      TypingStatus::NotGranted
    };
    InputStatus {
      session: SessionKind::Wayland,
      hotkey: HotkeyStatus::Pending,
      hotkey_label: String::new(),
      typing,
    }
  } else {
    InputStatus::x11_default()
  };
  *STATUS.lock().unwrap_or_else(|p| p.into_inner()) = initial;
}

pub fn request_hotkey() -> InputStatus {
  update_status(|s| s.hotkey = HotkeyStatus::Pending);
  HOTKEY_REQUEST.notify_one();
  status()
}

pub async fn hotkey_requested() {
  HOTKEY_REQUEST.notified().await;
}

pub fn hotkey_bound() -> bool {
  load().hotkey_bound
}

pub fn set_hotkey_bound(bound: bool) {
  modify(|saved| saved.hotkey_bound = bound);
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
  restore_token: Option<String>,
  hotkey_bound: bool,
}

static STATE_LOCK: Mutex<()> = Mutex::new(());

fn state_path() -> Result<PathBuf> {
  Ok(crate::settings::app_data_dir()?.join(PORTAL_STATE_FILE))
}

fn load_from(path: &Path) -> Saved {
  let Ok(text) = std::fs::read_to_string(path) else {
    return Saved::default();
  };
  let mut saved = serde_json::from_str::<Saved>(&text).unwrap_or_default();
  if saved.restore_token.as_deref().is_some_and(str::is_empty) {
    saved.restore_token = None;
  }
  saved
}

fn atomic_write_0600(path: &Path, contents: &str) -> Result<()> {
  use std::io::Write;
  use std::os::unix::fs::OpenOptionsExt;
  use std::sync::atomic::{AtomicU64, Ordering};
  static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent)
      .with_context(|| format!("failed to create {}", parent.display()))?;
  }
  let file_name = path
    .file_name()
    .and_then(|name| name.to_str())
    .unwrap_or("linux-portal");
  let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
  let tmp_path = path.with_file_name(format!("{file_name}.{}.{seq}.tmp", std::process::id()));

  let write_res = (|| -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
      .write(true)
      .create_new(true)
      .mode(0o600)
      .open(&tmp_path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    Ok(())
  })();
  if let Err(err) = write_res {
    let _ = std::fs::remove_file(&tmp_path);
    return Err(err).with_context(|| format!("failed to write {}", tmp_path.display()));
  }
  if let Err(err) = std::fs::rename(&tmp_path, path) {
    let _ = std::fs::remove_file(&tmp_path);
    return Err(err).with_context(|| format!("failed to replace {}", path.display()));
  }
  Ok(())
}

fn save_to(path: &Path, saved: &Saved) -> Result<()> {
  let text = serde_json::to_string_pretty(saved)?;
  atomic_write_0600(path, &text)
}

fn load() -> Saved {
  let _guard = STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
  let Ok(path) = state_path() else {
    return Saved::default();
  };
  load_from(&path)
}

fn modify_at(path: &Path, f: impl FnOnce(&mut Saved)) {
  let mut saved = load_from(path);
  let before = saved.clone();
  f(&mut saved);
  if saved.restore_token.as_deref().is_some_and(str::is_empty) {
    saved.restore_token = None;
  }
  if saved == before {
    return;
  }
  if let Err(err) = save_to(path, &saved) {
    log::warn!("linux-portal state save failed: {err}");
  }
}

fn modify(f: impl FnOnce(&mut Saved)) {
  let _guard = STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
  let Ok(path) = state_path() else {
    return;
  };
  modify_at(&path, f);
}

static REMOTE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct Remote {
  proxy: RemoteDesktop,
  session: Session<RemoteDesktop>,
  _guard: tokio::sync::MutexGuard<'static, ()>,
}

pub enum RemoteError {
  NotGranted,
  Unavailable,
  TimedOut,
  Failed(String),
}

impl RemoteError {
  pub fn label(&self) -> &'static str {
    match self {
      Self::NotGranted => "not_granted",
      Self::Unavailable => "unavailable",
      Self::TimedOut => "timed_out",
      Self::Failed(_) => "failed",
    }
  }
}

fn map_ashpd_error(err: ashpd::Error) -> RemoteError {
  match err {
    ashpd::Error::Response(ResponseError::Cancelled)
    | ashpd::Error::Portal(ashpd::PortalError::Cancelled(_)) => RemoteError::NotGranted,
    ashpd::Error::PortalNotFound(_) => RemoteError::Unavailable,
    other => RemoteError::Failed(other.to_string()),
  }
}

async fn close_session(session: &Session<RemoteDesktop>) {
  if let Err(err) = session.close().await {
    log::debug!("portal session close ignored: {err}");
  }
}

async fn open(
  guard: tokio::sync::MutexGuard<'static, ()>,
  token: Option<String>,
  wait: Duration,
) -> std::result::Result<Remote, RemoteError> {
  register_app().await;

  let proxy = RemoteDesktop::new().await.map_err(|err| match err {
    ashpd::Error::PortalNotFound(_) => RemoteError::Unavailable,
    other => RemoteError::Failed(other.to_string()),
  })?;

  let session = proxy
    .create_session(Default::default())
    .await
    .map_err(map_ashpd_error)?;

  let selected = match tokio::time::timeout(wait, async {
    let opts = SelectDevicesOptions::default()
      .set_devices(BitFlags::from(DeviceType::Keyboard))
      .set_persist_mode(PersistMode::ExplicitlyRevoked)
      .set_restore_token(token.as_deref());
    proxy.select_devices(&session, opts).await?.response()?;
    proxy
      .start(&session, None, StartOptions::default())
      .await?
      .response()
  })
  .await
  {
    Ok(Ok(selected)) => selected,
    Ok(Err(err)) => {
      close_session(&session).await;
      return Err(map_ashpd_error(err));
    }
    Err(_) => {
      close_session(&session).await;
      return Err(RemoteError::TimedOut);
    }
  };

  if !selected.devices().contains(DeviceType::Keyboard) {
    close_session(&session).await;
    return Err(RemoteError::NotGranted);
  }

  let next_token = selected
    .restore_token()
    .filter(|t| !t.is_empty())
    .map(str::to_string);
  modify(|saved| {
    saved.restore_token = next_token;
  });

  Ok(Remote {
    proxy,
    session,
    _guard: guard,
  })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenOutcome {
  Ready,
  ClearAndNotGranted,
  KeepReady,
  Unavailable,
  KeepCurrent,
}

fn decide_open_outcome(
  err: Option<&RemoteError>,
  is_user_request: bool,
  has_saved_token: bool,
  was_ready: bool,
) -> OpenOutcome {
  match err {
    None => OpenOutcome::Ready,
    Some(RemoteError::NotGranted | RemoteError::TimedOut)
      if is_user_request && has_saved_token && was_ready =>
    {
      OpenOutcome::KeepReady
    }
    Some(RemoteError::NotGranted | RemoteError::TimedOut) => OpenOutcome::ClearAndNotGranted,
    Some(RemoteError::Unavailable) => OpenOutcome::Unavailable,
    Some(RemoteError::Failed(_)) => OpenOutcome::KeepCurrent,
  }
}

fn handle_open_outcome(
  res: &std::result::Result<Remote, RemoteError>,
  is_user_request: bool,
  has_saved_token: bool,
  was_ready: bool,
) {
  match decide_open_outcome(res.as_ref().err(), is_user_request, has_saved_token, was_ready) {
    OpenOutcome::Ready => update_status(|s| s.typing = TypingStatus::Ready),
    OpenOutcome::KeepReady => {}
    OpenOutcome::ClearAndNotGranted => {
      // Clear stale tokens so subsequent dictations do not re-flash a prompt.
      modify(|saved| saved.restore_token = None);
      update_status(|s| s.typing = TypingStatus::NotGranted);
    }
    OpenOutcome::Unavailable => {
      update_status(|s| s.typing = TypingStatus::Unavailable);
    }
    OpenOutcome::KeepCurrent => {
      if let Err(RemoteError::Failed(msg)) = res {
        log::warn!("linux-typing: portal session failed: {msg}");
      }
    }
  }
}

pub async fn open_for_insert() -> std::result::Result<Remote, RemoteError> {
  let guard = REMOTE_LOCK.lock().await;
  let res = match load().restore_token {
    // Never open a system dialog mid-dictation; it would steal focus.
    None => Err(RemoteError::NotGranted),
    Some(tok) => open(guard, Some(tok), Duration::from_secs(8)).await,
  };
  handle_open_outcome(&res, false, false, false);
  res
}

pub async fn request_typing() -> InputStatus {
  let guard = REMOTE_LOCK.lock().await;
  let was_ready = status().typing == TypingStatus::Ready;
  let res = open(guard, None, Duration::from_secs(120)).await;
  let has_saved_token = load().restore_token.is_some();
  handle_open_outcome(&res, true, has_saved_token, was_ready);
  if let Ok(remote) = res {
    remote.close().await;
  }
  status()
}

fn record_err(first_err: &mut Option<String>, res: std::result::Result<(), String>) -> bool {
  match res {
    Ok(()) => true,
    Err(err) => {
      if first_err.is_none() {
        *first_err = Some(err);
      }
      false
    }
  }
}

async fn press_chord_steps<F, Fut>(
  chord: super::paste::Chord,
  mut send: F,
) -> std::result::Result<(), String>
where
  F: FnMut(i32, KeyState) -> Fut,
  Fut: Future<Output = std::result::Result<(), String>>,
{
  let mut first_err: Option<String> = None;
  let mut ctrl_pressed = false;
  let mut shift_pressed = false;
  let mut v_pressed = false;

  if record_err(&mut first_err, send(KEY_LEFTCTRL, KeyState::Pressed).await) {
    ctrl_pressed = true;
    if matches!(chord, super::paste::Chord::CtrlShiftV) {
      shift_pressed = record_err(&mut first_err, send(KEY_LEFTSHIFT, KeyState::Pressed).await);
    }
    if first_err.is_none() {
      v_pressed = record_err(&mut first_err, send(KEY_V, KeyState::Pressed).await);
    }
  }

  // Always attempt every release in reverse order so modifiers never stay stuck.
  if v_pressed {
    record_err(&mut first_err, send(KEY_V, KeyState::Released).await);
  }
  if shift_pressed {
    record_err(&mut first_err, send(KEY_LEFTSHIFT, KeyState::Released).await);
  }
  if ctrl_pressed {
    record_err(&mut first_err, send(KEY_LEFTCTRL, KeyState::Released).await);
  }

  match first_err {
    Some(err) => Err(err),
    None => Ok(()),
  }
}

async fn type_ascii_with<F, Fut>(text: &str, mut send: F) -> std::result::Result<(), String>
where
  F: FnMut(i32, KeyState) -> Fut,
  Fut: Future<Output = std::result::Result<(), String>>,
{
  for (idx, ch) in text.chars().enumerate() {
    if idx > 0 {
      tokio::time::sleep(Duration::from_millis(4)).await;
    }
    let keysym = ch as i32;
    send(keysym, KeyState::Pressed).await?;
    send(keysym, KeyState::Released).await?;
  }
  Ok(())
}

impl Remote {
  pub(super) async fn press_chord(
    &self,
    chord: super::paste::Chord,
  ) -> std::result::Result<(), String> {
    press_chord_steps(chord, |keycode, state| async move {
      self
        .proxy
        .notify_keyboard_keycode(&self.session, keycode, state, Default::default())
        .await
        .map_err(|err| err.to_string())
    })
    .await
  }

  pub async fn type_ascii(&self, text: &str) -> std::result::Result<(), String> {
    type_ascii_with(text, |keysym, state| async move {
      self
        .proxy
        .notify_keyboard_keysym(&self.session, keysym, state, Default::default())
        .await
        .map_err(|err| err.to_string())
    })
    .await
  }

  pub async fn close(&self) {
    close_session(&self.session).await;
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::cell::RefCell;
  use std::os::unix::fs::PermissionsExt;

  #[test]
  fn input_status_serializes_to_exact_json_strings() {
    assert_eq!(serde_json::to_string(&SessionKind::X11).unwrap(), "\"x11\"");
    assert_eq!(
      serde_json::to_string(&SessionKind::Wayland).unwrap(),
      "\"wayland\""
    );
    assert_eq!(
      serde_json::to_string(&SessionKind::WaylandUnsupported).unwrap(),
      "\"wayland-unsupported\""
    );

    assert_eq!(serde_json::to_string(&HotkeyStatus::Ready).unwrap(), "\"ready\"");
    assert_eq!(
      serde_json::to_string(&HotkeyStatus::Pending).unwrap(),
      "\"pending\""
    );
    assert_eq!(
      serde_json::to_string(&HotkeyStatus::Declined).unwrap(),
      "\"declined\""
    );
    assert_eq!(
      serde_json::to_string(&HotkeyStatus::Unavailable).unwrap(),
      "\"unavailable\""
    );

    assert_eq!(serde_json::to_string(&TypingStatus::Ready).unwrap(), "\"ready\"");
    assert_eq!(
      serde_json::to_string(&TypingStatus::NotGranted).unwrap(),
      "\"not-granted\""
    );
    assert_eq!(
      serde_json::to_string(&TypingStatus::Unavailable).unwrap(),
      "\"unavailable\""
    );

    let status = InputStatus {
      session: SessionKind::Wayland,
      hotkey: HotkeyStatus::Pending,
      hotkey_label: String::new(),
      typing: TypingStatus::NotGranted,
    };
    assert_eq!(
      serde_json::to_value(&status).unwrap(),
      serde_json::json!({
        "session": "wayland",
        "hotkey": "pending",
        "hotkeyLabel": "",
        "typing": "not-granted",
      })
    );
  }

  #[test]
  fn saved_state_round_trips_with_0600_mode_and_handles_missing_or_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("linux-portal.json");

    assert_eq!(load_from(&path), Saved::default());

    modify_at(&path, |saved| {
      saved.restore_token = Some("tok-secret-123".into());
      saved.hotkey_bound = true;
    });

    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let raw: serde_json::Value =
      serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
      raw,
      serde_json::json!({
        "restoreToken": "tok-secret-123",
        "hotkeyBound": true,
      })
    );
    assert_eq!(
      load_from(&path),
      Saved {
        restore_token: Some("tok-secret-123".into()),
        hotkey_bound: true,
      }
    );

    modify_at(&path, |saved| {
      saved.restore_token = None;
      saved.hotkey_bound = false;
    });
    assert_eq!(load_from(&path), Saved::default());

    std::fs::write(&path, "{corrupt json").unwrap();
    assert_eq!(load_from(&path), Saved::default());
  }

  #[test]
  fn press_chord_steps_releases_all_pressed_keys_and_returns_first_error() {
    let events = RefCell::new(Vec::new());
    let rt = tokio::runtime::Builder::new_current_thread()
      .build()
      .unwrap();
    let res = rt.block_on(press_chord_steps(
      super::super::paste::Chord::CtrlShiftV,
      |code, state| {
        events.borrow_mut().push((code, state));
        async move {
          if code == KEY_V && state == KeyState::Released {
            Err("v release failed".into())
          } else if code == KEY_LEFTSHIFT && state == KeyState::Released {
            Err("shift release failed".into())
          } else {
            Ok(())
          }
        }
      },
    ));

    assert_eq!(res, Err("v release failed".into()));
    assert_eq!(
      *events.borrow(),
      vec![
        (KEY_LEFTCTRL, KeyState::Pressed),
        (KEY_LEFTSHIFT, KeyState::Pressed),
        (KEY_V, KeyState::Pressed),
        (KEY_V, KeyState::Released),
        (KEY_LEFTSHIFT, KeyState::Released),
        (KEY_LEFTCTRL, KeyState::Released),
      ]
    );
  }

  #[test]
  fn type_ascii_with_releases_after_press_and_stops_on_error() {
    let events = RefCell::new(Vec::new());
    let rt = tokio::runtime::Builder::new_current_thread()
      .enable_time()
      .build()
      .unwrap();
    let res = rt.block_on(type_ascii_with("ab", |sym, state| {
      events.borrow_mut().push((sym, state));
      async move {
        if sym == 'b' as i32 && state == KeyState::Released {
          Err("release failed".into())
        } else {
          Ok(())
        }
      }
    }));

    assert_eq!(res, Err("release failed".into()));
    assert_eq!(
      *events.borrow(),
      vec![
        ('a' as i32, KeyState::Pressed),
        ('a' as i32, KeyState::Released),
        ('b' as i32, KeyState::Pressed),
        ('b' as i32, KeyState::Released),
      ]
    );
  }

  #[test]
  fn decide_open_outcome_preserves_ready_when_user_cancels_reauth() {
    assert_eq!(decide_open_outcome(None, true, false, false), OpenOutcome::Ready);
    assert_eq!(
      decide_open_outcome(Some(&RemoteError::NotGranted), true, true, true),
      OpenOutcome::KeepReady
    );
    assert_eq!(
      decide_open_outcome(Some(&RemoteError::TimedOut), true, true, true),
      OpenOutcome::KeepReady
    );
    assert_eq!(
      decide_open_outcome(Some(&RemoteError::NotGranted), false, true, true),
      OpenOutcome::ClearAndNotGranted
    );
    assert_eq!(
      decide_open_outcome(Some(&RemoteError::NotGranted), true, false, true),
      OpenOutcome::ClearAndNotGranted
    );
    assert_eq!(
      decide_open_outcome(Some(&RemoteError::NotGranted), true, true, false),
      OpenOutcome::ClearAndNotGranted
    );
    assert_eq!(
      decide_open_outcome(Some(&RemoteError::Unavailable), true, true, true),
      OpenOutcome::Unavailable
    );
    assert_eq!(
      decide_open_outcome(Some(&RemoteError::Failed("boom".into())), true, true, true),
      OpenOutcome::KeepCurrent
    );
  }
}

use super::{HotkeyMsg, KeyEvent, KeyUse, Shortcut};
use crate::platform::portal::{self, HotkeyStatus, SessionKind};
use crate::settings::DEFAULT_RECORD_SHORTCUT;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut, Shortcut as PortalShortcut};
use ashpd::desktop::{ResponseError, Session};
use futures_util::{FutureExt, StreamExt};
use rdev::Key;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PORTAL_SHORTCUT_ID: &str = "dictate";
const PREFERRED_TRIGGER: &str = "CTRL+SHIFT+space";

#[derive(Default)]
struct HeldKeys(Vec<Key>);

impl HeldKeys {
  fn is_held(&self) -> bool {
    !self.0.is_empty()
  }

  fn activated(&mut self, shortcut: &Shortcut) -> Vec<KeyEvent> {
    if !self.0.is_empty() {
      return Vec::new();
    }
    let keys: Vec<Key> = [
      (shortcut.ctrl, Key::ControlLeft, Key::ControlRight),
      (shortcut.shift, Key::ShiftLeft, Key::ShiftRight),
      (shortcut.alt, Key::Alt, Key::AltGr),
      (shortcut.meta, Key::MetaLeft, Key::MetaRight),
    ]
    .into_iter()
    .filter_map(|(key_use, left, right)| match key_use {
      KeyUse::Unused => None,
      KeyUse::Either => Some(left),
      KeyUse::RightOnly => Some(right),
    })
    .collect();
    let events = keys.iter().copied().map(KeyEvent::Press).collect();
    self.0 = keys;
    events
  }

  fn deactivated(&mut self) -> Vec<KeyEvent> {
    self.0.drain(..).rev().map(KeyEvent::Release).collect()
  }
}

fn is_chinese_ui(
  ui_language: &str,
  lc_all: Option<&str>,
  lc_messages: Option<&str>,
  lang: Option<&str>,
) -> bool {
  let setting = ui_language.trim().to_ascii_lowercase();
  if setting.starts_with("zh") {
    return true;
  }
  if setting != "auto" && !setting.is_empty() {
    return false;
  }
  let locale = [lc_all, lc_messages, lang]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|val| !val.is_empty());
  locale.is_some_and(|val| val.to_ascii_lowercase().starts_with("zh"))
}

fn shortcut_description(
  ui_language: &str,
  lc_all: Option<&str>,
  lc_messages: Option<&str>,
  lang: Option<&str>,
) -> &'static str {
  if is_chinese_ui(ui_language, lc_all, lc_messages, lang) {
    "按住说话"
  } else {
    "Hold to dictate"
  }
}

fn current_description() -> String {
  let ui_language = crate::settings::read_config()
    .map(|cfg| cfg.ui_language)
    .unwrap_or_else(|_| "auto".into());
  let lc_all = std::env::var("LC_ALL").ok();
  let lc_messages = std::env::var("LC_MESSAGES").ok();
  let lang = std::env::var("LANG").ok();
  let description = shortcut_description(
    &ui_language,
    lc_all.as_deref(),
    lc_messages.as_deref(),
    lang.as_deref(),
  );
  crate::chinese_script::convert(description, crate::chinese_script::for_interface(&ui_language))
}

fn current_shortcut() -> Shortcut {
  let configured = crate::settings::read_config()
    .map(|cfg| cfg.shortcut)
    .unwrap_or_default();
  Shortcut::parse(&configured)
    .or_else(|| Shortcut::parse(DEFAULT_RECORD_SHORTCUT))
    .expect("default record shortcut must parse")
}

fn reconnect_delay(failures: u32) -> Option<Duration> {
  let secs = match failures {
    0 | 1 => 2,
    2 => 4,
    3 => 8,
    4 => 16,
    5..=9 => 30,
    _ => return None,
  };
  Some(Duration::from_secs(secs))
}

fn extract_dictate_label(shortcuts: &[PortalShortcut]) -> Option<String> {
  shortcuts
    .iter()
    .find(|s| s.id() == PORTAL_SHORTCUT_ID)
    .map(|s| s.trigger_description())
    .filter(|desc| !desc.trim().is_empty())
    .map(str::to_string)
}

fn send_events(tx: &Sender<HotkeyMsg>, events: Vec<KeyEvent>) -> bool {
  for event in events {
    if tx.send(HotkeyMsg::KeyEvent(event, None)).is_err() {
      return false;
    }
  }
  true
}

fn press_held(held: &Mutex<HeldKeys>, tx: &Sender<HotkeyMsg>) -> bool {
  let events = {
    let mut guard = held.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_held() {
      return true;
    }
    let shortcut = current_shortcut();
    guard.activated(&shortcut)
  };
  send_events(tx, events)
}

fn release_held(held: &Mutex<HeldKeys>, tx: &Sender<HotkeyMsg>) -> bool {
  let events = {
    let mut guard = held.lock().unwrap_or_else(|p| p.into_inner());
    guard.deactivated()
  };
  send_events(tx, events)
}

async fn close_session(session: &Session<GlobalShortcuts>) {
  if let Err(err) = tokio::time::timeout(Duration::from_secs(2), session.close()).await {
    log::debug!("linux-hotkey: session close timed out: {err}");
  }
}

enum ProbeOutcome {
  Available,
  PortalNotFound,
  Failed,
}

async fn probe_portal_once() -> ProbeOutcome {
  match portal::spawn(async {
    match GlobalShortcuts::new().await {
      Ok(_) => ProbeOutcome::Available,
      Err(ashpd::Error::PortalNotFound(_)) => ProbeOutcome::PortalNotFound,
      Err(err) => {
        log::warn!("linux-hotkey: GlobalShortcuts probe failed: {err}");
        ProbeOutcome::Failed
      }
    }
  })
  .await
  {
    Ok(outcome) => outcome,
    Err(_) => ProbeOutcome::Failed,
  }
}

async fn wait_with_request(delay: Duration) -> bool {
  tokio::select! {
    _ = tokio::time::sleep(delay) => false,
    _ = portal::hotkey_requested() => true,
  }
}

enum SessionOutcome {
  Declined,
  PortalNotFound,
  Rebind,
  Failed,
  Shutdown,
}

async fn run_session(
  tx: Sender<HotkeyMsg>,
  held: Arc<Mutex<HeldKeys>>,
  bound_ok: Arc<AtomicBool>,
) -> SessionOutcome {
  portal::register_app().await;

  let proxy = match GlobalShortcuts::new().await {
    Ok(proxy) => proxy,
    Err(ashpd::Error::PortalNotFound(_)) => {
      log::warn!("linux-hotkey: GlobalShortcuts portal not found");
      return SessionOutcome::PortalNotFound;
    }
    Err(err) => {
      log::warn!("linux-hotkey: GlobalShortcuts init failed: {err}");
      return SessionOutcome::Failed;
    }
  };

  portal::update_status(|s| {
    s.session = SessionKind::Wayland;
    s.hotkey = HotkeyStatus::Pending;
  });

  let session = match proxy.create_session(Default::default()).await {
    Ok(session) => session,
    Err(ashpd::Error::PortalNotFound(_)) => {
      log::warn!("linux-hotkey: GlobalShortcuts portal not found");
      return SessionOutcome::PortalNotFound;
    }
    Err(err) => {
      log::warn!("linux-hotkey: create_session failed: {err}");
      return SessionOutcome::Failed;
    }
  };

  // Subscribe before bind_shortcuts so early signals or immediate closures are not missed.
  let (activated, deactivated, shortcuts_changed, closed, owner_changed) = match (
    proxy.receive_activated().await,
    proxy.receive_deactivated().await,
    proxy.receive_shortcuts_changed().await,
    session.receive_closed().await,
    proxy.receive_owner_changed().await.map_err(ashpd::Error::from),
  ) {
    (Ok(a), Ok(d), Ok(sc), Ok(c), Ok(oc)) => (a, d, sc, c, oc),
    (Err(err), _, _, _, _)
    | (_, Err(err), _, _, _)
    | (_, _, Err(err), _, _)
    | (_, _, _, Err(err), _)
    | (_, _, _, _, Err(err)) => {
      log::warn!("linux-hotkey: signal subscription failed: {err}");
      let _ = release_held(&held, &tx);
      close_session(&session).await;
      return SessionOutcome::Failed;
    }
  };

  tokio::pin!(activated, deactivated, shortcuts_changed, closed, owner_changed);

  let description = current_description();
  let shortcuts = [NewShortcut::new(PORTAL_SHORTCUT_ID, description.as_str()).preferred_trigger(PREFERRED_TRIGGER)];
  let _ = portal::hotkey_requested().now_or_never();

  let bind_req = tokio::select! {
    res = proxy.bind_shortcuts(&session, &shortcuts, None, Default::default()) => res,
    _ = closed.next() => {
      log::warn!("linux-hotkey: session lost, retrying");
      let _ = release_held(&held, &tx);
      return SessionOutcome::Failed;
    }
    _ = owner_changed.next() => {
      log::warn!("linux-hotkey: session lost, retrying");
      let _ = release_held(&held, &tx);
      return SessionOutcome::Failed;
    }
  };

  let response = match bind_req.and_then(|req| req.response()) {
    Ok(resp) => resp,
    Err(ashpd::Error::Response(ResponseError::Cancelled))
    | Err(ashpd::Error::Portal(ashpd::PortalError::Cancelled(_))) => {
      log::info!("linux-hotkey: bind declined");
      let _ = release_held(&held, &tx);
      close_session(&session).await;
      return SessionOutcome::Declined;
    }
    Err(err) => {
      log::warn!("linux-hotkey: bind_shortcuts failed: {err}");
      let _ = release_held(&held, &tx);
      close_session(&session).await;
      return SessionOutcome::Failed;
    }
  };

  let Some(label) = extract_dictate_label(response.shortcuts()) else {
    log::info!("linux-hotkey: bind missing trigger");
    let _ = release_held(&held, &tx);
    close_session(&session).await;
    return SessionOutcome::Declined;
  };

  bound_ok.store(true, Ordering::SeqCst);
  portal::set_hotkey_bound(true);
  portal::update_status(|s| {
    s.session = SessionKind::Wayland;
    s.hotkey = HotkeyStatus::Ready;
    s.hotkey_label = label;
  });
  log::info!("linux-hotkey: bound");

  loop {
    tokio::select! {
      // Press and release arrive on separate streams. When both are waiting,
      // the press must go first: taking the release first would leave the late
      // press held with no release to follow.
      biased;
      msg = activated.next() => {
        let Some(ev) = msg else {
          log::warn!("linux-hotkey: session lost, retrying");
          let _ = release_held(&held, &tx);
          return SessionOutcome::Failed;
        };
        if ev.shortcut_id() == PORTAL_SHORTCUT_ID && !press_held(&held, &tx) {
          let _ = release_held(&held, &tx);
          close_session(&session).await;
          return SessionOutcome::Shutdown;
        }
      }
      msg = deactivated.next() => {
        let Some(ev) = msg else {
          log::warn!("linux-hotkey: session lost, retrying");
          let _ = release_held(&held, &tx);
          return SessionOutcome::Failed;
        };
        if ev.shortcut_id() == PORTAL_SHORTCUT_ID && !release_held(&held, &tx) {
          close_session(&session).await;
          return SessionOutcome::Shutdown;
        }
      }
      msg = shortcuts_changed.next() => {
        let Some(ev) = msg else {
          log::warn!("linux-hotkey: session lost, retrying");
          let _ = release_held(&held, &tx);
          return SessionOutcome::Failed;
        };
        if let Some(label) = extract_dictate_label(ev.shortcuts()) {
          portal::update_status(|s| {
            s.session = SessionKind::Wayland;
            s.hotkey = HotkeyStatus::Ready;
            s.hotkey_label = label;
          });
          log::info!("linux-hotkey: shortcut updated");
        } else {
          log::info!("linux-hotkey: shortcut removed");
          let _ = release_held(&held, &tx);
          close_session(&session).await;
          return SessionOutcome::Declined;
        }
      }
      _ = closed.next() => {
        log::warn!("linux-hotkey: session lost, retrying");
        let _ = release_held(&held, &tx);
        return SessionOutcome::Failed;
      }
      _ = owner_changed.next() => {
        log::warn!("linux-hotkey: session lost, retrying");
        let _ = release_held(&held, &tx);
        return SessionOutcome::Failed;
      }
      _ = portal::hotkey_requested() => {
        log::info!("linux-hotkey: rebind requested");
        let _ = release_held(&held, &tx);
        close_session(&session).await;
        return SessionOutcome::Rebind;
      }
    }
  }
}

async fn run(tx: Sender<HotkeyMsg>) {
  let held = Arc::new(Mutex::new(HeldKeys::default()));
  let bound_ok = Arc::new(AtomicBool::new(false));
  let mut failures: u32 = 0;

  if !portal::hotkey_bound() {
    loop {
      match probe_portal_once().await {
        ProbeOutcome::Available => {
          portal::update_status(|s| {
            s.session = SessionKind::Wayland;
            s.hotkey = HotkeyStatus::Pending;
            s.hotkey_label.clear();
          });
          portal::hotkey_requested().await;
          failures = 0;
          break;
        }
        ProbeOutcome::PortalNotFound => {
          log::info!("linux-hotkey: portal not found, waiting for request");
          portal::update_status(|s| {
            s.session = SessionKind::WaylandUnsupported;
            s.hotkey = HotkeyStatus::Unavailable;
            s.hotkey_label.clear();
          });
          portal::hotkey_requested().await;
          failures = 0;
          break;
        }
        ProbeOutcome::Failed => {
          failures = failures.saturating_add(1);
          match reconnect_delay(failures) {
            Some(delay) => {
              if wait_with_request(delay).await {
                failures = 0;
                break;
              }
            }
            None => {
              log::warn!("linux-hotkey: portal unavailable after retries");
              portal::update_status(|s| {
                s.session = SessionKind::Wayland;
                s.hotkey = HotkeyStatus::Unavailable;
                s.hotkey_label.clear();
              });
              portal::hotkey_requested().await;
              failures = 0;
              break;
            }
          }
        }
      }
    }
  }

  loop {
    bound_ok.store(false, Ordering::SeqCst);
    let outcome = match portal::spawn(run_session(
      tx.clone(),
      Arc::clone(&held),
      Arc::clone(&bound_ok),
    ))
    .await
    {
      Ok(outcome) => outcome,
      Err(err) => {
        if err.is_panic() {
          log::warn!("linux-hotkey: session task panicked");
        } else {
          log::warn!("linux-hotkey: session task failed");
        }
        SessionOutcome::Failed
      }
    };

    // Release any held keys even if the session task panicked.
    if !release_held(&held, &tx) {
      return;
    }

    if bound_ok.load(Ordering::SeqCst) {
      failures = 0;
    }

    match outcome {
      SessionOutcome::Shutdown => return,
      SessionOutcome::Rebind => {
        failures = 0;
      }
      SessionOutcome::Declined => {
        failures = 0;
        // The next launch must not open the dialog by itself either.
        portal::set_hotkey_bound(false);
        portal::update_status(|s| {
          s.session = SessionKind::Wayland;
          s.hotkey = HotkeyStatus::Declined;
          s.hotkey_label.clear();
        });
        let _ = portal::hotkey_requested().now_or_never();
        portal::hotkey_requested().await;
      }
      SessionOutcome::PortalNotFound => {
        failures = 0;
        portal::update_status(|s| {
          s.session = SessionKind::WaylandUnsupported;
          s.hotkey = HotkeyStatus::Unavailable;
          s.hotkey_label.clear();
        });
        let _ = portal::hotkey_requested().now_or_never();
        portal::hotkey_requested().await;
      }
      SessionOutcome::Failed => {
        portal::update_status(|s| {
          s.session = SessionKind::Wayland;
          s.hotkey = HotkeyStatus::Pending;
          s.hotkey_label.clear();
        });
        failures = failures.saturating_add(1);
        match reconnect_delay(failures) {
          Some(delay) => {
            if wait_with_request(delay).await {
              failures = 0;
            }
          }
          None => {
            log::warn!("linux-hotkey: portal unavailable after retries");
            portal::update_status(|s| {
              s.session = SessionKind::Wayland;
              s.hotkey = HotkeyStatus::Unavailable;
              s.hotkey_label.clear();
            });
            let _ = portal::hotkey_requested().now_or_never();
            portal::hotkey_requested().await;
            failures = 0;
          }
        }
      }
    }
  }
}

pub(super) fn listen(tx: Sender<HotkeyMsg>) {
  if !crate::platform::is_wayland_session() {
    if let Err(error) = rdev::listen(move |event| {
      let key_event = match event.event_type {
        rdev::EventType::KeyPress(key) => Some(KeyEvent::Press(key)),
        rdev::EventType::KeyRelease(key) => Some(KeyEvent::Release(key)),
        _ => None,
      };

      if let Some(key_event) = key_event {
        let _ = tx.send(HotkeyMsg::KeyEvent(key_event, None));
      }
    }) {
      log::error!("global hotkey listener exited: {error:?}");
    }
    return;
  }

  static WAYLAND_RUNNING: AtomicBool = AtomicBool::new(false);
  if WAYLAND_RUNNING.swap(true, Ordering::SeqCst) {
    return;
  }

  struct RunningGuard;
  impl Drop for RunningGuard {
    fn drop(&mut self) {
      WAYLAND_RUNNING.store(false, Ordering::SeqCst);
    }
  }

  let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
  portal::spawn(async move {
    let _running = RunningGuard;
    let _done = done_tx;
    run(tx).await;
  });
  let _ = done_rx.recv();
}

#[cfg(test)]
mod tests {
  use super::super::{Action, HotkeyState, STOP_DEBOUNCE};
  use super::*;
  use std::time::Instant;

  fn key_events_eq(left: &[KeyEvent], right: &[KeyEvent]) -> bool {
    left.len() == right.len()
      && left.iter().zip(right.iter()).all(|(a, b)| match (a, b) {
        (KeyEvent::Press(ka), KeyEvent::Press(kb)) => ka == kb,
        (KeyEvent::Release(ka), KeyEvent::Release(kb)) => ka == kb,
        (KeyEvent::NonModifierPress, KeyEvent::NonModifierPress) => true,
        _ => false,
      })
  }

  fn feed(state: &mut HotkeyState, events: Vec<KeyEvent>, at: Instant) {
    for event in events {
      state.handle_event(event, at);
    }
  }

  #[test]
  fn repeated_activated_counts_once() {
    let shortcut = Shortcut::parse("Ctrl+Shift").unwrap();
    let mut held = HeldKeys::default();
    let first = held.activated(&shortcut);
    assert!(key_events_eq(
      &first,
      &[KeyEvent::Press(Key::ControlLeft), KeyEvent::Press(Key::ShiftLeft)]
    ));
    assert!(held.activated(&shortcut).is_empty());
    assert!(held.activated(&shortcut).is_empty());
  }

  #[test]
  fn deactivated_releases_in_reverse_and_empty_without_press() {
    let mut held = HeldKeys::default();
    assert!(held.deactivated().is_empty());

    let shortcut = Shortcut::parse("Ctrl+Shift").unwrap();
    let _ = held.activated(&shortcut);
    let released = held.deactivated();
    assert!(key_events_eq(
      &released,
      &[KeyEvent::Release(Key::ShiftLeft), KeyEvent::Release(Key::ControlLeft)]
    ));
    assert!(held.deactivated().is_empty());
  }

  #[test]
  fn right_hand_shortcuts_and_ctrl_meta() {
    let mut held = HeldKeys::default();

    let right_ctrl = Shortcut::parse("RightCtrl").unwrap();
    assert!(key_events_eq(
      &held.activated(&right_ctrl),
      &[KeyEvent::Press(Key::ControlRight)]
    ));
    assert!(key_events_eq(
      &held.deactivated(),
      &[KeyEvent::Release(Key::ControlRight)]
    ));

    let right_alt = Shortcut::parse("RightAlt").unwrap();
    assert!(key_events_eq(
      &held.activated(&right_alt),
      &[KeyEvent::Press(Key::AltGr)]
    ));
    assert!(key_events_eq(
      &held.deactivated(),
      &[KeyEvent::Release(Key::AltGr)]
    ));

    let ctrl_meta = Shortcut::parse("Ctrl+Meta").unwrap();
    assert!(key_events_eq(
      &held.activated(&ctrl_meta),
      &[KeyEvent::Press(Key::ControlLeft), KeyEvent::Press(Key::MetaLeft)]
    ));
    assert!(key_events_eq(
      &held.deactivated(),
      &[KeyEvent::Release(Key::MetaLeft), KeyEvent::Release(Key::ControlLeft)]
    ));
  }

  #[test]
  fn hotkey_state_hold_over_500ms_gives_start_then_stop() {
    let shortcut = Shortcut::parse("Ctrl+Shift").unwrap();
    let mut state = HotkeyState::new(shortcut.clone());
    let mut held = HeldKeys::default();
    let start = Instant::now();

    feed(&mut state, held.activated(&shortcut), start);
    assert_eq!(state.drain_actions(), vec![Action::Start]);

    // Portal repeats Activated every ~30 ms while held.
    feed(&mut state, held.activated(&shortcut), start + Duration::from_millis(30));
    assert!(state.drain_actions().is_empty());

    let release_at = start + Duration::from_millis(600);
    feed(&mut state, held.deactivated(), release_at);
    state.handle_tick(release_at + STOP_DEBOUNCE);
    assert_eq!(state.drain_actions(), vec![Action::Stop]);
  }

  #[test]
  fn hotkey_state_two_short_presses_give_start_then_lock() {
    let shortcut = Shortcut::parse("Ctrl+Shift").unwrap();
    let mut state = HotkeyState::new(shortcut.clone());
    let mut held = HeldKeys::default();
    let start = Instant::now();

    feed(&mut state, held.activated(&shortcut), start);
    feed(&mut state, held.deactivated(), start + Duration::from_millis(100));
    feed(&mut state, held.activated(&shortcut), start + Duration::from_millis(250));
    feed(&mut state, held.deactivated(), start + Duration::from_millis(330));
    assert_eq!(state.drain_actions(), vec![Action::Start, Action::Lock(1)]);
  }

  #[test]
  fn hotkey_state_lost_session_during_hold_gives_stop() {
    let shortcut = Shortcut::parse("RightAlt").unwrap();
    let mut state = HotkeyState::new(shortcut.clone());
    let mut held = HeldKeys::default();
    let start = Instant::now();

    feed(&mut state, held.activated(&shortcut), start);
    assert_eq!(state.drain_actions(), vec![Action::Start]);

    // Session ends after > 500 ms hold; listener synthesizes releases.
    let lost_at = start + Duration::from_millis(700);
    feed(&mut state, held.deactivated(), lost_at);
    state.handle_tick(lost_at + STOP_DEBOUNCE);
    assert_eq!(state.drain_actions(), vec![Action::Stop]);
  }

  #[test]
  fn reconnect_delay_sequence_and_end() {
    assert_eq!(reconnect_delay(1), Some(Duration::from_secs(2)));
    assert_eq!(reconnect_delay(2), Some(Duration::from_secs(4)));
    assert_eq!(reconnect_delay(3), Some(Duration::from_secs(8)));
    assert_eq!(reconnect_delay(4), Some(Duration::from_secs(16)));
    assert_eq!(reconnect_delay(5), Some(Duration::from_secs(30)));
    assert_eq!(reconnect_delay(6), Some(Duration::from_secs(30)));
    assert_eq!(reconnect_delay(9), Some(Duration::from_secs(30)));
    assert_eq!(reconnect_delay(10), None);
    assert_eq!(reconnect_delay(11), None);
  }

  #[test]
  fn shortcut_description_follows_ui_language_and_locale_env() {
    assert_eq!(
      shortcut_description("zh", None, None, Some("en_US.UTF-8")),
      "按住说话"
    );
    assert_eq!(
      shortcut_description("zh-CN", None, None, Some("en_US.UTF-8")),
      "按住说话"
    );
    assert_eq!(
      shortcut_description("en", Some("zh_CN.UTF-8"), None, None),
      "Hold to dictate"
    );
    assert_eq!(
      shortcut_description("auto", Some("zh_CN.UTF-8"), None, Some("en_US.UTF-8")),
      "按住说话"
    );
    assert_eq!(
      shortcut_description("auto", Some(""), Some("zh_TW.UTF-8"), Some("en_US.UTF-8")),
      "按住说话"
    );
    assert_eq!(
      shortcut_description("auto", Some("en_US.UTF-8"), Some("zh_CN.UTF-8"), None),
      "Hold to dictate"
    );
    assert_eq!(
      shortcut_description("auto", None, None, Some("zh_CN.UTF-8")),
      "按住说话"
    );
    assert_eq!(
      shortcut_description("auto", None, None, Some("en_US.UTF-8")),
      "Hold to dictate"
    );
    assert_eq!(
      shortcut_description("auto", None, None, None),
      "Hold to dictate"
    );
  }
}

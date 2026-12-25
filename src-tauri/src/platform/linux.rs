//! Platform implementation for Linux.
//!
//! * Clipboard writes and XDG autostart use GTK and desktop entries directly.
//! * Text insertion serializes through a mutex: printable ASCII (plus newline,
//!   carriage return, and tab) goes through `fallback::insert_text` (`enigo`),
//!   while everything else (CJK, emoji, etc.) goes through clipboard-backed
//!   paste (`paste::paste_text`) because XTEST/libxdo drops non-ASCII characters
//!   and stalls the desktop.
//! * All other contract functions delegate to `super::fallback`.

use super::InsertResult;
use anyhow::{anyhow, Context, Result};
use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use gtk::gdk;
use gtk::glib;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

mod paste;
pub mod portal;

// Re-export the remaining platform contract; attach_app_drag_source has no Linux call sites.
#[allow(unused_imports)]
pub use super::fallback::{
  accessibility_granted, accessibility_required, app_bundle_path, attach_app_drag_source,
  focused_window_center, microphone_status, migrate_legacy_login_item,
  open_accessibility_settings, open_microphone_settings, reveal_app_in_finder,
  supports_local_first, watch_app_activation,
};

const AUTOSTART_FILE_NAME: &str = "com.tao.typealoud.desktop";
static INSERT_LOCK: Mutex<()> = Mutex::new(());
static WAYLAND_SESSION: OnceLock<bool> = OnceLock::new();
static FORCED_X11_BACKEND: AtomicBool = AtomicBool::new(false);

fn wayland_session(session_type: Option<&str>, wayland_display: Option<&str>) -> bool {
  if let Some(session) = session_type {
    if session.eq_ignore_ascii_case("x11") {
      return false;
    }
    if session.eq_ignore_ascii_case("wayland") {
      return true;
    }
  }
  wayland_display.is_some_and(|v| !v.is_empty())
}

pub fn is_wayland_session() -> bool {
  *WAYLAND_SESSION.get_or_init(|| {
    let session_type = std::env::var("XDG_SESSION_TYPE").ok();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    wayland_session(session_type.as_deref(), wayland_display.as_deref())
  })
}

fn wants_x11_backend(wayland: bool, display: Option<&str>, gdk_backend: Option<&str>) -> bool {
  wayland
    && display.is_some_and(|v| !v.is_empty())
    && gdk_backend.map_or(true, str::is_empty)
}

pub fn prepare_environment() {
  let wayland = is_wayland_session();
  let display = std::env::var("DISPLAY").ok();
  let gdk_backend = std::env::var("GDK_BACKEND").ok();
  if wants_x11_backend(wayland, display.as_deref(), gdk_backend.as_deref()) {
    // Native Wayland lets the floating prompt steal focus and restricts clipboard access.
    std::env::set_var("GDK_BACKEND", "x11");
    FORCED_X11_BACKEND.store(true, Ordering::SeqCst);
  }
}

pub fn open_url(url: &str) -> Result<()> {
  let mut cmd = std::process::Command::new("xdg-open");
  cmd.arg(url);
  if FORCED_X11_BACKEND.load(Ordering::SeqCst) {
    // Do not force child browsers onto XWayland just because we set it for ourselves.
    cmd.env_remove("GDK_BACKEND");
  }
  cmd.status()?;
  Ok(())
}

pub(super) fn on_main_cancellable<T: Send + 'static>(
  timeout: Duration,
  f: impl FnOnce(&Arc<AtomicBool>) -> T + Send + 'static,
  on_late: impl FnOnce(T) + Send + 'static,
) -> Result<T> {
  if gtk::is_initialized_main_thread() {
    let cancelled = Arc::new(AtomicBool::new(false));
    return Ok(f(&cancelled));
  }

  // Do NOT use MainContext::invoke: when no thread owns the context at that
  // instant it runs the closure on the calling worker thread, and GTK then
  // panics. idle_source_new always dispatches on the main context loop.
  let started = Arc::new(AtomicBool::new(false));
  let started_flag = Arc::clone(&started);
  let cancelled = Arc::new(AtomicBool::new(false));
  let cancelled_flag = Arc::clone(&cancelled);
  let delivered = Arc::new(AtomicBool::new(false));
  let delivered_flag = Arc::clone(&delivered);
  let (tx, rx) = mpsc::sync_channel(1);
  let mut task = Some(f);
  let mut late_cleanup = Some(on_late);

  let source = glib::idle_source_new(None, glib::Priority::DEFAULT, move || {
    // If the wait timed out before starting, the closure must not run later.
    if !started_flag.swap(true, Ordering::SeqCst) {
      if let Some(f) = task.take() {
        let value = f(&cancelled_flag);
        if !delivered_flag.swap(true, Ordering::SeqCst) {
          let _ = tx.send(value);
        } else if let Some(cleanup) = late_cleanup.take() {
          cleanup(value);
        }
      }
    }
    glib::ControlFlow::Break
  });
  source.attach(Some(&glib::MainContext::default()));

  match rx.recv_timeout(timeout) {
    Ok(value) => Ok(value),
    Err(error) => {
      started.store(true, Ordering::SeqCst);
      cancelled.store(true, Ordering::SeqCst);
      if delivered.swap(true, Ordering::SeqCst) {
        if let Ok(value) = rx.recv() {
          return Ok(value);
        }
      }
      Err(anyhow!("GTK main-thread dispatch failed: {error}"))
    }
  }
}

pub(super) fn on_main<T: Send + 'static>(
  timeout: Duration,
  f: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
  on_main_cancellable(timeout, move |_| f(), |_| {})
}

fn typeable_ascii(text: &str) -> bool {
  text
    .chars()
    .all(|ch| matches!(ch, ' '..='~' | '\n' | '\r' | '\t'))
}

fn record_err(first_err: &mut Option<String>, res: Result<(), String>) -> bool {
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

fn press_chord_with(
  chord: paste::Chord,
  mut send: impl FnMut(Key, Direction) -> Result<(), String>,
) -> Result<(), String> {
  let mut first_err: Option<String> = None;
  let mut ctrl_pressed = false;
  let mut shift_pressed = false;

  if record_err(&mut first_err, send(Key::Control, Direction::Press)) {
    ctrl_pressed = true;
    if matches!(chord, paste::Chord::CtrlShiftV) {
      shift_pressed = record_err(&mut first_err, send(Key::Shift, Direction::Press));
    }
    if first_err.is_none() {
      record_err(&mut first_err, send(Key::Unicode('v'), Direction::Click));
    }
  }

  // Always attempt every release in reverse order so modifiers never stay stuck.
  if shift_pressed {
    record_err(&mut first_err, send(Key::Shift, Direction::Release));
  }
  if ctrl_pressed {
    record_err(&mut first_err, send(Key::Control, Direction::Release));
  }

  match first_err {
    Some(err) => Err(err),
    None => Ok(()),
  }
}

fn press_x11(chord: paste::Chord) -> Result<(), String> {
  let mut enigo = Enigo::new(&Settings::default()).map_err(|err| err.to_string())?;
  press_chord_with(chord, |key, dir| {
    enigo.key(key, dir).map_err(|err| err.to_string())
  })
}

fn wayland_typeable_ascii(text: &str) -> bool {
  text.chars().all(|ch| matches!(ch, '\x20'..='\x7e'))
}

fn insert_text_wayland(text: &str) -> InsertResult {
  let remote = match portal::run(Duration::from_secs(12), portal::open_for_insert()) {
    Ok(Ok(remote)) => Arc::new(remote),
    Ok(Err(err)) => {
      log::warn!("wayland_insert open_failed reason={}", err.label());
      return InsertResult::Failed;
    }
    Err(_) => {
      log::warn!("wayland_insert open_failed reason=run_error");
      return InsertResult::Failed;
    }
  };

  let result = if wayland_typeable_ascii(text) {
    let timeout = Duration::from_secs(10)
      + Duration::from_millis(25).saturating_mul(text.chars().count() as u32);
    let remote_for_type = Arc::clone(&remote);
    let owned = text.to_string();
    match portal::run(timeout, async move {
      remote_for_type.type_ascii(&owned).await
    }) {
      Ok(Ok(())) => InsertResult::Inserted {
        method: "portal_keysym",
      },
      Ok(Err(_)) => {
        log::warn!("wayland_insert type_ascii_failed");
        InsertResult::Failed
      }
      Err(_) => {
        log::warn!("wayland_insert type_ascii_timed_out");
        InsertResult::Failed
      }
    }
  } else {
    let remote_for_press = Arc::clone(&remote);
    paste::paste_text(text, |chord| {
      let remote_ref = Arc::clone(&remote_for_press);
      match portal::run(Duration::from_secs(2), async move {
        remote_ref.press_chord(chord).await
      }) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(err),
        Err(err) => Err(err.to_string()),
      }
    })
  };

  // Always close the session, even if typing timed out mid-key, so the
  // compositor releases any held keys.
  let remote_for_close = Arc::clone(&remote);
  let _ = portal::run(Duration::from_secs(2), async move {
    remote_for_close.close().await;
  });

  result
}

/// GNOME asks every shown window to take the keyboard focus. The toolkit makes
/// the prompt accept it after its first draw, and dictated text would then land
/// in the prompt instead of the user's window. This handler runs right after
/// the toolkit's own one.
fn keep_prompt_unfocusable(app: &tauri::AppHandle) {
  use gtk::prelude::{GtkWindowExt, WidgetExt};
  use tauri::Manager;
  let Some(Ok(prompt)) = app.get_webview_window("input-prompt").map(|w| w.gtk_window()) else {
    return;
  };
  prompt.connect_draw(|window, _| {
    window.set_accept_focus(false);
    glib::Propagation::Proceed
  });
}

pub fn init(app: &tauri::AppHandle) {
  keep_prompt_unfocusable(app);
  portal::init(app);
  if let Err(err) = sync_autostart_on_init() {
    log::warn!("failed to sync Linux autostart entry: {err}");
  }
}

pub fn insert_text(text: &str, check_focus: bool) -> InsertResult {
  let _guard = INSERT_LOCK
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner());
  if is_wayland_session() {
    return insert_text_wayland(text);
  }
  if typeable_ascii(text) {
    super::fallback::insert_text(text, check_focus)
  } else {
    paste::paste_text(text, press_x11)
  }
}

pub fn copy_to_clipboard(text: &str) -> Result<()> {
  let owned = text.to_string();
  on_main(Duration::from_secs(3), move || {
    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&owned);
  })
}

fn exec_quote(path: &str) -> String {
  let mut quoted = String::with_capacity(path.len() + 2);
  quoted.push('"');
  for ch in path.chars() {
    match ch {
      '"' | '`' | '$' | '\\' => {
        quoted.push('\\');
        quoted.push(ch);
      }
      '%' => quoted.push_str("%%"),
      _ => quoted.push(ch),
    }
  }
  quoted.push('"');
  // The Exec value sits inside a desktop-file string, so backslashes are
  // unescaped once when reading the string and again when parsing Exec.
  quoted.replace('\\', "\\\\")
}

fn autostart_entry(exec: &str) -> Result<String> {
  if exec.is_empty() {
    return Err(anyhow!("autostart executable path is empty"));
  }
  if exec.chars().any(char::is_control) {
    return Err(anyhow!("autostart executable path contains control characters"));
  }
  Ok(format!(
    "[Desktop Entry]\nType=Application\nName=TypeAloud\nExec={}\nIcon=typealoud\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
    exec_quote(exec)
  ))
}

fn write_autostart(dir: &Path, exec: Option<&str>) -> Result<()> {
  let path = dir.join(AUTOSTART_FILE_NAME);
  match exec {
    Some(exec) => {
      let entry = autostart_entry(exec)?;
      crate::settings::atomic_write(&path, &entry)
    }
    None => match std::fs::remove_file(&path) {
      Ok(()) => Ok(()),
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
      Err(err) => Err(err).with_context(|| format!("failed to remove {}", path.display())),
    },
  }
}

fn resolve_exec_path() -> Result<String> {
  if let Some(appimage) = std::env::var_os("APPIMAGE") {
    if !appimage.is_empty() {
      return appimage
        .into_string()
        .map_err(|_| anyhow!("APPIMAGE path is not valid UTF-8"));
    }
  }
  let exe = std::env::current_exe().context("failed to resolve current executable path")?;
  exe
    .into_os_string()
    .into_string()
    .map_err(|_| anyhow!("executable path is not valid UTF-8"))
}

fn portal_desktop_entry(exec: &str) -> Result<String> {
  if exec.is_empty() {
    return Err(anyhow!("desktop entry executable path is empty"));
  }
  if exec.chars().any(char::is_control) {
    return Err(anyhow!("desktop entry executable path contains control characters"));
  }
  Ok(format!(
    "[Desktop Entry]\nType=Application\nName=TypeAloud\nExec={}\nIcon=typealoud\nTerminal=false\nNoDisplay=true\n",
    exec_quote(exec)
  ))
}

fn ensure_desktop_entry_at(path: &Path, appimage: Option<&str>) -> Result<bool> {
  let Some(exec) = appimage.filter(|v| !v.is_empty()) else {
    return Ok(false);
  };
  let desired = portal_desktop_entry(exec)?;
  if std::fs::read_to_string(path).ok().as_deref() == Some(desired.as_str()) {
    return Ok(false);
  }
  crate::settings::atomic_write(path, &desired)?;
  Ok(true)
}

fn ensure_desktop_entry() -> bool {
  let Some(data_dir) = dirs::data_dir() else {
    return false;
  };
  let appimage = std::env::var("APPIMAGE").ok();
  let path = data_dir.join("applications").join(AUTOSTART_FILE_NAME);
  match ensure_desktop_entry_at(&path, appimage.as_deref()) {
    Ok(wrote) => wrote,
    Err(err) => {
      log::warn!("failed to write AppImage desktop entry: {err}");
      false
    }
  }
}

fn autostart_dir() -> Result<std::path::PathBuf> {
  Ok(
    dirs::config_dir()
      .ok_or_else(|| anyhow!("cannot determine XDG config directory"))?
      .join("autostart"),
  )
}

fn ensure_autostart_if_missing(dir: &Path, enabled: bool, exec: &str) -> Result<()> {
  if !enabled {
    return Ok(());
  }
  let path = dir.join(AUTOSTART_FILE_NAME);
  // symlink_metadata does not follow targets, so a dangling symlink counts as existing.
  match std::fs::symlink_metadata(&path) {
    Ok(_) => return Ok(()),
    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
    Err(err) => return Err(err).with_context(|| format!("failed to inspect {}", path.display())),
  }
  write_autostart(dir, Some(exec))
}

fn sync_autostart_on_init() -> Result<()> {
  let config = crate::settings::read_config()?;
  if !config.auto_launch {
    return Ok(());
  }
  let dir = autostart_dir()?;
  let exec = resolve_exec_path()?;
  ensure_autostart_if_missing(&dir, config.auto_launch, &exec)
}

pub fn set_auto_launch(enabled: bool) -> Result<()> {
  let dir = autostart_dir()?;
  if enabled {
    let exec = resolve_exec_path()?;
    write_autostart(&dir, Some(&exec))
  } else {
    write_autostart(&dir, None)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn exec_quote_escapes_desktop_exec_and_string_rules() {
    assert_eq!(exec_quote("/usr/bin/typealoud"), "\"/usr/bin/typealoud\"");
    assert_eq!(
      exec_quote("/opt/Type Aloud/typealoud"),
      "\"/opt/Type Aloud/typealoud\""
    );
    assert_eq!(exec_quote("/tmp/a\"b"), "\"/tmp/a\\\\\"b\"");
    assert_eq!(exec_quote("/tmp/a$b"), "\"/tmp/a\\\\$b\"");
    assert_eq!(exec_quote("/tmp/a\\b"), "\"/tmp/a\\\\\\\\b\"");
    assert_eq!(exec_quote("/tmp/a%b"), "\"/tmp/a%%b\"");
    assert_eq!(exec_quote("/tmp/a`b"), "\"/tmp/a\\\\`b\"");
  }

  #[test]
  fn autostart_entry_rejects_control_characters_and_formats_desktop_file() {
    assert!(autostart_entry("/tmp/typealoud\nExec=evil").is_err());
    assert!(autostart_entry("/tmp/typealoud\r").is_err());
    assert!(autostart_entry("/tmp/typealoud\0").is_err());
    assert!(autostart_entry("/tmp/typealoud\t").is_err());
    assert!(autostart_entry("").is_err());

    let entry = autostart_entry("/opt/Type Aloud/typealoud").unwrap();
    assert_eq!(
      entry,
      "[Desktop Entry]\nType=Application\nName=TypeAloud\nExec=\"/opt/Type Aloud/typealoud\"\nIcon=typealoud\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    );
  }

  #[test]
  fn write_autostart_writes_and_removes_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let autostart_dir = dir.path().join("autostart");
    let desktop_file = autostart_dir.join(AUTOSTART_FILE_NAME);

    write_autostart(&autostart_dir, Some("/usr/bin/typealoud")).unwrap();
    assert!(desktop_file.exists());
    let contents = std::fs::read_to_string(&desktop_file).unwrap();
    assert!(contents.contains("Exec=\"/usr/bin/typealoud\""));

    write_autostart(&autostart_dir, None).unwrap();
    assert!(!desktop_file.exists());

    // Removing a missing file succeeds.
    write_autostart(&autostart_dir, None).unwrap();
    assert!(!desktop_file.exists());
  }

  #[test]
  fn typeable_ascii_accepts_printable_ascii_and_whitespace_only() {
    assert!(typeable_ascii("Hello, TypeAloud 123! ~"));
    assert!(typeable_ascii("Line 1\nLine 2\r\n\tIndented"));
    assert!(typeable_ascii(""));
    assert!(!typeable_ascii("你好世界"));
    assert!(!typeable_ascii("Hello 🎙️"));
    assert!(!typeable_ascii("“curly quotes”"));
  }

  #[test]
  fn press_chord_with_releases_in_reverse_order_even_on_errors() {
    let mut events = Vec::new();
    let res = press_chord_with(paste::Chord::CtrlShiftV, |key, dir| {
      events.push((key, dir));
      if key == Key::Unicode('v') {
        Err("click failed".into())
      } else if key == Key::Shift && dir == Direction::Release {
        Err("shift release failed".into())
      } else {
        Ok(())
      }
    });
    assert_eq!(res, Err("click failed".into()));
    assert_eq!(
      events,
      vec![
        (Key::Control, Direction::Press),
        (Key::Shift, Direction::Press),
        (Key::Unicode('v'), Direction::Click),
        (Key::Shift, Direction::Release),
        (Key::Control, Direction::Release),
      ]
    );
  }

  #[test]
  fn wayland_session_detects_wayland_and_respects_x11_override() {
    assert!(wayland_session(Some("wayland"), None));
    assert!(wayland_session(Some("Wayland"), None));
    assert!(wayland_session(Some("WAYLAND"), Some("")));
    assert!(wayland_session(None, Some("wayland-0")));
    assert!(wayland_session(Some(""), Some("wayland-0")));
    assert!(wayland_session(Some("tty"), Some("wayland-1")));

    assert!(!wayland_session(Some("x11"), None));
    assert!(!wayland_session(Some("x11"), Some("wayland-0")));
    assert!(!wayland_session(Some("X11"), Some("wayland-0")));
    assert!(!wayland_session(None, None));
    assert!(!wayland_session(None, Some("")));
    assert!(!wayland_session(Some(""), Some("")));
    assert!(!wayland_session(Some("mir"), None));
  }

  #[test]
  fn wants_x11_backend_requires_wayland_display_and_unset_gdk_backend() {
    assert!(wants_x11_backend(true, Some(":0"), None));
    assert!(wants_x11_backend(true, Some(":0"), Some("")));

    assert!(!wants_x11_backend(false, Some(":0"), None));
    assert!(!wants_x11_backend(false, Some(":0"), Some("")));
    assert!(!wants_x11_backend(true, None, None));
    assert!(!wants_x11_backend(true, Some(""), None));
    assert!(!wants_x11_backend(true, Some(":0"), Some("wayland")));
    assert!(!wants_x11_backend(true, Some(":0"), Some("x11")));
  }

  #[test]
  fn ensure_desktop_entry_at_writes_once_and_rewrites_on_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("applications").join(AUTOSTART_FILE_NAME);

    assert!(!ensure_desktop_entry_at(&path, None).unwrap());
    assert!(!ensure_desktop_entry_at(&path, Some("")).unwrap());
    assert!(!path.exists());

    assert!(ensure_desktop_entry_at(&path, Some("/tmp/TypeAloud.AppImage")).unwrap());
    let first = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
      first,
      "[Desktop Entry]\nType=Application\nName=TypeAloud\nExec=\"/tmp/TypeAloud.AppImage\"\nIcon=typealoud\nTerminal=false\nNoDisplay=true\n"
    );

    // Identical content reports unchanged without rewriting.
    assert!(!ensure_desktop_entry_at(&path, Some("/tmp/TypeAloud.AppImage")).unwrap());

    // Changed AppImage path rewrites the desktop file.
    assert!(ensure_desktop_entry_at(&path, Some("/opt/New Dir/TypeAloud.AppImage")).unwrap());
    let second = std::fs::read_to_string(&path).unwrap();
    assert!(second.contains("Exec=\"/opt/New Dir/TypeAloud.AppImage\""));
  }

  #[test]
  fn wayland_typeable_ascii_accepts_single_line_printable_ascii_only() {
    assert!(wayland_typeable_ascii("Hello, TypeAloud 123! ~"));
    assert!(wayland_typeable_ascii(""));
    assert!(!wayland_typeable_ascii("Line 1\nLine 2"));
    assert!(!wayland_typeable_ascii("Line 1\r"));
    assert!(!wayland_typeable_ascii("Tab\there"));
    assert!(!wayland_typeable_ascii("你好"));
    assert!(!wayland_typeable_ascii("Hello 🎙️"));
  }

  #[test]
  fn ensure_autostart_if_missing_handles_enabled_existing_and_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let autostart_dir = dir.path().join("autostart");
    let desktop_file = autostart_dir.join(AUTOSTART_FILE_NAME);

    // Setting off + missing: writes nothing.
    ensure_autostart_if_missing(&autostart_dir, false, "/usr/bin/typealoud").unwrap();
    assert!(!desktop_file.exists());

    // Setting on + missing: writes the autostart entry.
    ensure_autostart_if_missing(&autostart_dir, true, "/usr/bin/typealoud").unwrap();
    let written = std::fs::read_to_string(&desktop_file).unwrap();
    assert!(written.contains("Exec=\"/usr/bin/typealoud\""));

    // Setting on + existing (even disabled / different content): leaves untouched.
    let disabled_entry = "[Desktop Entry]\nType=Application\nHidden=true\n";
    std::fs::write(&desktop_file, disabled_entry).unwrap();
    ensure_autostart_if_missing(&autostart_dir, true, "/opt/other/typealoud").unwrap();
    assert_eq!(std::fs::read_to_string(&desktop_file).unwrap(), disabled_entry);

    // Setting on + dangling symlink: leaves untouched.
    std::fs::remove_file(&desktop_file).unwrap();
    std::os::unix::fs::symlink("/nonexistent/target", &desktop_file).unwrap();
    ensure_autostart_if_missing(&autostart_dir, true, "/usr/bin/typealoud").unwrap();
    let meta = std::fs::symlink_metadata(&desktop_file).unwrap();
    assert!(meta.file_type().is_symlink());
    assert_eq!(
      std::fs::read_link(&desktop_file).unwrap(),
      Path::new("/nonexistent/target")
    );
  }
}

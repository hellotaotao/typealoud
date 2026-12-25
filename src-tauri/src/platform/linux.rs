use anyhow::{anyhow, Context, Result};
use gtk::gdk;
use gtk::glib;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

// Re-export the full platform contract; attach_app_drag_source has no Linux call sites.
#[allow(unused_imports)]
pub use super::fallback::{
  accessibility_granted, accessibility_required, app_bundle_path, attach_app_drag_source,
  focused_window_center, insert_text, microphone_status, migrate_legacy_login_item,
  open_accessibility_settings, open_microphone_settings, open_url, reveal_app_in_finder,
  supports_local_first, watch_app_activation,
};

const AUTOSTART_FILE_NAME: &str = "com.tao.typealoud.desktop";

fn on_main<T: Send + 'static>(
  timeout: Duration,
  f: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
  if gtk::is_initialized_main_thread() {
    return Ok(f());
  }

  // Do NOT use MainContext::invoke: when no thread owns the context at that
  // instant it runs the closure on the calling worker thread, and GTK then
  // panics. idle_source_new always dispatches on the main context loop.
  let cancelled = Arc::new(AtomicBool::new(false));
  let cancelled_flag = Arc::clone(&cancelled);
  let (tx, rx) = mpsc::sync_channel(1);
  let mut task = Some(f);

  let source = glib::idle_source_new(None, glib::Priority::DEFAULT, move || {
    // If the wait timed out, the closure must not run later.
    if !cancelled_flag.swap(true, Ordering::SeqCst) {
      if let Some(f) = task.take() {
        let _ = tx.send(f());
      }
    }
    glib::ControlFlow::Break
  });
  source.attach(Some(&glib::MainContext::default()));

  match rx.recv_timeout(timeout) {
    Ok(value) => Ok(value),
    Err(error) => {
      cancelled.store(true, Ordering::SeqCst);
      Err(anyhow!("GTK main-thread dispatch failed: {error}"))
    }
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

pub fn set_auto_launch(enabled: bool) -> Result<()> {
  let dir = dirs::config_dir()
    .ok_or_else(|| anyhow!("cannot determine XDG config directory"))?
    .join("autostart");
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
}

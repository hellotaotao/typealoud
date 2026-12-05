//! Platform implementation for non-macOS targets (Windows, Linux).
//!
//! * text insertion: synthetic Unicode typing via `enigo` (SendInput on Windows,
//!   XTEST/libxdo on Linux/X11) — layout-independent, no special permission,
//!   works with CJK/emoji.
//! * Accessibility requires no separate grant. Windows microphone observations
//!   are tracked by the command layer; Linux keeps its existing permission stub.
//! * Windows clipboard, microphone Settings and autostart use native APIs
//!   (`windows.rs`); Linux clipboard and autostart remain unwired.
//!
//! Shared by Windows and Linux while their behavior is identical; splits into
//! `windows` / `linux` when Linux needs Wayland-specific handling.

use super::InsertResult;
use anyhow::Result;
#[cfg(not(windows))]
use anyhow::anyhow;
use enigo::{Enigo, Keyboard, Settings};

pub fn accessibility_required() -> bool {
  false
}

pub fn accessibility_granted(_prompt: bool) -> bool {
  true
}

pub fn microphone_status() -> String {
  if cfg!(windows) { "unknown".into() } else { "granted".into() }
}

pub fn open_accessibility_settings() {}

pub fn open_microphone_settings() -> Result<()> {
  #[cfg(windows)]
  return super::windows::open_microphone_settings();
  #[cfg(not(windows))]
  Ok(())
}

pub fn reveal_app_in_finder() {}

/// Non-macOS platforms have no Accessibility grant, so there is no drag cloud either.
pub fn app_bundle_path() -> Option<std::path::PathBuf> {
  None
}

/// No drag cloud off macOS.
pub fn attach_app_drag_source(_ns_view: *mut std::ffi::c_void) -> bool {
  false
}

pub fn copy_to_clipboard(text: &str) -> Result<()> {
  #[cfg(windows)]
  return super::windows::copy_to_clipboard(text);
  #[cfg(not(windows))]
  {
    let _ = text;
    Err(anyhow!("Clipboard write is not supported on this platform"))
  }
}

const INSERT_CHUNK_CHARS: usize = 20;
const INSERT_PAUSE_BETWEEN_CHUNKS: std::time::Duration = std::time::Duration::from_millis(5);

fn text_chunks(text: &str, max_chars: usize) -> Vec<&str> {
  if text.is_empty() || max_chars == 0 {
    return Vec::new();
  }
  let mut chunks = Vec::new();
  let mut start = 0;
  let mut count = 0;
  for (idx, _) in text.char_indices() {
    if count == max_chars {
      chunks.push(&text[start..idx]);
      start = idx;
      count = 0;
    }
    count += 1;
  }
  if start < text.len() {
    chunks.push(&text[start..]);
  }
  chunks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusTarget {
  Unsupported,
  None,
  Window(usize),
}

fn insert_chunks_with<F, G>(
  text: &str,
  mut send_chunk: F,
  mut current_target: G,
  pause: std::time::Duration,
) -> InsertResult
where
  F: FnMut(&str) -> Result<(), String>,
  G: FnMut() -> FocusTarget,
{
  let initial_target = current_target();
  if initial_target == FocusTarget::None {
    log::warn!("no foreground window at insertion start; aborting");
    return InsertResult::Failed;
  }
  let mut chunks = text_chunks(text, INSERT_CHUNK_CHARS).into_iter().enumerate().peekable();
  while let Some((index, chunk)) = chunks.next() {
    if index > 0 {
      if let FocusTarget::Window(expected) = initial_target {
        if current_target() != FocusTarget::Window(expected) {
          log::warn!("foreground window changed mid-insertion; aborting remaining chunks");
          return InsertResult::Failed;
        }
      }
    }
    if let Err(error) = send_chunk(chunk) {
      log::warn!("enigo text insertion failed: {error}");
      return InsertResult::Failed;
    }
    if chunks.peek().is_some() && !pause.is_zero() {
      std::thread::sleep(pause);
    }
  }
  InsertResult::Inserted {
    method: "enigo_text",
  }
}

pub fn insert_text(text: &str, _check_focus: bool) -> InsertResult {
  // enigo drives SendInput (KEYEVENTF_UNICODE) on Windows and XTEST/libxdo on
  // Linux/X11 — layout-independent Unicode, so CJK/emoji go through. No special
  // permission needed. On any failure the transcription is still in History, so
  // report Failed and let the prompt offer the manual "Copy" affordance.
  let mut enigo = match Enigo::new(&Settings::default()) {
    Ok(enigo) => enigo,
    Err(error) => {
      log::warn!("failed to initialize enigo for text insertion: {error}");
      return InsertResult::Failed;
    }
  };
  let current_target = || -> FocusTarget {
    #[cfg(windows)]
    {
      super::windows::foreground_window_id().map_or(FocusTarget::None, FocusTarget::Window)
    }
    #[cfg(not(windows))]
    {
      FocusTarget::Unsupported
    }
  };
  insert_chunks_with(
    text,
    |chunk| enigo.text(chunk).map_err(|error| error.to_string()),
    current_target,
    INSERT_PAUSE_BETWEEN_CHUNKS,
  )
}

pub fn focused_window_center() -> Option<(f64, f64)> {
  #[cfg(windows)]
  return super::windows::focused_window_center();
  #[cfg(not(windows))]
  // Linux/X11: _NET_ACTIVE_WINDOW is not wired up yet; the caller falls back
  // to the mouse pointer, which already puts the prompt on the right screen.
  None
}

pub fn set_auto_launch(enabled: bool) -> Result<()> {
  #[cfg(windows)]
  return super::windows::set_auto_launch(enabled);
  #[cfg(not(windows))]
  {
    let _ = enabled;
    Ok(())
  }
}

/// No login item exists off macOS, so there is nothing to carry over.
pub fn migrate_legacy_login_item(_legacy_label: &str) {}

/// No activation hook off macOS. Windows and Linux both keep a taskbar entry
/// that restores the window, so there is no "frontmost with nothing on screen"
/// state to rescue the user from.
pub fn watch_app_activation(_on_activate: super::ActivationCallback) {}

pub fn supports_local_first() -> bool {
  // Local-first is the product policy on every supported desktop platform.
  // Engine-specific availability remains gated separately by each backend.
  true
}

/// Open an http(s) URL in the default browser.
pub fn open_url(url: &str) -> Result<()> {
  #[cfg(windows)]
  return super::windows::open_url(url);
  #[cfg(not(windows))]
  {
    std::process::Command::new("xdg-open").arg(url).status()?;
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::{insert_chunks_with, text_chunks, FocusTarget, InsertResult};

  #[test]
  fn text_chunks_splits_unicode_on_char_boundaries() {
    assert!(text_chunks("", 20).is_empty());
    let sample = "你好TypeAloud🎙️测试一段超过二十个字符的文本";
    let chunks = text_chunks(sample, 20);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].chars().count(), 20);
    assert_eq!(chunks.concat(), sample);
  }

  #[test]
  fn insert_chunks_aborts_when_windows_has_no_initial_foreground_window() {
    let sample = "你好TypeAloud🎙️测试一段超过二十个字符的文本";
    let mut sent = Vec::new();
    let mut calls = 0usize;
    let result = insert_chunks_with(
      sample,
      |chunk| {
        sent.push(chunk.to_string());
        Ok(())
      },
      || {
        calls += 1;
        if calls == 1 { FocusTarget::None } else { FocusTarget::Window(200) }
      },
      std::time::Duration::ZERO,
    );
    assert!(matches!(result, InsertResult::Failed));
    assert!(sent.is_empty());
  }

  #[test]
  fn insert_chunks_aborts_when_foreground_window_changes() {
    let sample = "你好TypeAloud🎙️测试一段超过二十个字符的文本";
    let mut sent = Vec::new();
    let mut calls = 0usize;
    let result = insert_chunks_with(
      sample,
      |chunk| {
        sent.push(chunk.to_string());
        Ok(())
      },
      || {
        calls += 1;
        FocusTarget::Window(if calls <= 1 { 100 } else { 200 })
      },
      std::time::Duration::ZERO,
    );
    assert!(matches!(result, InsertResult::Failed));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].chars().count(), 20);
  }

  #[test]
  fn insert_chunks_completes_when_target_is_unchanged() {
    let sample = "你好TypeAloud🎙️测试一段超过二十个字符的文本";
    let mut sent = Vec::new();
    let result = insert_chunks_with(
      sample,
      |chunk| {
        sent.push(chunk.to_string());
        Ok(())
      },
      || FocusTarget::Window(100),
      std::time::Duration::ZERO,
    );
    assert!(matches!(result, InsertResult::Inserted { method: "enigo_text" }));
    assert_eq!(sent.concat(), sample);
  }

  #[test]
  fn insert_chunks_completes_when_focus_tracking_is_unsupported() {
    let sample = "你好TypeAloud🎙️测试一段超过二十个字符的文本";
    let mut sent = Vec::new();
    let result = insert_chunks_with(
      sample,
      |chunk| {
        sent.push(chunk.to_string());
        Ok(())
      },
      || FocusTarget::Unsupported,
      std::time::Duration::ZERO,
    );
    assert!(matches!(result, InsertResult::Inserted { method: "enigo_text" }));
    assert_eq!(sent.concat(), sample);
  }
}

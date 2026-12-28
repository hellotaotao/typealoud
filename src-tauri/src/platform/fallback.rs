//! Platform implementation for non-macOS targets (Windows, Linux).
//!
//! * text insertion: synthetic Unicode typing via `enigo` (SendInput on Windows,
//!   XTEST/libxdo on Linux/X11) — layout-independent, no special permission,
//!   works with CJK/emoji. Windows 11's Notepad is the exception: see
//!   `windows::replace_selection_in_late_reading_box`.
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
use enigo::{Direction, Enigo, Key, Keyboard, Settings};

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
  #[cfg_attr(windows, allow(dead_code))]
  Unsupported,
  #[cfg_attr(not(windows), allow(dead_code))]
  None,
  #[cfg_attr(not(windows), allow(dead_code))]
  Window(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InsertStep<'a> {
  Text(&'a str),
  Return,
  Tab,
}

fn push_plain_run<'a>(steps: &mut Vec<InsertStep<'a>>, run: &'a str, max_chars: usize) {
  for chunk in text_chunks(run, max_chars) {
    steps.push(InsertStep::Text(chunk));
  }
}

/// Split `text` into bounded `Text` chunks plus explicit `Return` / `Tab` key
/// steps. `enigo 0.3.0`'s Windows `Enigo::text()` lacks `continue` after
/// queuing `Key::Return` / `Key::Tab` / ignoring `\r`, so passing `\n` or `\t`
/// to `enigo.text()` sends both the virtual key and a Unicode char event,
/// doubling newlines and tabs in multiline editors.
fn insert_steps(text: &str, max_chars: usize) -> Vec<InsertStep<'_>> {
  if text.is_empty() || max_chars == 0 {
    return Vec::new();
  }
  let mut steps = Vec::new();
  let mut run_start = 0;
  let mut chars = text.char_indices().peekable();
  while let Some((idx, ch)) = chars.next() {
    let step = match ch {
      '\r' => {
        if matches!(chars.peek(), Some((_, '\n'))) {
          chars.next();
        }
        Some(InsertStep::Return)
      }
      '\n' => Some(InsertStep::Return),
      '\t' => Some(InsertStep::Tab),
      '\0' => None,
      _ => continue,
    };
    if run_start < idx {
      push_plain_run(&mut steps, &text[run_start..idx], max_chars);
    }
    if let Some(step) = step {
      steps.push(step);
    }
    run_start = chars.peek().map_or(text.len(), |&(next_idx, _)| next_idx);
  }
  if run_start < text.len() {
    push_plain_run(&mut steps, &text[run_start..], max_chars);
  }
  steps
}

fn insert_steps_with<F, G>(
  text: &str,
  mut send_step: F,
  mut current_target: G,
  pause: std::time::Duration,
) -> InsertResult
where
  F: FnMut(InsertStep<'_>) -> Result<(), String>,
  G: FnMut() -> FocusTarget,
{
  let initial_target = current_target();
  if initial_target == FocusTarget::None {
    log::warn!("no foreground window at insertion start; aborting");
    return InsertResult::Failed;
  }
  let mut steps = insert_steps(text, INSERT_CHUNK_CHARS).into_iter().enumerate().peekable();
  while let Some((index, step)) = steps.next() {
    if index > 0 {
      if let FocusTarget::Window(expected) = initial_target {
        if current_target() != FocusTarget::Window(expected) {
          log::warn!("foreground window changed mid-insertion; aborting remaining steps");
          return InsertResult::Failed;
        }
      }
    }
    if let Err(error) = send_step(step) {
      log::warn!("enigo text insertion failed: {error}");
      return InsertResult::Failed;
    }
    if steps.peek().is_some() && !pause.is_zero() {
      std::thread::sleep(pause);
    }
  }
  InsertResult::Inserted {
    method: "enigo_text",
  }
}

pub fn insert_text(text: &str, _check_focus: bool) -> InsertResult {
  // Windows 11's Notepad garbles typed text, so its text box gets the whole
  // text in one message instead.
  #[cfg(windows)]
  match super::windows::replace_selection_in_late_reading_box(text) {
    Some(true) => return InsertResult::Inserted { method: "replace_selection" },
    Some(false) => return InsertResult::Failed,
    None => {}
  }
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
  insert_steps_with(
    text,
    |step| match step {
      InsertStep::Text(chunk) => enigo.text(chunk),
      InsertStep::Return => enigo.key(Key::Return, Direction::Click),
      InsertStep::Tab => enigo.key(Key::Tab, Direction::Click),
    }
    .map_err(|error| error.to_string()),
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
  use super::{insert_steps, insert_steps_with, text_chunks, FocusTarget, InsertResult, InsertStep};

  fn format_steps(steps: &[InsertStep<'_>]) -> String {
    let mut out = String::new();
    for step in steps {
      match step {
        InsertStep::Text(chunk) => out.push_str(chunk),
        InsertStep::Return => out.push('\n'),
        InsertStep::Tab => out.push('\t'),
      }
    }
    out
  }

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
  fn insert_steps_separates_newlines_tabs_and_nulls() {
    assert!(insert_steps("", 20).is_empty());
    assert_eq!(
      insert_steps("你好，TypeAloud！123\n", 20),
      vec![InsertStep::Text("你好，TypeAloud！123"), InsertStep::Return]
    );
    assert_eq!(
      insert_steps("a\r\nb\nc\rd\te\0f", 20),
      vec![
        InsertStep::Text("a"),
        InsertStep::Return,
        InsertStep::Text("b"),
        InsertStep::Return,
        InsertStep::Text("c"),
        InsertStep::Return,
        InsertStep::Text("d"),
        InsertStep::Tab,
        InsertStep::Text("e"),
        InsertStep::Text("f"),
      ]
    );
    assert_eq!(
      insert_steps("\n\n", 20),
      vec![InsertStep::Return, InsertStep::Return]
    );
    let long = "这是一段超过二十个字符的中文和 English 混合测试文本\n第二行\t缩进";
    let steps = insert_steps(long, 20);
    assert!(steps.iter().all(|step| match step {
      InsertStep::Text(chunk) => chunk.chars().count() <= 20 && !chunk.contains(['\r', '\n', '\t', '\0']),
      InsertStep::Return | InsertStep::Tab => true,
    }));
    assert_eq!(format_steps(&steps), long);
  }

  #[test]
  fn insert_steps_aborts_when_windows_has_no_initial_foreground_window() {
    let sample = "你好TypeAloud🎙️测试一段超过二十个字符的文本";
    let mut sent = Vec::new();
    let mut calls = 0usize;
    let result = insert_steps_with(
      sample,
      |step| {
        sent.push(format!("{step:?}"));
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
  fn insert_steps_aborts_when_foreground_window_changes() {
    let sample = "你好TypeAloud🎙️测试一段超过二十个字符的文本";
    let mut sent = Vec::new();
    let mut calls = 0usize;
    let result = insert_steps_with(
      sample,
      |step| {
        sent.push(match step {
          InsertStep::Text(chunk) => chunk.to_string(),
          InsertStep::Return => "\n".to_string(),
          InsertStep::Tab => "\t".to_string(),
        });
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

    // Also abort before a trailing Return step if focus changes after the text chunk.
    let mut sent_before_return = Vec::new();
    let mut calls = 0usize;
    let result = insert_steps_with(
      "hello\n",
      |step| {
        sent_before_return.push(match step {
          InsertStep::Text(chunk) => chunk.to_string(),
          InsertStep::Return => "\n".to_string(),
          InsertStep::Tab => "\t".to_string(),
        });
        Ok(())
      },
      || {
        calls += 1;
        FocusTarget::Window(if calls <= 1 { 100 } else { 200 })
      },
      std::time::Duration::ZERO,
    );
    assert!(matches!(result, InsertResult::Failed));
    assert_eq!(sent_before_return, vec!["hello".to_string()]);
  }

  #[test]
  fn insert_steps_completes_when_target_is_unchanged() {
    let sample = "你好TypeAloud🎙️\n测试一段超过二十个字符的文本\t结束";
    let mut sent = Vec::new();
    let result = insert_steps_with(
      sample,
      |step| {
        sent.push(match step {
          InsertStep::Text(chunk) => chunk.to_string(),
          InsertStep::Return => "\n".to_string(),
          InsertStep::Tab => "\t".to_string(),
        });
        Ok(())
      },
      || FocusTarget::Window(100),
      std::time::Duration::ZERO,
    );
    assert!(matches!(result, InsertResult::Inserted { method: "enigo_text" }));
    assert_eq!(sent.concat(), sample);
  }

  #[test]
  fn insert_steps_completes_when_focus_tracking_is_unsupported() {
    let sample = "你好TypeAloud🎙️\n测试一段超过二十个字符的文本";
    let mut sent = Vec::new();
    let result = insert_steps_with(
      sample,
      |step| {
        sent.push(match step {
          InsertStep::Text(chunk) => chunk.to_string(),
          InsertStep::Return => "\n".to_string(),
          InsertStep::Tab => "\t".to_string(),
        });
        Ok(())
      },
      || FocusTarget::Unsupported,
      std::time::Duration::ZERO,
    );
    assert!(matches!(result, InsertResult::Inserted { method: "enigo_text" }));
    assert_eq!(sent.concat(), sample);
  }
}

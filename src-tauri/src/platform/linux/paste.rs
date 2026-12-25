use super::{on_main, on_main_cancellable, InsertResult};
use gtk::gdk;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_SAVED_BYTES: usize = 32 * 1024 * 1024;
const SAVE_DEADLINE: Duration = Duration::from_millis(1500);
const SAVE_TIMEOUT: Duration = Duration::from_secs(3);
const OWN_TIMEOUT: Duration = Duration::from_secs(2);
const RESTORE_TIMEOUT: Duration = Duration::from_secs(2);
const DESKTOP_SETTLE: Duration = Duration::from_millis(150);
const READ_WINDOW: Duration = Duration::from_millis(400);
const READ_POLL_INTERVAL: Duration = Duration::from_millis(10);
const POST_PASTE_HOLD: Duration = Duration::from_millis(250);

const IGNORED_TARGETS: &[&str] = &[
  "TARGETS",
  "TIMESTAMP",
  "MULTIPLE",
  "SAVE_TARGETS",
  "DELETE",
  "INSERT_SELECTION",
  "INSERT_PROPERTY",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Chord {
  CtrlShiftV,
  CtrlV,
}

impl Chord {
  fn label(self) -> &'static str {
    match self {
      Self::CtrlShiftV => "Ctrl+Shift+V",
      Self::CtrlV => "Ctrl+V",
    }
  }
}

#[derive(Clone)]
struct SavedTarget {
  target: String,
  data_type: String,
  format: i32,
  data: Vec<u8>,
}

enum Saved {
  Contents(Vec<SavedTarget>),
  Empty,
  Skipped,
}

struct OwnershipGuard(Arc<AtomicBool>);

impl Drop for OwnershipGuard {
  fn drop(&mut self) {
    self.0.store(false, Ordering::SeqCst);
  }
}

struct Offer {
  reads: Arc<AtomicU32>,
  owned: Arc<AtomicBool>,
}

#[derive(Debug, PartialEq, Eq)]
enum PasteOutcome {
  Read(Chord),
  NotRead,
  LostClipboard,
  KeysFailed(String),
}

fn targets_to_save(names: &[String]) -> Vec<String> {
  let mut out = Vec::with_capacity(names.len());
  for name in names {
    if IGNORED_TARGETS.contains(&name.as_str()) || out.iter().any(|existing| existing == name) {
      continue;
    }
    out.push(name.clone());
  }
  // An image owner may list heavy uncompressed formats before image/png; read
  // PNG first so it survives the byte budget and deadline.
  if let Some(png_idx) = out.iter().position(|t| t == "image/png") {
    if let Some(first_image_idx) = out.iter().position(|t| t.starts_with("image/")) {
      if first_image_idx < png_idx {
        let png = out.remove(png_idx);
        out.insert(first_image_idx, png);
      }
    }
  }
  out
}

fn save_on_main() -> Saved {
  let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
  let Some(atoms) = clipboard.wait_for_targets() else {
    return Saved::Empty;
  };
  if atoms.is_empty() {
    return Saved::Empty;
  }
  let names: Vec<String> = atoms.into_iter().map(|atom| atom.name().to_string()).collect();
  let targets = targets_to_save(&names);
  if targets.is_empty() {
    return Saved::Skipped;
  }

  let start = Instant::now();
  let mut kept = Vec::with_capacity(targets.len());
  let mut total_bytes: usize = 0;
  let mut dropped_budget = 0usize;
  let mut dropped_deadline = 0usize;
  let mut dropped_missing = 0usize;

  for (idx, target) in targets.iter().enumerate() {
    if idx > 0 && start.elapsed() >= SAVE_DEADLINE {
      dropped_deadline = targets.len() - idx;
      break;
    }
    let atom = gdk::Atom::intern(target);
    let Some(selection) = clipboard.wait_for_contents(&atom) else {
      dropped_missing += 1;
      continue;
    };
    let raw_len = selection.length();
    // GTK returns -1 on failed selection conversion; SelectionData::data() casts
    // length to usize unconditionally, so guard before reading.
    if raw_len < 0 {
      dropped_missing += 1;
      continue;
    }
    let len = raw_len as usize;
    if total_bytes.saturating_add(len) > MAX_SAVED_BYTES {
      dropped_budget += 1;
      continue;
    }
    let data = selection.data();
    total_bytes += data.len();
    kept.push(SavedTarget {
      target: target.clone(),
      data_type: selection.data_type().name().to_string(),
      format: selection.format(),
      data,
    });
  }

  if dropped_budget > 0 || dropped_deadline > 0 || dropped_missing > 0 {
    log::warn!(
      "clipboard_save dropped targets kept={} total={} bytes={} budget={} deadline={} missing={}",
      kept.len(),
      targets.len(),
      total_bytes,
      dropped_budget,
      dropped_deadline,
      dropped_missing
    );
  }

  if kept.is_empty() {
    Saved::Skipped
  } else {
    Saved::Contents(kept)
  }
}

fn own_on_main(text: &str, cancelled: &AtomicBool) -> Option<Offer> {
  if cancelled.load(Ordering::SeqCst) {
    return None;
  }
  let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
  let targets = [
    gtk::TargetEntry::new("text/plain;charset=utf-8", gtk::TargetFlags::empty(), 0),
    gtk::TargetEntry::new("UTF8_STRING", gtk::TargetFlags::empty(), 1),
    gtk::TargetEntry::new("text/plain", gtk::TargetFlags::empty(), 2),
  ];
  let reads = Arc::new(AtomicU32::new(0));
  let owned = Arc::new(AtomicBool::new(true));
  let reads_cb = Arc::clone(&reads);
  let guard = OwnershipGuard(Arc::clone(&owned));
  let bytes = text.as_bytes().to_vec();

  let ok = clipboard.set_with_data(&targets, move |_clipboard, selection_data, _info| {
    let _guard = &guard;
    reads_cb.fetch_add(1, Ordering::SeqCst);
    let target = selection_data.target();
    selection_data.set(&target, 8, &bytes);
  });

  if !ok {
    return None;
  }
  Some(Offer { reads, owned })
}

fn restore_on_main(saved: &Saved, owned: &AtomicBool) {
  if !owned.load(Ordering::SeqCst) {
    return;
  }
  let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
  match saved {
    Saved::Contents(entries) => {
      let target_entries: Vec<gtk::TargetEntry> = entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
          gtk::TargetEntry::new(&entry.target, gtk::TargetFlags::empty(), idx as u32)
        })
        .collect();
      let cloned = entries.clone();
      let ok = clipboard.set_with_data(&target_entries, move |_clipboard, selection_data, info| {
        if let Some(entry) = cloned.get(info as usize) {
          let data_type = gdk::Atom::intern(&entry.data_type);
          selection_data.set(&data_type, entry.format, &entry.data);
        }
      });
      if !ok {
        log::warn!("clipboard_restore failed to set saved targets count={}", entries.len());
      }
    }
    Saved::Empty => {
      clipboard.clear();
    }
    Saved::Skipped => {}
  }
}

fn press_until_read(
  mut press: impl FnMut(Chord) -> Result<(), String>,
  reads: impl Fn() -> u32,
  owned: impl Fn() -> bool,
  mut wait: impl FnMut(Chord) -> bool,
) -> PasteOutcome {
  for chord in [Chord::CtrlShiftV, Chord::CtrlV] {
    if !owned() {
      return PasteOutcome::LostClipboard;
    }
    // Snapshot after the desktop settle period so its own probe read does not
    // count as an application paste.
    let baseline = reads();
    if let Err(err) = press(chord) {
      return PasteOutcome::KeysFailed(err);
    }
    loop {
      if reads() > baseline {
        return PasteOutcome::Read(chord);
      }
      if !owned() {
        return PasteOutcome::LostClipboard;
      }
      if !wait(chord) {
        break;
      }
    }
  }
  PasteOutcome::NotRead
}

pub(super) fn paste_text(
  text: &str,
  press: impl FnMut(Chord) -> Result<(), String>,
) -> InsertResult {
  let start = Instant::now();
  let chars = text.chars().count();

  let saved = match on_main(SAVE_TIMEOUT, save_on_main) {
    Ok(saved) => saved,
    Err(err) => {
      log::warn!("clipboard_paste save timed out; treating as skipped: {err}");
      Saved::Skipped
    }
  };
  let saved = Arc::new(saved);

  let owned_text = text.to_string();
  let saved_late = Arc::clone(&saved);
  let offer = match on_main_cancellable(
    OWN_TIMEOUT,
    move |cancelled| own_on_main(&owned_text, cancelled),
    move |maybe_offer| {
      if let Some(offer) = maybe_offer {
        restore_on_main(&saved_late, &offer.owned);
      }
    },
  ) {
    Ok(Some(offer)) => offer,
    Ok(None) => {
      log::warn!(
        "clipboard_paste failed reason=own_rejected chars={} elapsed_ms={}",
        chars,
        start.elapsed().as_millis()
      );
      return InsertResult::Failed;
    }
    Err(err) => {
      log::warn!(
        "clipboard_paste failed reason=own_timeout chars={} elapsed_ms={} err={err}",
        chars,
        start.elapsed().as_millis()
      );
      return InsertResult::Failed;
    }
  };

  std::thread::sleep(DESKTOP_SETTLE);

  let mut chord_start: Option<(Chord, Instant)> = None;
  let outcome = press_until_read(
    press,
    || offer.reads.load(Ordering::SeqCst),
    || offer.owned.load(Ordering::SeqCst),
    |chord| {
      let started = match chord_start {
        Some((prev, when)) if prev == chord => when,
        _ => {
          let now = Instant::now();
          chord_start = Some((chord, now));
          now
        }
      };
      if started.elapsed() >= READ_WINDOW {
        return false;
      }
      std::thread::sleep(READ_POLL_INTERVAL);
      true
    },
  );

  if matches!(outcome, PasteOutcome::Read(_)) {
    std::thread::sleep(POST_PASTE_HOLD);
  }

  let saved_restore = Arc::clone(&saved);
  let owned_restore = Arc::clone(&offer.owned);
  if let Err(err) = on_main(RESTORE_TIMEOUT, move || {
    restore_on_main(&saved_restore, &owned_restore);
  }) {
    log::warn!("clipboard_paste restore failed: {err}");
  }

  let reads = offer.reads.load(Ordering::SeqCst);
  let elapsed_ms = start.elapsed().as_millis();
  match outcome {
    PasteOutcome::Read(chord) => {
      log::info!(
        "clipboard_paste ok chord={} reads={} chars={} elapsed_ms={}",
        chord.label(),
        reads,
        chars,
        elapsed_ms
      );
      InsertResult::Inserted {
        method: "clipboard_paste",
      }
    }
    PasteOutcome::NotRead => {
      log::warn!(
        "clipboard_paste failed reason=not_read reads={} chars={} elapsed_ms={}",
        reads,
        chars,
        elapsed_ms
      );
      InsertResult::Failed
    }
    PasteOutcome::LostClipboard => {
      log::warn!(
        "clipboard_paste failed reason=lost_clipboard reads={} chars={} elapsed_ms={}",
        reads,
        chars,
        elapsed_ms
      );
      InsertResult::Failed
    }
    PasteOutcome::KeysFailed(err) => {
      log::warn!(
        "clipboard_paste failed reason=keys_failed reads={} chars={} elapsed_ms={} err={err}",
        reads,
        chars,
        elapsed_ms
      );
      InsertResult::Failed
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::cell::{Cell, RefCell};

  #[test]
  fn targets_to_save_filters_meta_targets_and_puts_png_first_among_images() {
    let input: Vec<String> = [
      "TARGETS",
      "TIMESTAMP",
      "MULTIPLE",
      "SAVE_TARGETS",
      "DELETE",
      "INSERT_SELECTION",
      "INSERT_PROPERTY",
      "text/html",
      "image/bmp",
      "image/jpeg",
      "image/png",
      "UTF8_STRING",
      "image/png",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    assert_eq!(
      targets_to_save(&input),
      vec![
        "text/html",
        "image/png",
        "image/bmp",
        "image/jpeg",
        "UTF8_STRING",
      ]
    );

    let already_first: Vec<String> = ["image/png", "image/jpeg"]
      .into_iter()
      .map(String::from)
      .collect();
    assert_eq!(targets_to_save(&already_first), vec!["image/png", "image/jpeg"]);
  }

  #[test]
  fn press_until_read_succeeds_on_first_chord() {
    let reads = Cell::new(0);
    let pressed = RefCell::new(Vec::new());
    let outcome = press_until_read(
      |chord| {
        pressed.borrow_mut().push(chord);
        reads.set(1);
        Ok(())
      },
      || reads.get(),
      || true,
      |_| false,
    );

    assert_eq!(outcome, PasteOutcome::Read(Chord::CtrlShiftV));
    assert_eq!(*pressed.borrow(), vec![Chord::CtrlShiftV]);
  }

  #[test]
  fn press_until_read_falls_back_to_second_chord() {
    let reads = Cell::new(0);
    let pressed = RefCell::new(Vec::new());
    let polls = Cell::new(0);
    let outcome = press_until_read(
      |chord| {
        pressed.borrow_mut().push(chord);
        Ok(())
      },
      || reads.get(),
      || true,
      |chord| {
        if chord == Chord::CtrlV {
          let next = polls.get() + 1;
          polls.set(next);
          if next == 2 {
            reads.set(1);
          }
          return next < 3;
        }
        false
      },
    );

    assert_eq!(outcome, PasteOutcome::Read(Chord::CtrlV));
    assert_eq!(*pressed.borrow(), vec![Chord::CtrlShiftV, Chord::CtrlV]);
  }

  #[test]
  fn press_until_read_ignores_baseline_read_and_returns_not_read() {
    let pressed = RefCell::new(Vec::new());
    let outcome = press_until_read(
      |chord| {
        pressed.borrow_mut().push(chord);
        Ok(())
      },
      || 1,
      || true,
      |_| false,
    );

    assert_eq!(outcome, PasteOutcome::NotRead);
    assert_eq!(*pressed.borrow(), vec![Chord::CtrlShiftV, Chord::CtrlV]);
  }

  #[test]
  fn press_until_read_stops_on_press_error() {
    let pressed = RefCell::new(Vec::new());
    let outcome = press_until_read(
      |chord| {
        pressed.borrow_mut().push(chord);
        Err("x11 error".into())
      },
      || 0,
      || true,
      |_| false,
    );

    assert_eq!(outcome, PasteOutcome::KeysFailed("x11 error".into()));
    assert_eq!(*pressed.borrow(), vec![Chord::CtrlShiftV]);
  }

  #[test]
  fn press_until_read_stops_when_clipboard_lost_between_chords() {
    let owned = Cell::new(true);
    let pressed = RefCell::new(Vec::new());
    let outcome = press_until_read(
      |chord| {
        pressed.borrow_mut().push(chord);
        Ok(())
      },
      || 0,
      || owned.get(),
      |_| {
        owned.set(false);
        true
      },
    );

    assert_eq!(outcome, PasteOutcome::LostClipboard);
    assert_eq!(*pressed.borrow(), vec![Chord::CtrlShiftV]);
  }

  #[test]
  #[ignore]
  fn x11_paste_round_trip_keeps_the_clipboard() {
    use gtk::prelude::*;
    use std::sync::mpsc;

    gtk::init().expect("gtk init");

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    let view = gtk::TextView::new();
    window.add(&view);
    window.set_default_size(400, 200);
    window.show_all();
    window.present();
    view.grab_focus();

    let ctx = gtk::glib::MainContext::default();
    let pump_for = |duration: Duration| {
      let deadline = Instant::now() + duration;
      while Instant::now() < deadline {
        while ctx.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
      }
    };
    pump_for(Duration::from_millis(150));

    let sample = "你好世界！TypeAloud 语音输入测试 🎙️✨ — 第一行\nSecond line with English, 中文 and emoji 🚀🎉.";
    assert!(sample.chars().count() >= 60);

    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake-png-payload".to_vec();

    for round in 0..20 {
      let buffer = view.buffer().expect("text buffer");
      buffer.set_text("");

      if round < 8 {
        clipboard.set_text("saved-clipboard-text-中文-123");
      } else if round < 14 {
        let targets = [gtk::TargetEntry::new("image/png", gtk::TargetFlags::empty(), 0)];
        let payload = png_bytes.clone();
        assert!(clipboard.set_with_data(&targets, move |_clip, sel, _info| {
          sel.set(&gdk::Atom::intern("image/png"), 8, &payload);
        }));
      } else {
        clipboard.clear();
      }
      pump_for(Duration::from_millis(30));

      let (tx, rx) = mpsc::sync_channel(1);
      let text = sample.to_string();
      let handle = std::thread::spawn(move || {
        let result = paste_text(&text, super::super::press_x11);
        let _ = tx.send(result);
      });

      let result = loop {
        while ctx.iteration(false) {}
        match rx.try_recv() {
          Ok(res) => break res,
          Err(mpsc::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
          Err(mpsc::TryRecvError::Disconnected) => panic!("paste worker disconnected"),
        }
      };
      handle.join().expect("join paste worker");
      pump_for(Duration::from_millis(30));

      assert!(
        matches!(
          result,
          InsertResult::Inserted {
            method: "clipboard_paste"
          }
        ),
        "round {round} failed: {result:?}"
      );

      let pasted = buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .map(|s| s.to_string())
        .unwrap_or_default();
      assert_eq!(pasted, sample, "round {round} text mismatch");

      if round < 8 {
        assert_eq!(
          clipboard.wait_for_text().as_deref(),
          Some("saved-clipboard-text-中文-123"),
          "round {round} text clipboard not restored"
        );
      } else if round < 14 {
        let restored = clipboard
          .wait_for_contents(&gdk::Atom::intern("image/png"))
          .expect("round image/png not restored");
        assert_eq!(restored.data(), png_bytes, "round {round} png mismatch");
      } else {
        assert!(
          clipboard.wait_for_targets().is_none(),
          "round {round} empty clipboard not restored"
        );
      }
    }
  }
}

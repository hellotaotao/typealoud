use super::{HotkeyMsg, KeyEvent};
use std::sync::mpsc::Sender;

pub(super) fn listen(tx: Sender<HotkeyMsg>) {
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
}

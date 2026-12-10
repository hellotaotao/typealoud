//! Observe modifier edges without translating keystrokes or modifying focus.

use super::{HotkeyMsg, Key, KeyEvent};
use std::{cell::RefCell, io, ptr::null_mut, sync::mpsc::Sender};
use windows_sys::Win32::{
  Foundation::{LPARAM, LRESULT, WPARAM},
  System::LibraryLoader::GetModuleHandleW,
  UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

thread_local! {
  // WH_KEYBOARD_LL calls back on the thread that installed it.
  static EVENTS: RefCell<Option<Sender<HotkeyMsg>>> = const { RefCell::new(None) };
}

pub(super) fn listen(tx: Sender<HotkeyMsg>) -> io::Result<()> {
  EVENTS.with(|events| events.replace(Some(tx)));
  let result = run_hook();
  EVENTS.with(|events| events.replace(None));
  result
}

fn run_hook() -> io::Result<()> {
  unsafe {
    let module = GetModuleHandleW(std::ptr::null());
    if module.is_null() { return Err(io::Error::last_os_error()); }
    let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_keyboard), module, 0);
    if hook.is_null() { return Err(io::Error::last_os_error()); }
    let mut message = MSG::default();
    let result = loop {
      match GetMessageW(&mut message, null_mut(), 0, 0) {
        -1 => break Err(io::Error::last_os_error()),
        0 => break Ok(()),
        _ => { DispatchMessageW(&message); }
      }
    };
    UnhookWindowsHookEx(hook);
    result
  }
}

unsafe extern "system" fn on_keyboard(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
  if code == HC_ACTION as i32 {
    let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
    if let Some(event) = keyboard_event(message as u32, key) {
      EVENTS.with(|events| {
        if let Some(tx) = events.borrow().as_ref() {
          let _ = tx.send(HotkeyMsg::KeyEvent(event, None));
        }
      });
    }
  }
  // Unlike rdev's key-name lookup, do not AttachThreadInput to the foreground
  // thread or call ToUnicodeEx here. Apart from touching the foreground input
  // state (including our own WebView2), this work risks a hook timeout.
  unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

fn keyboard_event(message: u32, data: &KBDLLHOOKSTRUCT) -> Option<KeyEvent> {
  let pressed = match message {
    WM_KEYDOWN | WM_SYSKEYDOWN => true,
    WM_KEYUP | WM_SYSKEYUP => false,
    _ => return None,
  };
  let extended = data.flags & LLKHF_EXTENDED != 0;
  let key = match data.vkCode as u16 {
    VK_RCONTROL => Key::ControlRight,
    VK_LCONTROL => Key::ControlLeft,
    VK_CONTROL => if extended { Key::ControlRight } else { Key::ControlLeft },
    VK_RSHIFT => Key::ShiftRight,
    VK_LSHIFT => Key::ShiftLeft,
    VK_SHIFT => if data.scanCode == 0x36 { Key::ShiftRight } else { Key::ShiftLeft },
    VK_RMENU => Key::AltGr,
    VK_LMENU => Key::Alt,
    VK_MENU => if extended { Key::AltGr } else { Key::Alt },
    VK_LWIN => Key::MetaLeft,
    VK_RWIN => Key::MetaRight,
    VK_ESCAPE => Key::Escape,
    _ if pressed => return Some(KeyEvent::NonModifierPress),
    _ => return None,
  };
  Some(if pressed { KeyEvent::Press(key) } else { KeyEvent::Release(key) })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn event(message: u32, vk: u16, scan: u32, flags: u32) -> Option<KeyEvent> {
    keyboard_event(message, &KBDLLHOOKSTRUCT {
      vkCode: u32::from(vk), scanCode: scan, flags, ..Default::default()
    })
  }

  #[test]
  fn windows_hook_preserves_modifier_sides_and_system_key_edges() {
    for (vk, scan, flags, expected) in [
      (VK_LCONTROL, 0, 0, Key::ControlLeft),
      (VK_CONTROL, 0, LLKHF_EXTENDED, Key::ControlRight),
      (VK_RCONTROL, 0, 0, Key::ControlRight),
      (VK_LSHIFT, 0, 0, Key::ShiftLeft),
      (VK_SHIFT, 0x36, 0, Key::ShiftRight),
      (VK_LWIN, 0, 0, Key::MetaLeft),
      (VK_RWIN, 0, 0, Key::MetaRight),
      (VK_LMENU, 0, 0, Key::Alt),
      (VK_MENU, 0, LLKHF_EXTENDED, Key::AltGr),
      (VK_RMENU, 0, 0, Key::AltGr),
    ] {
      assert!(matches!(event(WM_KEYDOWN, vk, scan, flags), Some(KeyEvent::Press(key)) if key == expected));
      assert!(matches!(event(WM_SYSKEYUP, vk, scan, flags), Some(KeyEvent::Release(key)) if key == expected));
    }
  }

  #[test]
  fn windows_hook_reports_escape_and_non_modifier_press_without_text() {
    assert!(matches!(event(WM_KEYDOWN, VK_ESCAPE, 0, 0), Some(KeyEvent::Press(Key::Escape))));
    assert!(matches!(event(WM_SYSKEYDOWN, VK_LEFT, 0, 0), Some(KeyEvent::NonModifierPress)));
    assert!(event(WM_KEYUP, VK_LEFT, 0, 0).is_none());
    assert!(event(WM_MOUSEMOVE, VK_LCONTROL, 0, 0).is_none());
  }
}
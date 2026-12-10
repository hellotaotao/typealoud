// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
  typealoud_lib::run();
}

#[cfg(all(windows, test, feature = "windows-desktop-test"))]
#[test]
#[ignore = "requires a dedicated interactive Windows desktop"]
fn configured_webview_preserves_external_editor() {
  let tmp = tempfile::tempdir().unwrap();
  typealoud_lib::windows_prompt_smoke::run(tmp.path().into());
}

#[cfg(all(windows, test, feature = "windows-desktop-test"))]
#[test]
#[ignore = "requires a dedicated interactive Windows desktop"]
fn practice_webview_receives_global_hotkey() {
  let result = std::env::var_os("TYPEALOUD_NATIVE_PRACTICE_RESULT");
  if let Some(path) = result.clone() {
    std::panic::set_hook(Box::new(move |failure| {
      let _ = std::fs::write(&path, failure.to_string());
    }));
  }
  typealoud_lib::windows_prompt_smoke::run_practice_hotkey();
  if let Some(path) = result { std::fs::write(path, "passed").unwrap(); }
}

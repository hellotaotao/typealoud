//! Windows-only integration: explicit clipboard copy, privacy Settings,
//! package identity, "Start with system" and the WebView2 runtime check.

/// The StartupTask the MSIX manifest declares (build/msix/AppxManifest.template.xml,
/// filled from scripts/msix-lib.mjs, whose test keeps the two equal).
#[cfg_attr(not(windows), allow(dead_code))]
const STARTUP_TASK_ID: &str = "TypeAloudStartup";

/// Value name under the per-user Run key for the direct (NSIS) install. Tauri's
/// NSIS uninstaller deletes the value named after the product, so keep it equal.
#[cfg(windows)]
const RUN_VALUE_NAME: &str = "TypeAloud";
#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Microsoft's Evergreen Bootstrapper, the small online installer for WebView2.
#[cfg(windows)]
const WEBVIEW2_DOWNLOAD_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

#[cfg(windows)]
fn shell_open(target: &str) -> Result<(), isize> {
  use windows_sys::Win32::UI::Shell::ShellExecuteW;
  use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

  let operation = wide("open");
  let target = wide(target);
  // Launch directly via ShellExecuteW without spawning a console subprocess.
  // Both UTF-16 buffers remain alive and NUL-terminated throughout the call.
  let code = unsafe {
    ShellExecuteW(
      std::ptr::null_mut(),
      operation.as_ptr(),
      target.as_ptr(),
      std::ptr::null(),
      std::ptr::null(),
      SW_SHOWNORMAL,
    )
  } as isize;
  // ShellExecuteW returns a compatibility code, not a real HINSTANCE.
  if code > 32 { Ok(()) } else { Err(code) }
}

#[cfg(windows)]
pub fn open_microphone_settings() -> anyhow::Result<()> {
  shell_open("ms-settings:privacy-microphone")
    .map_err(|code| anyhow::anyhow!(settings_launch_result(code).unwrap_err()))
}

#[cfg(windows)]
pub fn open_url(url: &str) -> anyhow::Result<()> {
  shell_open(url).map_err(|code| anyhow::anyhow!("Failed to open URL (Windows shell code {code})"))
}

fn settings_launch_result(code: isize) -> Result<(), String> {
  // ShellExecuteW returns a compatibility code, not a real HINSTANCE.
  if code > 32 {
    Ok(())
  } else {
    Err(format!("Failed to open microphone Settings (Windows shell code {code})"))
  }
}

/// Whether this process runs with package identity, i.e. was installed from an
/// MSIX (the Microsoft Store build). The same exe ships in the NSIS installer,
/// so this is a runtime check rather than a build flag.
#[cfg(windows)]
pub fn has_package_identity() -> bool {
  use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;

  let mut length = 0u32;
  // A zero-length probe: the return code alone tells packaged from unpackaged.
  let code = unsafe { GetCurrentPackageFullName(&mut length, std::ptr::null_mut()) };
  package_identity_from_code(code)
}

#[cfg(windows)]
pub fn package_family_name() -> Option<String> {
  use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;

  // PACKAGE_FAMILY_NAME_MAX_LENGTH is 64, plus the terminating null.
  let mut name = [0u16; 65];
  let mut length = name.len() as u32;
  let code = unsafe { GetCurrentPackageFamilyName(&mut length, name.as_mut_ptr()) };
  // The returned length counts the terminating null.
  (code == 0 && length > 1).then(|| String::from_utf16_lossy(&name[..length as usize - 1]))
}

fn package_identity_from_code(code: u32) -> bool {
  const ERROR_SUCCESS: u32 = 0;
  const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
  // An unpackaged process gets APPMODEL_ERROR_NO_PACKAGE (15700). Anything
  // unexpected counts as unpackaged, which keeps the self-updater working.
  code == ERROR_INSUFFICIENT_BUFFER || code == ERROR_SUCCESS
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
  text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// "Start with system". The Store package can't write the Run key for its own
/// exe (package files live in a protected folder and the registry write would
/// be virtualized), so it uses the manifest's StartupTask, which also lists it
/// under Task Manager's Startup apps. The direct install uses the Run key.
#[cfg(windows)]
pub fn set_auto_launch(enabled: bool) -> anyhow::Result<()> {
  if has_package_identity() {
    set_startup_task(enabled)
  } else {
    set_run_key(enabled)
  }
}

#[cfg(windows)]
fn startup_task() -> ::windows::core::Result<::windows::ApplicationModel::StartupTask> {
  use ::windows::ApplicationModel::StartupTask;
  StartupTask::GetAsync(&::windows::core::HSTRING::from(STARTUP_TASK_ID))?.join()
}

#[cfg(windows)]
fn set_startup_task(enabled: bool) -> anyhow::Result<()> {
  use anyhow::Context;
  let task = startup_task().context("Failed to find the TypeAloud startup task")?;
  if !enabled {
    return task.Disable().context("Failed to turn off the TypeAloud startup task");
  }
  // A packaged desktop app gets no consent dialog here; the call returns the
  // resulting state, which stays off when the user or a policy turned it off.
  let state = task
    .RequestEnableAsync()
    .and_then(|operation| operation.join())
    .context("Failed to turn on the TypeAloud startup task")?;
  startup_task_outcome(state.0).map_err(anyhow::Error::msg)
}

/// Maps a `Windows.ApplicationModel.StartupTaskState` after an enable request.
#[cfg_attr(not(windows), allow(dead_code))]
fn startup_task_outcome(state: i32) -> Result<(), String> {
  match state {
    // Enabled, EnabledByPolicy
    2 | 4 => Ok(()),
    // DisabledByUser: only the user can turn it back on, in Windows itself.
    1 => Err(
      "TypeAloud is turned off as a startup app in Windows. Turn it on in Settings > Apps > Startup."
        .into(),
    ),
    3 => Err("A Windows policy on this PC keeps TypeAloud from starting with Windows.".into()),
    other => Err(format!("Windows did not turn on the startup task (state {other})")),
  }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn startup_task_state_name(state: i32) -> &'static str {
  match state {
    0 => "disabled",
    1 => "disabledByUser",
    2 => "enabled",
    3 => "disabledByPolicy",
    4 => "enabledByPolicy",
    _ => "unknown",
  }
}

/// Logs the Store package's startup task once at launch. It confirms the
/// manifest declares the task the app looks up (msix.yml waits for this line)
/// and shows when Windows has it in a different state than the setting. The
/// lifecycle target keeps the line in release logs; it holds only fixed labels.
#[cfg(windows)]
pub fn log_startup_task_state() {
  if !has_package_identity() {
    return;
  }
  match startup_task().and_then(|task| task.State()) {
    Ok(state) => log::info!(
      target: "typealoud_lifecycle",
      "autostart:startup-task state={}",
      startup_task_state_name(state.0)
    ),
    Err(error) => log::warn!("autostart:startup-task unavailable error={error}"),
  }
}

/// Which kind of proxy this user's downloads go through, as a fixed label for
/// diagnostics: `env` (HTTPS_PROXY and friends, which win), `manual` (Internet
/// Options' proxy server, which reqwest's system-proxy support follows),
/// `auto_config` (a PAC script, which it does not evaluate) or `none`. Never
/// the address itself.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn proxy_kind(env_set: bool, manual: bool, auto_config: bool) -> &'static str {
  if env_set {
    "env"
  } else if manual {
    "manual"
  } else if auto_config {
    "auto_config"
  } else {
    "none"
  }
}

#[cfg(windows)]
pub fn system_proxy_kind() -> &'static str {
  use windows_sys::Win32::Foundation::ERROR_SUCCESS;
  use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};

  const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
  let key = wide(SETTINGS);
  let dword = |name: &str| -> u32 {
    let name = wide(name);
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let code = unsafe {
      RegGetValueW(
        HKEY_CURRENT_USER,
        key.as_ptr(),
        name.as_ptr(),
        RRF_RT_REG_DWORD,
        std::ptr::null_mut(),
        (&mut value as *mut u32).cast(),
        &mut size,
      )
    };
    if code == ERROR_SUCCESS { value } else { 0 }
  };
  // Only whether a string is there and not empty: its size, never its text.
  let has_text = |name: &str| -> bool {
    let name = wide(name);
    let mut size: u32 = 0;
    let code = unsafe {
      RegGetValueW(
        HKEY_CURRENT_USER,
        key.as_ptr(),
        name.as_ptr(),
        RRF_RT_REG_SZ,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        &mut size,
      )
    };
    code == ERROR_SUCCESS && size > 2
  };
  let env_set = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
    .iter()
    .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
  proxy_kind(env_set, dword("ProxyEnable") != 0 && has_text("ProxyServer"), has_text("AutoConfigURL"))
}

#[cfg(windows)]
fn set_run_key(enabled: bool) -> anyhow::Result<()> {
  use anyhow::Context;
  use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
  use windows_sys::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
  };

  let key = wide(RUN_KEY);
  let name = wide(RUN_VALUE_NAME);
  let code = if enabled {
    let exe = std::env::current_exe().context("Failed to locate TypeAloud.exe")?;
    let command = wide(&run_command(&exe.to_string_lossy()));
    // REG_SZ data is the UTF-16 string including its terminating NUL.
    unsafe {
      RegSetKeyValueW(
        HKEY_CURRENT_USER,
        key.as_ptr(),
        name.as_ptr(),
        REG_SZ,
        command.as_ptr().cast(),
        (command.len() * 2) as u32,
      )
    }
  } else {
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
      ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
      code => code,
    }
  };
  if code != ERROR_SUCCESS {
    anyhow::bail!(
      "Failed to {} the Windows startup entry (error {code})",
      if enabled { "add" } else { "remove" }
    );
  }
  Ok(())
}

/// The Run value: the exe path, quoted because it usually has spaces.
#[cfg_attr(not(windows), allow(dead_code))]
fn run_command(exe: &str) -> String {
  format!("\"{exe}\"")
}

/// Checks for the WebView2 runtime before any window exists. The direct
/// installer bootstraps it, but the Store package can't, and Windows 10 may not
/// have it. Without it the app would exit without a word, so this explains what
/// to install and offers the download. Returns false when the runtime is missing.
#[cfg(windows)]
pub fn ensure_webview2_runtime() -> bool {
  use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
  use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDOK, MB_ICONERROR, MB_OKCANCEL, MB_SETFOREGROUND,
  };

  if wry::webview_version().is_ok_and(|version| webview2_version_usable(&version)) {
    return true;
  }
  let ui_language = crate::settings::read_config()
    .map(|config| config.ui_language)
    .unwrap_or_default();
  let chinese = prefers_chinese(&ui_language, unsafe { GetUserDefaultUILanguage() });
  let script = crate::chinese_script::for_interface(&ui_language);
  let text = wide(&crate::chinese_script::convert(missing_webview2_message(chinese), script));
  let caption = wide("TypeAloud");
  let choice = unsafe {
    MessageBoxW(
      std::ptr::null_mut(),
      text.as_ptr(),
      caption.as_ptr(),
      MB_OKCANCEL | MB_ICONERROR | MB_SETFOREGROUND,
    )
  };
  if choice == IDOK {
    let _ = super::open_url(WEBVIEW2_DOWNLOAD_URL);
  }
  false
}

/// The loader reports an installed runtime as a version such as
/// "131.0.2903.70"; an empty or all-zero version means nothing usable.
#[cfg_attr(not(windows), allow(dead_code))]
fn webview2_version_usable(version: &str) -> bool {
  version.split('.').any(|part| part.trim().parse::<u32>().is_ok_and(|number| number > 0))
}

/// The dialog runs before the web UI, so it follows the same rule as
/// i18n.js: an explicit interface language wins, "auto" follows Windows.
#[cfg_attr(not(windows), allow(dead_code))]
fn prefers_chinese(ui_language: &str, windows_ui_language: u16) -> bool {
  const LANG_CHINESE: u16 = 0x04;
  let setting = ui_language.trim().to_ascii_lowercase();
  if setting.is_empty() || setting == "auto" {
    windows_ui_language & 0x3ff == LANG_CHINESE
  } else {
    setting.starts_with("zh")
  }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn missing_webview2_message(chinese: bool) -> &'static str {
  if chinese {
    "TypeAloud 需要 Microsoft Edge WebView2 运行时，这台电脑上还没有安装。\n\n\
     点「确定」从微软官网下载安装程序，安装完成后重新打开 TypeAloud。"
  } else {
    "TypeAloud needs the Microsoft Edge WebView2 Runtime, which isn't installed on this PC.\n\n\
     Select OK to download the installer from Microsoft, then open TypeAloud again once it's installed."
  }
}

#[cfg(windows)]
pub fn copy_to_clipboard(text: &str) -> anyhow::Result<()> {
  use anyhow::Context;
  let mut clipboard = arboard::Clipboard::new().context("Failed to open Windows clipboard")?;
  clipboard.set_text(text).context("Failed to write text to Windows clipboard")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn rect_center(left: i32, top: i32, right: i32, bottom: i32) -> Option<(f64, f64)> {
  // Windows parks minimized windows near -32000; reject zero/inverted or parked rects.
  if right <= left || bottom <= top || left <= -30_000 || top <= -30_000 {
    return None;
  }
  Some(((left as f64 + right as f64) / 2.0, (top as f64 + bottom as f64) / 2.0))
}

#[cfg(windows)]
pub fn foreground_window_id() -> Option<usize> {
  use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

  let hwnd = unsafe { GetForegroundWindow() };
  (!hwnd.is_null()).then_some(hwnd as usize)
}

/// The text box of Windows 11's Notepad. It is told that a synthetic character
/// arrived and only looks up which one later, so text typed with `SendInput`
/// faster than it keeps up turns into repeats of the latest character
/// ("Hello......").
#[cfg(any(windows, test))]
const LATE_READING_TEXT_BOX: &str = "RichEditD2DPT";

#[cfg(any(windows, test))]
fn reads_typed_text_late(class_name: &str) -> bool {
  class_name == LATE_READING_TEXT_BOX
}

/// Null-terminated UTF-16 for one `EM_REPLACESEL`. A null inside the text would
/// cut it short, so nulls are dropped, as they are when typing.
#[cfg(any(windows, test))]
fn replace_selection_text(text: &str) -> Vec<u16> {
  text.encode_utf16().filter(|&unit| unit != 0).chain(std::iter::once(0)).collect()
}

/// Inserts `text` at the caret in one message when the focused text box can't
/// take typed text reliably (see `LATE_READING_TEXT_BOX`); one undo removes it.
/// `None` means nothing was inserted and the caller should type instead.
/// `Some(false)` means the box did not answer in time: the text may still
/// appear, so typing it as well could insert it twice.
#[cfg(windows)]
pub fn replace_selection_in_late_reading_box(text: &str) -> Option<bool> {
  use windows_sys::Win32::Foundation::{GetLastError, SetLastError, ERROR_TIMEOUT};
  use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetGUIThreadInfo, SendMessageTimeoutW, GUITHREADINFO, SMTO_ABORTIFHUNG,
  };
  const EM_REPLACESEL: u32 = 0x00C2;
  const CAN_UNDO: usize = 1;
  const TIMEOUT_MS: u32 = 3000;

  unsafe {
    let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // Thread 0 is the foreground thread.
    if GetGUIThreadInfo(0, &mut info) == 0 || info.hwndFocus.is_null() {
      return None;
    }
    let mut class = [0u16; 64];
    let length = GetClassNameW(info.hwndFocus, class.as_mut_ptr(), class.len() as i32);
    if length <= 0 || !reads_typed_text_late(&String::from_utf16_lossy(&class[..length as usize])) {
      return None;
    }
    let wide = replace_selection_text(text);
    let mut reply = 0usize;
    SetLastError(0);
    if SendMessageTimeoutW(
      info.hwndFocus,
      EM_REPLACESEL,
      CAN_UNDO,
      wide.as_ptr() as isize,
      SMTO_ABORTIFHUNG,
      TIMEOUT_MS,
      &mut reply,
    ) != 0
    {
      return Some(true);
    }
    let code = GetLastError();
    log::warn!("inserting into the focused text box failed (code {code})");
    // Windows documents 0 as a possible error code for a timeout too.
    if code == ERROR_TIMEOUT || code == 0 { Some(false) } else { None }
  }
}

#[cfg(windows)]
pub fn focused_window_center() -> Option<(f64, f64)> {
  use windows_sys::Win32::Foundation::RECT;
  use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, IsIconic};

  unsafe {
    let hwnd = GetForegroundWindow();
    if hwnd.is_null() || IsIconic(hwnd) != 0 {
      return None;
    }
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect) == 0 {
      return None;
    }
    rect_center(rect.left, rect.top, rect.right, rect.bottom)
  }
}

/// Child processes inherit this mode. Without it Windows shows a system error
/// box for every DLL a child cannot find, and the child waits until each one is
/// closed; with it the child exits at once and the app reports the failure.
#[cfg(windows)]
pub fn disable_missing_dll_boxes() {
  use windows_sys::Win32::System::Diagnostics::Debug::{GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS};
  unsafe { SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS) };
}

#[cfg(windows)]
fn process_job_object() -> Option<windows_sys::Win32::Foundation::HANDLE> {
  use std::sync::OnceLock;
  use windows_sys::Win32::Foundation::CloseHandle;
  use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
  };

  static JOB: OnceLock<Option<usize>> = OnceLock::new();
  let handle = *JOB.get_or_init(|| unsafe {
    let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
    if job.is_null() {
      log::warn!(
        "windows: CreateJobObjectW failed: {}",
        std::io::Error::last_os_error()
      );
      return None;
    }
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = SetInformationJobObject(
      job,
      JobObjectExtendedLimitInformation,
      (&raw const info).cast(),
      std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    );
    if ok == 0 {
      log::warn!(
        "windows: SetInformationJobObject failed: {}",
        std::io::Error::last_os_error()
      );
      CloseHandle(job);
      return None;
    }
    Some(job as usize)
  });
  handle.map(|raw| raw as windows_sys::Win32::Foundation::HANDLE)
}

/// Bind a child process to a job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so
/// force-kills, crashes, or passive updater restarts never leave orphaned workers.
#[cfg(windows)]
pub fn attach_child_to_job(child: &tokio::process::Child) -> bool {
  use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

  let Some(job) = process_job_object() else {
    return false;
  };
  let Some(handle) = child.raw_handle() else {
    return false;
  };
  let ok = unsafe { AssignProcessToJobObject(job, handle.cast()) };
  if ok == 0 {
    log::warn!(
      "windows: AssignProcessToJobObject failed: {}",
      std::io::Error::last_os_error()
    );
    return false;
  }
  true
}

#[cfg_attr(not(windows), allow(dead_code))]
fn window_theme_for_pref(ui_theme: &str) -> Option<tauri::Theme> {
  match ui_theme.trim() {
    "midnight" => Some(tauri::Theme::Dark),
    "auto" => None,
    _ => Some(tauri::Theme::Light),
  }
}

#[cfg(windows)]
pub fn sync_main_window_theme(app: &tauri::AppHandle, ui_theme: &str) {
  use tauri::Manager;
  if let Some(window) = app.get_webview_window("main") {
    if let Err(error) = window.set_theme(window_theme_for_pref(ui_theme)) {
      log::warn!("windows: failed to sync main window theme: {error}");
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn only_the_new_notepad_text_box_skips_typing() {
    assert!(reads_typed_text_late("RichEditD2DPT"));
    for class in ["Edit", "RICHEDIT50W", "Chrome_RenderWidgetHostHWND", "_WwG", ""] {
      assert!(!reads_typed_text_late(class), "{class}");
    }
  }

  #[test]
  fn replace_selection_text_is_null_terminated_without_inner_nulls() {
    let wide = replace_selection_text("a\0你🎙\n");
    assert_eq!(wide.last(), Some(&0));
    assert_eq!(String::from_utf16(&wide[..wide.len() - 1]).unwrap(), "a你🎙\n");
  }

  #[test]
  fn proxy_kind_follows_reqwests_own_precedence() {
    assert_eq!(proxy_kind(true, true, true), "env");
    assert_eq!(proxy_kind(false, true, true), "manual");
    assert_eq!(proxy_kind(false, false, true), "auto_config");
    assert_eq!(proxy_kind(false, false, false), "none");
  }

  #[test]
  fn settings_launch_rejects_shell_failure_codes() {
    for code in [0, 2, 3, 5, 8, 26, 27, 28, 29, 30, 31, 32] {
      let error = settings_launch_result(code).unwrap_err();
      assert!(error.contains(&code.to_string()));
    }
  }

  #[test]
  fn only_a_packaged_probe_result_counts_as_package_identity() {
    assert!(package_identity_from_code(122));
    assert!(package_identity_from_code(0));
    assert!(!package_identity_from_code(15700));
    assert!(!package_identity_from_code(5));
  }

  #[test]
  fn only_an_enabled_startup_task_counts_as_turned_on() {
    assert!(startup_task_outcome(2).is_ok());
    assert!(startup_task_outcome(4).is_ok());
    assert!(startup_task_outcome(1).unwrap_err().contains("Settings > Apps > Startup"));
    assert!(startup_task_outcome(3).unwrap_err().contains("policy"));
    assert!(startup_task_outcome(0).is_err());
    assert_eq!(startup_task_state_name(1), "disabledByUser");
    assert_eq!(startup_task_state_name(9), "unknown");
  }

  #[test]
  fn run_command_quotes_the_exe_path() {
    assert_eq!(
      run_command(r"C:\Program Files\TypeAloud\TypeAloud.exe"),
      r#""C:\Program Files\TypeAloud\TypeAloud.exe""#
    );
  }

  #[test]
  fn only_a_nonzero_webview2_version_counts_as_installed() {
    assert!(webview2_version_usable("131.0.2903.70"));
    assert!(!webview2_version_usable(""));
    assert!(!webview2_version_usable("0.0.0.0"));
  }

  #[test]
  fn webview2_message_follows_the_interface_language_setting() {
    const ZH_CN: u16 = 0x0804;
    const EN_US: u16 = 0x0409;
    assert!(prefers_chinese("auto", ZH_CN));
    assert!(!prefers_chinese("auto", EN_US));
    assert!(prefers_chinese("", 0x0404));
    assert!(prefers_chinese("zh", EN_US));
    assert!(!prefers_chinese("en", ZH_CN));
    assert!(missing_webview2_message(true).contains("WebView2"));
    assert!(missing_webview2_message(false).contains("WebView2"));
  }

  #[test]
  fn settings_launch_accepts_only_codes_above_32() {
    assert!(settings_launch_result(33).is_ok());
    assert!(settings_launch_result(42).is_ok());
  }

  #[test]
  fn rect_center_handles_normal_inverted_and_minimized_bounds() {
    assert_eq!(rect_center(100, 200, 500, 600), Some((300.0, 400.0)));
    assert_eq!(rect_center(100, 200, 100, 600), None);
    assert_eq!(rect_center(100, 200, 500, 150), None);
    assert_eq!(rect_center(-32000, -32000, -31840, -31972), None);
  }

  #[test]
  fn window_theme_for_pref_maps_known_themes() {
    assert_eq!(window_theme_for_pref("midnight"), Some(tauri::Theme::Dark));
    assert_eq!(window_theme_for_pref("elegant"), Some(tauri::Theme::Light));
    assert_eq!(window_theme_for_pref("auto"), None);
    assert_eq!(window_theme_for_pref(""), Some(tauri::Theme::Light));
    assert_eq!(window_theme_for_pref("unknown"), Some(tauri::Theme::Light));
  }

  #[cfg(windows)]
  #[test]
  fn attach_child_to_job_assigns_running_child() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
      let mut child = tokio::process::Command::new("cmd.exe")
        .args(["/C", "ping", "-n", "6", "127.0.0.1", ">nul"])
        .creation_flags(0x0800_0000)
        .spawn()
        .unwrap();
      assert!(attach_child_to_job(&child));
      let _ = child.kill().await;
      let _ = child.wait().await;
    });
  }

  #[cfg(windows)]
  #[test]
  #[ignore = "Requires an interactive Windows desktop and replaces clipboard contents"]
  fn explicit_clipboard_copy_round_trips_unicode() {
    let text = "TypeAloud 中文 🎙️\nSecond line";
    copy_to_clipboard(text).unwrap();
    assert_eq!(arboard::Clipboard::new().unwrap().get_text().unwrap(), text);
  }
}

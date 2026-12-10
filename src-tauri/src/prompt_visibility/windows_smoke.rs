//! Isolated Windows desktop only. Exercise the actual configured WebView2 HWND,
//! not a substitute popup, with a harmless edit field in a separate process.
use std::{process::{Child, Command, Stdio}, sync::{mpsc, Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
use tauri::Manager;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

struct Editor(Child);
impl Drop for Editor {
  fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
}

fn exercise(prompt: &tauri::WebviewWindow, tmp: &std::path::Path) -> anyhow::Result<()> {
  use anyhow::ensure;
  let ready = tmp.join("ready");
  let received = tmp.join("received");
  let hwnd = prompt.hwnd()?.0;
  let style = || unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 };
  let ex = || unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
  ensure!(unsafe { IsWindowVisible(hwnd) } == 0, "initialization showed the prompt");
  ensure!(style() & WS_CAPTION == 0 && ex() & WS_EX_WINDOWEDGE == 0, "initial native frame");

  prompt.set_position(tauri::PhysicalPosition::new(160, 150))?;
  let _editor = Editor(Command::new("powershell.exe").args(["-NoLogo", "-NoProfile", "-STA",
    "-NonInteractive", "-Command", include_str!("windows_test_editor.ps1")])
    .env("TYPEALOUD_TEST_READY", &ready).env("TYPEALOUD_TEST_TEXT", &received)
    .stdin(Stdio::null()).spawn()?);
  let deadline = Instant::now() + Duration::from_secs(25);
  let target = loop {
    if let Some(value) = std::fs::read_to_string(&ready).ok().and_then(|s| s.trim().parse::<usize>().ok()) {
      break value as windows_sys::Win32::Foundation::HWND;
    }
    ensure!(Instant::now() < deadline, "test editor did not open");
    std::thread::sleep(Duration::from_millis(30));
  };

  let mut rect = windows_sys::Win32::Foundation::RECT::default();
  ensure!(unsafe { GetWindowRect(hwnd, &mut rect) } != 0);
  let pixel = |x, y| unsafe {
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    let dc = GetDC(std::ptr::null_mut());
    let color = GetPixel(dc, x, y);
    ReleaseDC(std::ptr::null_mut(), dc);
    color
  };
  let corner = (rect.left + 6, rect.top + 6);
  let center = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
  let bg = 0xff00ff; // Solid magenta from the external editor, never a desktop screenshot.
  let end = Instant::now() + Duration::from_secs(3);
  while pixel(corner.0, corner.1) != bg || pixel(center.0, center.1) != bg {
    ensure!(Instant::now() < end, "test editor background not visible beneath prompt");
    std::thread::sleep(Duration::from_millis(50));
  }

  let mut target_rect = windows_sys::Win32::Foundation::RECT::default();
  ensure!(unsafe { GetWindowRect(target, &mut target_rect) } != 0);
  let center_pt = crate::platform::focused_window_center()
    .ok_or_else(|| anyhow::anyhow!("focused_window_center returned None for foreground target"))?;
  ensure!(
    center_pt.0 >= target_rect.left as f64
      && center_pt.0 <= target_rect.right as f64
      && center_pt.1 >= target_rect.top as f64
      && center_pt.1 <= target_rect.bottom as f64,
    "focused_window_center {center_pt:?} outside target rect ({}, {}, {}, {})",
    target_rect.left, target_rect.top, target_rect.right, target_rect.bottom
  );

  // Reintroduce the caption between holds, as a framework style rewrite could.
  // Only the show path (not initialization) can repair it this time.
  let mut expected = String::new();
  let payloads = [
    "你好，TypeAloud！123\n",
    "这是一段超过二十个字符的中文和 English 混合测试文本，用来验证分块输入在 Windows 上不会丢字、乱序或截断！",
  ];
  for (index, payload) in payloads.iter().enumerate() {
    expected.push_str(payload);
    if index == 1 {
      unsafe { SetWindowLongW(hwnd, GWL_STYLE, (style() | WS_CAPTION | WS_SYSMENU) as i32); }
    }
    let theme = if index == 0 { "elegant" } else { "midnight" };
    prompt.eval(format!("document.documentElement.dataset.theme='{theme}';document.getElementById('inputPrompt').classList.add('visible','recording')"))?;
    ensure!(unsafe { GetForegroundWindow() } == target, "test editor not foreground before show");
    crate::prompt_visibility::set_visible(prompt, true)?;
    ensure!(prompt.is_visible()?, "prompt not visible");
    ensure!(style() & (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX) == 0,
      "native frame/buttons after show: {:08x}", style());
    ensure!(style() & WS_POPUP != 0 && ex() & WS_EX_NOACTIVATE != 0, "not a nonactivating popup");
    ensure!(ex() & (WS_EX_TRANSPARENT | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE) == 0, "click-through or edged");
    let end = Instant::now() + Duration::from_secs(5);
    loop {
      let outside = pixel(corner.0, corner.1);
      let inside = pixel(center.0, center.1);
      if outside == bg && inside != bg && inside != u32::MAX { break; }
      ensure!(Instant::now() < end, "expected card on transparent canvas; corner={outside:06x} center={inside:06x}");
      std::thread::sleep(Duration::from_millis(50));
    }
    ensure!(unsafe { GetForegroundWindow() } == target, "show stole foreground");
    crate::prompt_visibility::set_visible(prompt, false)?;
    ensure!(!prompt.is_visible()? && unsafe { GetForegroundWindow() } == target, "hide changed target");
    // Only dispatch synthetic input to this test's own identified foreground window.
    ensure!(matches!(crate::platform::insert_text(payload, false), crate::platform::InsertResult::Inserted { .. }),
      "native insertion failed");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
      let actual = std::fs::read_to_string(&received).unwrap_or_default().replace("\r\n", "\n");
      if actual == expected { break; }
      ensure!(Instant::now() < deadline, "text did not arrive in the external editor: got {actual:?}");
      std::thread::sleep(Duration::from_millis(25));
    }
  }

  // Use the real recovery button and IPC handler; click through Windows rather
  // than invoking the DOM click method (which bypasses native hit testing).
  crate::prompt_visibility::set_visible(prompt, true)?;
  let marker = format!("copy-{}", uuid::Uuid::new_v4());
  let (tx, rx) = mpsc::channel();
  // Use the same page-entry script the app injects on load. WebView2 eval
  // must not assume top-level lexical bindings from an earlier script exist.
  prompt.eval_with_callback(format!(r#"(() => {{ try {{
    {entry}
    initI18n("en");
    const ui = new VoiceInputPrompt();
    ui.showInsertFailed('{marker}');
    const r = document.getElementById('copyBtn').getBoundingClientRect();
    return [Math.round((r.x + r.width/2)*devicePixelRatio), Math.round((r.y + r.height/2)*devicePixelRatio)];
  }} catch(e) {{ return String(e) + " at " + location.href; }} }})()"#,
    entry = crate::INPUT_PROMPT_ENTRY_SCRIPT), move |r| { let _ = tx.send(r); })?;
  let location = rx.recv_timeout(Duration::from_secs(5))?;
  let [x, y]: [i32; 2] = serde_json::from_str(&location)
    .map_err(|e| anyhow::anyhow!("recovery button location: {location} ({e})"))?;
  let mut pt = windows_sys::Win32::Foundation::POINT { x, y };
  unsafe {
    use windows_sys::Win32::{Graphics::Gdi::ClientToScreen, UI::Input::KeyboardAndMouse::*};
    ensure!(ClientToScreen(hwnd, &mut pt) != 0);
    ensure!(GetAncestor(WindowFromPoint(pt), GA_ROOT) == hwnd, "button is not hit-testable");
    ensure!(SetCursorPos(pt.x, pt.y) != 0);
    mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
    mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
  }
  let end = Instant::now() + Duration::from_secs(5);
  while arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok().as_ref() != Some(&marker) {
    ensure!(Instant::now() < end, "real click did not copy the recovery text");
    std::thread::sleep(Duration::from_millis(50));
  }
  Ok(())
}

pub fn run(tmp: std::path::PathBuf) {
  assert_eq!(std::env::var("TYPEALOUD_TEST_DESKTOP").as_deref(), Ok("isolated"));
  let mut context = tauri::generate_context!();
  context.config_mut().identifier = "com.tao.typealoud.test-prompt".into();
  context.config_mut().app.windows.retain(|w| w.label == "input-prompt");
  let (tx, rx) = mpsc::channel();
  let loaded = Arc::new(AtomicBool::new(false));
  let on_load = loaded.clone();
  let app = tauri::Builder::default().any_thread()
    // Construct one observable instance on the actual page, without asking for a mic.
    .append_invoke_initialization_script(";window.__typeAloudInputPromptStarted = true;")
    .invoke_handler(tauri::generate_handler![crate::commands::copy_to_clipboard])
    .on_page_load(move |w, p| {
    if w.label() == "input-prompt" && p.url().path().ends_with("/input-prompt.html") && p.event() == tauri::webview::PageLoadEvent::Finished {
      on_load.store(true, Ordering::Release);
    }
  }).build(context).unwrap();
  app.run_return(move |app, event| {
    if let tauri::RunEvent::Ready = event {
      let prompt = app.get_webview_window("input-prompt").unwrap();
      let hwnd = prompt.hwnd().unwrap().0;
      eprintln!("configured HWND before repair: style={:08x} ex={:08x}", unsafe {
        GetWindowLongW(hwnd, GWL_STYLE) as u32
      }, unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 });
      let init = crate::prompt_visibility::initialize(&prompt);
      let (app, tx, loaded, tmp) = (app.clone(), tx.clone(), loaded.clone(), tmp.clone());
      std::thread::spawn(move || {
        let result = (|| -> anyhow::Result<()> {
          init?;
          let end = Instant::now() + Duration::from_secs(20);
          while !loaded.load(Ordering::Acquire) {
            anyhow::ensure!(Instant::now() < end, "WebView2 page never finished loading");
            std::thread::sleep(Duration::from_millis(50));
          }
          exercise(&prompt, &tmp)
        })();
        let _ = tx.send(result);
        app.exit(0);
      });
    }
  });
  rx.try_recv().unwrap().unwrap();
}

const PRACTICE_TEXT: &str = "TypeAloud practice";
const PRACTICE_SPEECH: &str = "the practice window is ready";

fn practice_speech_file() -> Option<std::ffi::OsString> {
  std::env::var_os("TYPEALOUD_NATIVE_PRACTICE_WAV")
}

#[derive(Default)]
struct PracticeCalls {
  transcriptions: std::sync::atomic::AtomicUsize,
  insertions: std::sync::atomic::AtomicUsize,
}

#[tauri::command]
fn get_settings() -> serde_json::Value {
  if practice_speech_file().is_some() {
    return serde_json::json!({"os": "windows", "provider": "local", "engineReady": true,
      "model": crate::local_asr::QWEN_MODEL_ID, "shortcut": "Ctrl+Meta", "uiLanguage": "en"});
  }
  serde_json::json!({"os": "windows", "provider": "openrouter", "engineReady": true,
    "model": "microsoft/mai-transcribe-2", "shortcut": "Ctrl+Meta", "uiLanguage": "en"})
}

#[tauri::command]
async fn transcribe_audio(request: tauri::ipc::Request<'_>, calls: tauri::State<'_, PracticeCalls>) -> Result<String, String> {
  let tauri::ipc::InvokeBody::Raw(wav) = request.body() else { return Err("expected raw WAV bytes".into()); };
  let real_decode = practice_speech_file().is_some();
  let provider = if real_decode { "local" } else { "openrouter" };
  if request.headers().get("session-provider").and_then(|value| value.to_str().ok()) != Some(provider)
    || request.headers().get("mime-type").and_then(|value| value.to_str().ok()) != Some("audio/wav")
    || wav.len() < 8_044 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE"
    || !wav[44..].chunks_exact(2).any(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() > 100)
  {
    return Err("the practice AudioContext and MediaRecorder did not produce a non-silent WAV".into());
  }
  calls.transcriptions.fetch_add(1, Ordering::SeqCst);
  if !real_decode { return Ok(PRACTICE_TEXT.to_owned()); }
  let text = crate::local_asr::transcribe_wav_for(crate::local_asr::QWEN_MODEL_ID, None, None, None, wav)
    .await.map_err(|err| format!("Qwen fixture decode failed: {err}"))?;
  if !text.to_lowercase().contains(PRACTICE_SPEECH) { return Err("Qwen missed the synthetic speech marker".into()); }
  Ok(text)
}

#[tauri::command]
fn type_text(window: tauri::WebviewWindow, calls: tauri::State<'_, PracticeCalls>, text: String,
  dispatched_at_unix_ms: Option<u64>) -> Result<serde_json::Value, String> {
  use tauri::Emitter;
  let main = window.get_webview_window("main").ok_or("practice window missing")?;
  let hwnd = main.hwnd().map_err(|err| err.to_string())?.0;
  let expected_text = if practice_speech_file().is_some() { text.to_lowercase().contains(PRACTICE_SPEECH) } else { text == PRACTICE_TEXT };
  if window.label() != "input-prompt" || !expected_text || dispatched_at_unix_ms.is_none()
    || unsafe { GetForegroundWindow() } != hwnd
  {
    return Err("expected recording prompt to insert one fixture transcript into the focused practice window".into());
  }
  let inserted = matches!(crate::platform::insert_text(&text, true), crate::platform::InsertResult::Inserted { .. });
  calls.insertions.fetch_add(1, Ordering::SeqCst);
  main.emit_to("main", "dictation-insertion", serde_json::json!({
    "dispatchedAtUnixMs": dispatched_at_unix_ms, "inserted": inserted,
  })).map_err(|err| err.to_string())?;
  Ok(serde_json::json!({"success": inserted}))
}

pub fn run_practice_hotkey() {
  use tauri::Listener;
  assert_eq!(std::env::var("TYPEALOUD_TEST_DESKTOP").as_deref(), Ok("isolated"));
  practice_checkpoint("building the WebView2 fixture");
  let mut context = tauri::generate_context!();
  context.config_mut().identifier = "com.tao.typealoud.test-practice".into();
  context.config_mut().app.windows.retain(|w| matches!(w.label.as_str(), "main" | "input-prompt"));
  let (result_tx, result_rx) = mpsc::channel();
  let (gesture_tx, gesture_rx) = mpsc::channel();
  let mut gesture_rx = Some(gesture_rx);
  let app = tauri::Builder::default().any_thread()
    .append_invoke_initialization_script(";window.__typeAloudInputPromptStarted = true;window.__typeAloudMainStarted = true;")
    .manage(crate::state::AppState::default())
    .manage(PracticeCalls::default())
    .plugin(tauri_plugin_log::Builder::default().clear_targets().level(log::LevelFilter::Info)
      .target(tauri_plugin_log::Target::new(tauri_plugin_log::TargetKind::LogDir {
        file_name: Some("practice-smoke".into()),
      })).build())
    .invoke_handler(tauri::generate_handler![crate::commands::practice_key_down, get_settings, transcribe_audio, type_text])
    .setup(move |app| {
      for event in ["start-recording", "stop-recording", "cancel-recording", "tap-recording"] {
        let tx = gesture_tx.clone();
        app.listen(event, move |_| { let _ = tx.send(event); });
      }
      let hotkey = crate::hotkey::start_listener(app.handle(), "Ctrl+Meta".into());
      *app.state::<crate::state::AppState>().hotkey.lock().unwrap() = Some(hotkey);
      Ok(())
    })
    .build(context).unwrap();
  practice_checkpoint("starting the WebView2 event loop");
  app.run_return(move |app, event| {
    if let tauri::RunEvent::Ready = event {
      let main = app.get_webview_window("main").expect("practice window was not created");
      let prompt = app.get_webview_window("input-prompt").expect("prompt window was not created");
      let init = crate::prompt_visibility::initialize(&prompt);
      let (app, tx, gestures) = (app.clone(), result_tx.clone(), gesture_rx.take().unwrap());
      std::thread::spawn(move || {
        let result = init.map_err(anyhow::Error::from)
          .and_then(|()| exercise_practice_hotkey(&main, &prompt, gestures));
        let _ = tx.send(result);
        app.exit(0);
      });
    }
  });
  result_rx.try_recv().unwrap().unwrap();
}

fn practice_checkpoint(message: &str) {
  if let Some(path) = std::env::var_os("TYPEALOUD_NATIVE_PRACTICE_RESULT") {
    let _ = std::fs::write(path, message);
  }
}

fn exercise_practice_hotkey(
  main: &tauri::WebviewWindow,
  prompt: &tauri::WebviewWindow,
  gestures: mpsc::Receiver<&str>,
) -> anyhow::Result<()> {
  use anyhow::ensure;

  let hwnd = main.hwnd()?.0;
  let speech_wav = practice_speech_file().map(std::fs::read).transpose()?;
  if let Some(wav) = &speech_wav {
    ensure!(wav.len() <= 300_000, "use a short generated speech WAV for the offline practice test");
    ensure!(crate::local_asr::assets_ready_for(crate::local_asr::QWEN_MODEL_ID), "the local Qwen model must already be ready");
  }
  use base64::Engine;
  let speech = speech_wav.as_ref().map(|wav| base64::engine::general_purpose::STANDARD.encode(wav)).unwrap_or_default();
  practice_checkpoint("preparing the recording WebView2 and synthetic audio source");
  let deadline = Instant::now() + Duration::from_secs(10);
  loop {
    let (tx, rx) = mpsc::channel();
    prompt.eval_with_callback(format!(r#"(() => {{
      if (!document.getElementById('inputPrompt') || !window.TypeAloudVadGate || !window.TypeAloudI18n) return false;
      if (!window.__practiceSmokeRecorder) {{
        {entry}
        const speech = '{speech}';
        navigator.mediaDevices.getUserMedia = async () => {{
          const context = new AudioContext();
          const output = context.createMediaStreamDestination();
          if (speech) {{
            const wav = Uint8Array.from(atob(speech), char => char.charCodeAt(0));
            const player = context.createBufferSource();
            player.buffer = await context.decodeAudioData(wav.buffer);
            player.connect(output);
            // Leave time for the capture worklet to attach before speech begins.
            player.start(context.currentTime + 0.5);
          }} else {{
            const oscillator = context.createOscillator();
            const gain = context.createGain();
            gain.gain.value = 0.25;
            oscillator.connect(gain).connect(output);
            oscillator.start();
          }}
          await context.resume();
          window.__practiceSmokeSource = {{ context, track: output.stream.getAudioTracks()[0] }};
          return output.stream;
        }};
        // A tone is not speech; keep real MediaRecorder and WAV conversion,
        // but don't ask the speech VAD or an ASR model to recognize it.
        const gate = window.TypeAloudVadGate;
        if (!speech) window.TypeAloudVadGate = {{ analyze: async blob => ({{ speech: true, wav: await gate.encodeFullWav(blob) }}) }};
        initI18n('en');
        window.__practiceSmokeRecorder = new VoiceInputPrompt();
      }}
      return window.__practiceSmokeRecorder.osName === 'windows';
    }})()"#, entry = crate::INPUT_PROMPT_ENTRY_SCRIPT), move |result| { let _ = tx.send(result); })?;
    if rx.recv_timeout(Duration::from_secs(2)).as_deref() == Ok("true") { break; }
    ensure!(Instant::now() < deadline, "recording page did not initialize with synthetic audio");
    std::thread::sleep(Duration::from_millis(50));
  }
  practice_checkpoint("focusing the practice field");
  main.show()?;
  main.set_focus()?;
  let deadline = Instant::now() + Duration::from_secs(20);
  loop {
    // Bind the real practice listeners without starting normal app setup,
    // model downloads, or microphone capture on the test runner.
    let (tx, rx) = mpsc::channel();
    main.eval_with_callback(format!(r#"(() => {{
      const input = document.getElementById('obTryInput');
      if (!input || !window.TypeAloudI18n) return false;
      if (!window.__practiceSmokeBound) {{
        {entry}
        initI18n('en');
        cachedSettings = {{ os: 'windows', shortcut: 'Ctrl+Meta' }};
        obCurrent = 'practice';
        bindEvents();
        window.__practiceSmokeKeys = [];
        input.addEventListener('keydown', event => {{
          if (event.ctrlKey || event.metaKey || /^(Control|Meta|OS)$/.test(event.key)) {{
            window.__practiceSmokeKeys.push([/^(Control|Meta)(Left|Right)$/.test(event.code), event.isTrusted, event.ctrlKey, event.metaKey]);
          }}
        }});
        document.getElementById('onboarding').hidden = false;
        input.closest('[data-ob-step]').classList.add('active');
        obMicState = 'granted';
        renderObReadySummary([
          {{ step: 'engine', label: t('readiness.engine'), ok: true }},
          {{ step: 'microphone', label: t('readiness.microphone'), ok: true }},
        ], true);
        renderObKeycaps();
        renderObFooter();
        window.__practiceSmokeBound = true;
      }}
      input.focus();
      return document.hasFocus() && document.activeElement === input && document.getElementById('obNextBtn').disabled;
    }})()"#, entry = crate::MAIN_ENTRY_SCRIPT), move |result| { let _ = tx.send(result); })?;
    if rx.recv_timeout(Duration::from_secs(2)).as_deref() == Ok("true")
      && unsafe { GetForegroundWindow() } == hwnd { break; }
    ensure!(Instant::now() < deadline, "onboarding practice input never gained focus");
    std::thread::sleep(Duration::from_millis(50));
  }

  let mut previous = String::new();
  for count in 1..=2 {
    previous = exercise_practice_hold(main, prompt, &gestures, speech_wav.is_some(), &previous, count)?;
  }
  Ok(())
}

fn exercise_practice_hold(
  main: &tauri::WebviewWindow,
  prompt: &tauri::WebviewWindow,
  gestures: &mpsc::Receiver<&str>,
  real_decode: bool,
  previous: &str,
  count: usize,
) -> anyhow::Result<String> {
  use anyhow::{ensure, Context};
  use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
  let hwnd = main.hwnd()?.0;
  fn send_key(scan: u16, extended: bool, pressed: bool) -> bool {
    let input = INPUT {
      r#type: INPUT_KEYBOARD,
      Anonymous: INPUT_0 { ki: KEYBDINPUT {
        wScan: scan,
        dwFlags: KEYEVENTF_SCANCODE | (if extended { KEYEVENTF_EXTENDEDKEY } else { 0 })
          | if pressed { 0 } else { KEYEVENTF_KEYUP },
        ..Default::default()
      } },
    };
    unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) == 1 }
  }

  ensure!(unsafe { GetForegroundWindow() } == hwnd, "test window no longer foreground");
  practice_checkpoint(&format!("sending shortcut {count} to the isolated window"));
  let ctrl_pressed = send_key(0x1d, false, true);
  std::thread::sleep(Duration::from_millis(50));
  let win_pressed = unsafe { GetForegroundWindow() } == hwnd && send_key(0x5b, true, true);
  let started = gestures.recv_timeout(Duration::from_secs(3));
  let (ctrl_down, win_down) = unsafe {
    (GetAsyncKeyState(i32::from(VK_LCONTROL)) < 0, GetAsyncKeyState(i32::from(VK_LWIN)) < 0)
  };
  let hold_until = Instant::now() + Duration::from_secs(if real_decode { 6 } else { 2 });
  let focus_preserved = (|| -> anyhow::Result<bool> {
    let started_capture = loop {
      let (tx, rx) = mpsc::channel();
      prompt.eval_with_callback("window.__practiceSmokeRecorder.isRecording && window.__practiceSmokeSource?.track.readyState === 'live'",
        move |result| { let _ = tx.send(result); })?;
      if rx.recv_timeout(Duration::from_secs(1)).as_deref() == Ok("true") { break true; }
      if Instant::now() >= hold_until { break false; }
      std::thread::sleep(Duration::from_millis(50));
    };
    let (tx, rx) = mpsc::channel();
    main.eval_with_callback(r#"(() => {
      const page = document.querySelector('[data-ob-step="practice"]');
      return document.hasFocus() && document.activeElement?.id === 'obTryInput'
        && !document.getElementById('obTryFeedback').hidden
        && !document.getElementById('obTryFeedback').classList.contains('ok')
        && page.scrollHeight <= page.clientHeight;
    })()"#, move |result| { let _ = tx.send(result); })?;
    Ok(started_capture && rx.recv_timeout(Duration::from_secs(2)).as_deref() == Ok("true")
      && unsafe { GetForegroundWindow() } == hwnd && prompt.is_visible()?)
  })();
  std::thread::sleep(hold_until.saturating_duration_since(Instant::now()));
  let win_released = send_key(0x5b, true, false);
  let ctrl_released = send_key(0x1d, false, false);
  ensure!(ctrl_pressed && win_pressed && win_released && ctrl_released, "Windows did not accept the test chord");
  let event = match started {
    Ok(start) => start,
    Err(error) => {
      let (tx, rx) = mpsc::channel();
      main.eval_with_callback("window.__practiceSmokeKeys", move |result| { let _ = tx.send(result); })?;
      let keys = rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
      return Err(anyhow::Error::from(error).context(format!(
        "no start event (Ctrl down: {ctrl_down}, Win down: {win_down}; WebView2 events: {keys})")));
    }
  };
  ensure!(event == "start-recording", "practice did not start recording: {event}");
  ensure!(focus_preserved?, "practice {count} did not stay focused, show recording feedback and fit without scrolling");
  ensure!(gestures.recv_timeout(Duration::from_secs(3)).context("no stop event after release")? == "stop-recording",
    "practice hold did not stop on release");
  practice_checkpoint("waiting for WAV IPC, transcription result and native insertion");
  let calls = main.state::<PracticeCalls>();
  let deadline = Instant::now() + Duration::from_secs(6);
  let value = loop {
    let (tx, rx) = mpsc::channel();
    main.eval_with_callback(r#"(() => {
      const page = document.querySelector('[data-ob-step="practice"]');
      if (document.getElementById('obNextBtn').disabled || !document.getElementById('obTryFeedback').classList.contains('ok')
        || page.scrollHeight > page.clientHeight) return null;
      return document.getElementById('obTryInput').value;
    })()"#,
      move |result| { let _ = tx.send(result); })?;
    if let Ok(result) = rx.recv_timeout(Duration::from_secs(1)) {
      if let Ok(value) = serde_json::from_str::<String>(&result) {
        let suffix = value.strip_prefix(previous).unwrap_or_default();
        if if real_decode { suffix.to_lowercase().contains(PRACTICE_SPEECH) } else { suffix.trim() == PRACTICE_TEXT } {
          break value;
        }
      }
    }
    ensure!(Instant::now() < deadline, "practice {count} did not append its text and keep Finish enabled ({} transcriptions, {} insertions)",
      calls.transcriptions.load(Ordering::SeqCst), calls.insertions.load(Ordering::SeqCst));
    std::thread::sleep(Duration::from_millis(50));
  };
  ensure!(calls.transcriptions.load(Ordering::SeqCst) == count && calls.insertions.load(Ordering::SeqCst) == count,
    "a single hold did not produce exactly one decode and insertion");
  let (tx, rx) = mpsc::channel();
  prompt.eval_with_callback("window.__practiceSmokeSource?.track.readyState === 'ended'", move |result| { let _ = tx.send(result); })?;
  ensure!(rx.recv_timeout(Duration::from_secs(2)).as_deref() == Ok("true"), "audio stream did not stop on release");
  Ok(value)
}

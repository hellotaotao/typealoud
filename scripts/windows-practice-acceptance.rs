//! Local-only launcher for the ignored practice test. Compile with rustc; it
//! deliberately has no dependencies and never runs on a non-idle desktop.
use std::{ffi::c_void, io, os::windows::ffi::OsStrExt, path::Path, ptr::null};

type Handle = *mut c_void;

#[repr(C)]
struct LastInput { size: u32, time: u32 }

#[repr(C)]
struct Startup {
  size: u32, reserved: *mut u16, desktop: *mut u16, title: *mut u16,
  position: [u32; 7], show: u16, reserved_size: u16, reserved2: *mut u8,
  stdin: Handle, stdout: Handle, stderr: Handle,
}

#[repr(C)]
struct Process { process: Handle, thread: Handle, pid: u32, tid: u32 }

#[link(name = "user32")]
extern "system" {
  fn GetLastInputInfo(info: *mut LastInput) -> i32;
  fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> Handle;
  fn GetUserObjectInformationW(object: Handle, index: i32, out: *mut c_void, size: u32, needed: *mut u32) -> i32;
  fn CreateDesktopW(name: *const u16, device: *const u16, mode: *const c_void, flags: u32, access: u32, attrs: *const c_void) -> Handle;
  fn SwitchDesktop(desktop: Handle) -> i32;
  fn CloseDesktop(desktop: Handle) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
  fn GetTickCount() -> u32;
  fn CreateProcessW(exe: *const u16, cmd: *mut u16, p: *const c_void, t: *const c_void, inherit: i32,
    flags: u32, env: *const c_void, cwd: *const u16, startup: *const Startup, process: *mut Process) -> i32;
  fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
  fn TerminateProcess(handle: Handle, code: u32) -> i32;
  fn GetExitCodeProcess(handle: Handle, code: *mut u32) -> i32;
  fn CloseHandle(handle: Handle) -> i32;
}

struct Desktop(Handle);
impl Drop for Desktop {
  fn drop(&mut self) { unsafe { CloseDesktop(self.0); } }
}
struct Restore<'a>(&'a Desktop);
impl Drop for Restore<'_> {
  fn drop(&mut self) { unsafe { if SwitchDesktop(self.0.0) == 0 { eprintln!("Could not restore original desktop: {}", io::Error::last_os_error()); } } }
}
struct Child(Process);
impl Drop for Child {
  fn drop(&mut self) {
    unsafe {
      if WaitForSingleObject(self.0.process, 0) != 0 { TerminateProcess(self.0.process, 124); }
      CloseHandle(self.0.thread);
      CloseHandle(self.0.process);
    }
  }
}

fn checked(value: bool) -> io::Result<()> { if value { Ok(()) } else { Err(io::Error::last_os_error()) } }
fn wide(text: &str) -> Vec<u16> { text.encode_utf16().chain([0]).collect() }

fn run(executable: &Path) -> Result<(), Box<dyn std::error::Error>> {
  let executable = executable.canonicalize()?;
  let basename = executable.file_name().and_then(|name| name.to_str()).unwrap_or("");
  if !basename.starts_with("typealoud-") || !basename.ends_with(".exe") {
    return Err("expected the TypeAloud Rust test executable, not the installed app".into());
  }
  let tag = format!("TypeAloudPractice-{}", std::process::id());
  let result_path = std::env::temp_dir().join(format!("{tag}.txt"));
  std::env::set_var("TYPEALOUD_TEST_DESKTOP", "isolated");
  std::env::set_var("TYPEALOUD_NATIVE_PRACTICE_RESULT", &result_path);
  let code = unsafe {
    let original = OpenInputDesktop(0, 0, 0x101); // read objects + switch
    checked(!original.is_null())?;
    let original = Desktop(original);
    let mut name = [0u16; 256];
    let mut needed = 0;
    checked(GetUserObjectInformationW(original.0, 2, name.as_mut_ptr().cast(), 512, &mut needed) != 0)?;
    let end = name.iter().position(|&u| u == 0).unwrap_or(name.len());
    if !String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default") {
      return Err("the regular desktop is not active; left untouched".into());
    }
    let mut input = LastInput { size: std::mem::size_of::<LastInput>() as u32, time: 0 };
    if GetLastInputInfo(&mut input) == 0 || GetTickCount().wrapping_sub(input.time) < 120_000 {
      return Err("Windows console not idle for two minutes; left untouched".into());
    }
    let isolated = CreateDesktopW(wide(&tag).as_ptr(), null(), null(), 0, 0x1ff, null());
    checked(!isolated.is_null())?;
    let isolated = Desktop(isolated);
    checked(SwitchDesktop(isolated.0) != 0)?;
    let _restore = Restore(&original);
    let exe: Vec<u16> = executable.as_os_str().encode_wide().chain([0]).collect();
    let mut command = wide(&format!("\"{}\" practice_webview_receives_global_hotkey --exact --ignored --test-threads=1", executable.display()));
    let mut desktop = wide(&format!("WinSta0\\{tag}"));
    let mut startup: Startup = std::mem::zeroed();
    startup.size = std::mem::size_of::<Startup>() as u32;
    startup.desktop = desktop.as_mut_ptr();
    let mut child: Process = std::mem::zeroed();
    checked(CreateProcessW(exe.as_ptr(), command.as_mut_ptr(), null(), null(), 0, 0, null(), null(), &startup, &mut child) != 0)?;
    let child = Child(child);
    if WaitForSingleObject(child.0.process, 30_000) != 0 {
      let stage = std::fs::read_to_string(&result_path).unwrap_or_else(|_| "before test start".into());
      let _ = std::fs::remove_file(&result_path);
      return Err(format!("isolated native test timed out: {stage}").into());
    }
    let mut code = 0;
    checked(GetExitCodeProcess(child.0.process, &mut code) != 0)?;
    code
  };
  let result = std::fs::read_to_string(&result_path).ok();
  let _ = std::fs::remove_file(&result_path);
  if code != 0 || result.as_deref() != Some("passed") {
    return Err(format!("practice test exited {code}: {}", result.as_deref().unwrap_or("no result report")).into());
  }
  println!("Isolated Windows WebView2 practice test passed (Ctrl+Win, synthetic audio, WAV IPC, native insertion, Finish)");
  Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let exe = std::env::args_os().nth(1).ok_or("provide the release test executable from cargo test --no-run")?;
  run(Path::new(&exe))
}
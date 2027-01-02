//! Whether the local engine's program can start on this computer: puts the
//! Visual C++ runtime beside it on Windows, and remembers a program that cannot
//! start so the app reports that instead of "Ready" (docs/local-asr.md).
use super::*;
use crate::retry_error::RetryError;

/// `--version` loads every library the engine links and no model. A slow start
/// (antivirus scanning a new file) is not a verdict.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// The last verdict, for the program it was reached on. An upgraded runtime
/// lives at another path and starts unjudged.
static VERDICT: Mutex<Option<(PathBuf, bool)>> = Mutex::new(None);
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// Installed next to TypeAloud.exe (tauri.windows.conf.json, build.rs). Only x64
/// code uses vcruntime140_1.dll, so the ARM64 package has none.
#[cfg(any(windows, test))]
const VC_RUNTIME_FILES: &[&str] = if runtime_upgrade::WINDOWS_ARM64 {
  &["msvcp140.dll", "vcruntime140.dll"]
} else {
  &["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"]
};

/// Copies the runtime files the engine folder lacks. Failing is not fatal: the
/// engine still starts where Windows itself has the runtime.
#[cfg(windows)]
pub(super) fn ensure_vc_runtime(cli: &Path) {
  let Some(engine_dir) = cli.parent() else { return };
  // The x64 engine an ARM64 app may still use has its own x64 copies. The files
  // this app carries are ARM64, and the engine could not load them.
  if runtime_upgrade::WINDOWS_ARM64 && engine_dir.ends_with(LLAMA_BUILD) {
    return;
  }
  let copied = std::env::current_exe().and_then(|exe| {
    copy_missing_files(&exe.with_file_name("vc-runtime"), engine_dir)
  });
  match copied {
    Ok(0) => {}
    Ok(count) => log::info!(target: "typealoud_lifecycle", "local-engine vc-runtime event=copied files={count}"),
    Err(error) => log::warn!("local-asr: could not add the Visual C++ runtime to the engine: {error}"),
  }
}

#[cfg(any(windows, test))]
fn copy_missing_files(source: &Path, engine_dir: &Path) -> std::io::Result<usize> {
  static WRITER: Mutex<()> = Mutex::new(());
  let _guard = WRITER.lock().unwrap_or_else(|error| error.into_inner());
  let mut copied = 0;
  for name in VC_RUNTIME_FILES {
    let target = engine_dir.join(name);
    if target.is_file() {
      continue;
    }
    // Written under another name first, so an interrupted copy never leaves a
    // damaged DLL that would count as present.
    let part = engine_dir.join(format!("{name}.part"));
    fs::write(&part, fs::read(source.join(name))?)?;
    fs::rename(&part, &target)?;
    copied += 1;
  }
  Ok(copied)
}

async fn launches(cli: &Path) -> bool {
  let run = local_asr_command(cli.to_path_buf())
    .arg("--version")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .kill_on_drop(true)
    .status();
  match tokio::time::timeout(CHECK_TIMEOUT, run).await {
    Ok(Ok(status)) => {
      if status.success() {
        // msix.yml waits for this line.
        log::info!(target: "typealoud_lifecycle", "local-engine check event=started");
      } else {
        log::warn!("local-asr: the engine cannot start ({status})");
      }
      status.success()
    }
    Ok(Err(error)) => {
      log::warn!("local-asr: the engine cannot start: {error}");
      false
    }
    Err(_) => true,
  }
}

fn verdict_for(cli: &Path) -> Option<bool> {
  VERDICT.lock().unwrap().as_ref().filter(|(judged, _)| judged == cli).map(|(_, works)| *works)
}

fn record(cli: PathBuf, works: bool) {
  let was_broken = verdict_for(&cli) == Some(false);
  *VERDICT.lock().unwrap() = Some((cli, works));
  if was_broken == works {
    if let Some(app) = APP.get() {
      let _ = app.emit("local-engine-changed", serde_json::json!({ "works": works }));
    }
  }
}

pub(super) fn is_broken(base: &Path) -> bool {
  usable_cli(base, Runtime::Cpu).is_some_and(|cli| verdict_for(&cli) == Some(false))
}

/// Starts the installed CPU engine once and records the result. True when it
/// starts, or when none is installed (a missing download, not a broken engine).
pub(super) async fn check_at(base: &Path) -> bool {
  let Some(cli) = usable_cli(base, Runtime::Cpu) else { return true };
  let works = launches(&cli).await;
  record(cli, works);
  works
}

/// Names the cause of a failed worker start: an engine that cannot run at all
/// is reported as such, anything else keeps its own error.
pub(super) async fn explain(base: &Path, error: anyhow::Error) -> anyhow::Error {
  if check_at(base).await {
    return error;
  }
  log::warn!("local-asr: worker start failed: {error:#}");
  RetryError::LocalEngine.into()
}

/// Checks now, whatever an earlier check found.
pub async fn check() -> bool {
  match local_asr_dir() {
    Ok(base) => check_at(&base).await,
    Err(_) => true,
  }
}

/// Checks in the background when a Qwen engine is in use and unjudged, so a
/// broken one shows before the first dictation.
pub fn check_in_background(app: &tauri::AppHandle) {
  let _ = APP.set(app.clone());
  tauri::async_runtime::spawn(async {
    let Ok(base) = local_asr_dir() else { return };
    if usable_cli(&base, Runtime::Cpu).is_some_and(|cli| verdict_for(&cli).is_none()) {
      check_at(&base).await;
    }
  });
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn only_missing_runtime_files_are_copied() {
    let temp = tempfile::tempdir().unwrap();
    let (source, engine) = (temp.path().join("vc-runtime"), temp.path().join("engine"));
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&engine).unwrap();
    for name in VC_RUNTIME_FILES {
      fs::write(source.join(name), "ours").unwrap();
    }
    fs::write(engine.join("vcruntime140.dll"), "already here").unwrap();
    assert_eq!(copy_missing_files(&source, &engine).unwrap(), VC_RUNTIME_FILES.len() - 1);
    assert_eq!(fs::read_to_string(engine.join("msvcp140.dll")).unwrap(), "ours");
    assert_eq!(fs::read_to_string(engine.join("vcruntime140.dll")).unwrap(), "already here");
    assert_eq!(fs::read_dir(&engine).unwrap().count(), VC_RUNTIME_FILES.len(), "no partial file is left behind");
    assert_eq!(copy_missing_files(&source, &engine).unwrap(), 0);
  }

  #[test]
  fn a_missing_source_is_an_error_only_when_a_file_is_needed() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("absent");
    assert!(copy_missing_files(&source, temp.path()).is_err());
    for name in VC_RUNTIME_FILES {
      fs::write(temp.path().join(name), "x").unwrap();
    }
    assert_eq!(copy_missing_files(&source, temp.path()).unwrap(), 0);
  }

  // The bundle config, build.rs and the Store package script name the same files.
  #[test]
  fn every_packaging_step_names_the_same_files() {
    for text in [
      include_str!("../../tauri.windows.conf.json"),
      include_str!("../../build.rs"),
      include_str!("../../../scripts/msix-lib.mjs"),
    ] {
      for name in VC_RUNTIME_FILES {
        assert!(text.contains(&format!("{name}\"")), "{name}");
      }
    }
  }

  #[cfg(unix)]
  #[tokio::test]
  async fn a_program_that_cannot_start_is_reported_until_it_starts_again() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let cli = runtime_cli_path(temp.path(), Runtime::Cpu);
    let install = |script: &str| {
      crate::local_asr::tests::stage_test_cli(&cli, bundled_engine::SHA256);
      fs::write(&cli, script).unwrap();
      fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
    };
    assert!(check_at(temp.path()).await, "nothing installed is not a broken engine");

    install("#!/bin/sh\nexit 53\n");
    let error = explain(temp.path(), anyhow::anyhow!("exited")).await;
    assert_eq!(error.downcast_ref::<RetryError>(), Some(&RetryError::LocalEngine));
    assert!(is_broken(temp.path()));

    install("#!/bin/sh\nexit 0\n");
    let error = explain(temp.path(), anyhow::anyhow!("model failed to load")).await;
    assert_eq!(error.to_string(), "model failed to load");
    assert!(!is_broken(temp.path()));
  }
}

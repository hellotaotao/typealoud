//! The llama.cpp CPU engine this app carries (engine_archive.rs embeds upstream's
//! archive at build time). It is unpacked once a Qwen model is on disk, so setting
//! up, updating and repairing the engine never need the network.
use super::*;

static ARCHIVE: &[u8] = include_bytes!(env!("TYPEALOUD_ENGINE_ARCHIVE"));
pub(super) const SHA256: &str = env!("TYPEALOUD_ENGINE_SHA256");
/// Upstream's Windows archives leave out their own license text.
const LICENSE: &str = include_str!("../../../vendor/llama.cpp/LICENSE");

/// One writer at a time. Holds the folders the engine was unpacked into without
/// being asked, because that happens once per run: where antivirus removes the
/// program again, a status check must not keep writing it back.
static UNPACK: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn wanted(base: &Path) -> bool {
  !runtime_is_installed(base, Runtime::Cpu)
    && [QWEN_MODEL_ID, QWEN_LARGE_MODEL_ID].iter().any(|model| qwen_files_present(base, model) == [true, true])
}

fn unpack(base: &Path) -> Result<(), Failure> {
  // Leftovers of a failed extraction must not supply a missing library.
  remove_legacy_dir(&runtime_bin_dir(base, Runtime::Cpu))
    .map_err(|e| Failure::anyhow(Stage::Extract, &e).asset(AssetKind::Runtime))?;
  extract_runtime_archive(base, Runtime::Cpu, std::io::Cursor::new(ARCHIVE))?;
  fs::write(runtime_bin_dir(base, Runtime::Cpu).join("LICENSE"), LICENSE)
    .map_err(|e| Failure::io(Stage::Extract, "could not write the engine's license", &e).asset(AssetKind::Runtime))
}

fn unpack_once(base: &Path) {
  let mut tried = UNPACK.lock().unwrap_or_else(|error| error.into_inner());
  if !wanted(base) || tried.iter().any(|dir| dir == base) {
    return;
  }
  tried.push(base.to_owned());
  match unpack(base) {
    Ok(()) => log::info!("local-asr: unpacked the {LLAMA_BUILD} engine"),
    Err(error) => log::warn!("local-asr: could not unpack the engine: {error}"),
  }
}

/// Unpacks the engine if a model is there and no usable engine is. An engine an
/// earlier app version installed keeps working and is replaced by `upgrade`.
pub(super) fn ensure(base: &Path) {
  if usable_cli(base, Runtime::Cpu).is_none() {
    unpack_once(base);
  }
}

/// Replaces an earlier version's engine in the background after an app update.
pub(super) fn upgrade(base: &Path) {
  unpack_once(base);
}

/// At the user's request. Also repairs an engine that cannot start.
pub(super) fn install(base: &Path) -> Result<(), Failure> {
  let _writer = UNPACK.lock().unwrap_or_else(|error| error.into_inner());
  if runtime_is_installed(base, Runtime::Cpu) && !engine_start::is_broken(base) {
    return Ok(());
  }
  unpack(base)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn stage_model(base: &Path, model: &str) {
    for asset in qwen_assets(model) {
      let path = base.join(asset.rel_path);
      fs::create_dir_all(path.parent().unwrap()).unwrap();
      fs::File::create(path).unwrap().set_len(asset.size).unwrap();
    }
  }

  #[test]
  fn the_embedded_archive_is_the_pinned_one() {
    assert_eq!(format!("{:x}", sha2::Sha256::digest(ARCHIVE)), SHA256);
  }

  #[test]
  fn either_model_size_alone_gets_the_engine_without_a_download() {
    for model in [QWEN_MODEL_ID, QWEN_LARGE_MODEL_ID] {
      let temp = tempfile::tempdir().unwrap();
      let base = temp.path();
      ensure(base);
      assert!(!base.join("bin").exists(), "nothing is unpacked before a model is there");
      stage_model(base, model);
      ensure(base);
      assert!(qwen_ready_at(base, model), "{model}");
      let status = qwen_status_at(base, model, false);
      assert_eq!((status.state.as_str(), status.downloaded_bytes), ("ready", status.total_bytes));
      let left: Vec<_> = fs::read_dir(base).unwrap().map(|entry| entry.unwrap().file_name()).collect();
      assert_eq!(left.len(), 2, "only bin and models, no archive: {left:?}");
    }
  }

  #[test]
  fn an_engine_removed_behind_the_apps_back_returns_only_when_asked_for() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    stage_model(base, QWEN_MODEL_ID);
    ensure(base);
    fs::remove_file(runtime_cli_path(base, Runtime::Cpu)).unwrap();
    ensure(base);
    assert!(!qwen_ready_at(base, QWEN_MODEL_ID));
    assert_eq!(qwen_status_at(base, QWEN_MODEL_ID, false).state, "partial");
    install(base).unwrap();
    assert!(qwen_ready_at(base, QWEN_MODEL_ID));
  }

  // No ARM64 Linux version shipped the previous engine.
  #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
  #[test]
  fn an_app_update_replaces_the_previous_engine_offline() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let previous = runtime_upgrade::tests::stage_previous(base, Runtime::Cpu);
    upgrade(base);
    assert_eq!(usable_cli(base, Runtime::Cpu).as_ref(), Some(&previous), "no model, nothing to upgrade for");
    stage_model(base, QWEN_LARGE_MODEL_ID);
    ensure(base);
    assert_eq!(usable_cli(base, Runtime::Cpu).as_ref(), Some(&previous), "dictation never waits for the upgrade");
    upgrade(base);
    assert_eq!(usable_cli(base, Runtime::Cpu), Some(runtime_cli_path(base, Runtime::Cpu)));
    assert!(previous.exists(), "running workers keep their files until the next launch");
  }

  // The real program, so a build that embeds the wrong platform's archive fails.
  #[cfg_attr(
    all(target_os = "linux", target_arch = "aarch64"),
    ignore = "upstream's ARM64 Linux engine needs glibc 2.38 and CI builds on Ubuntu 22.04; linux-package-smoke.yml runs it on 24.04"
  )]
  #[tokio::test]
  async fn the_unpacked_engine_runs_on_this_computer() {
    let temp = tempfile::tempdir().unwrap();
    install(temp.path()).unwrap();
    let mut command = local_asr_command(runtime_cli_path(temp.path(), Runtime::Cpu));
    let output = command.arg("--version").stdin(Stdio::null()).output().await.unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    assert!(text.contains(LLAMA_BUILD.trim_start_matches('b')), "{text}");
  }
}

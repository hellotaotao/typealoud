//! Install replacement runtimes without taking an existing offline engine down.
use super::*;
use std::sync::LazyLock;

pub(super) const WINDOWS_ARM64: bool = cfg!(all(target_os = "windows", target_arch = "aarch64"));

/// Until there was an ARM64 app, Windows on ARM ran the x64 app and engine through
/// emulation. The Store replaces the app in place, so the ARM64 app keeps using that
/// engine until its own is installed: there, "previous" is the x64 build of b12651.
const PREVIOUS_BUILD: &str = if WINDOWS_ARM64 { "b12651" } else { "b9960" };

pub(super) fn previous_dir(base: &Path, runtime: Runtime) -> PathBuf {
  let suffix = if runtime == Runtime::Gpu { "-vulkan" } else { "" };
  base.join("bin").join(format!("{PREVIOUS_BUILD}{suffix}"))
}

fn previous_hash(runtime: Runtime) -> Option<&'static str> {
  // SHA-256 pins shipped in v1.22.0 (for ARM64 Windows, the x64 pin shipped until
  // v1.30.1). Do not adopt arbitrary old extractions.
  match (runtime, std::env::consts::OS, std::env::consts::ARCH) {
    (Runtime::Cpu, "macos", "aarch64") => Some("7a8c6b6ae3395e15b5cc330ed2938cc0aa4510905db1189658fd022035734b48"),
    (Runtime::Cpu, "macos", "x86_64") => Some("d42000ae003fd61d7db50997af0e80f421524e30b534856c66573d064a478c1d"),
    (Runtime::Cpu, "windows", "x86_64") => Some("795333e29cedf9f9ef9ae91324bfa423e338d39d75cc63a8dd76d1686c32ced6"),
    (Runtime::Cpu, "windows", "aarch64") => Some("b2d794fa7587aba29f654d717ff9b73e31caeabf50a7766692903008bbe0855d"),
    (Runtime::Cpu, "linux", "x86_64") => Some("542732e344420ff904c1d72acfeef6341f509232c5d131809421943235a818a2"),
    (Runtime::Gpu, "windows", "x86_64") => Some("712ccd52eb6d2a77cf79e44d1645f6860990ea9295ca06e2d9609ee741b62616"),
    _ => None,
  }
}

fn previous_cli(base: &Path, runtime: Runtime) -> Option<PathBuf> {
  let cli = previous_dir(base, runtime).join(CLI_NAME);
  verified_cli(&cli, previous_hash(runtime)?).then_some(cli)
}

pub(super) fn usable_cli(base: &Path, runtime: Runtime) -> Option<PathBuf> {
  if runtime_is_installed(base, runtime) {
    Some(runtime_cli_path(base, runtime))
  } else {
    previous_cli(base, runtime)
  }
}

pub(super) fn remove_previous(base: &Path, runtime: Runtime) -> Result<()> {
  remove_legacy_dir(&previous_dir(base, runtime))
}

// The GPU pack is the only runtime that is downloaded. Manual downloads and
// maintenance share one writer, not the inference permit. A network outage must never hold a dictation behind a download.
#[derive(Default)]
struct InstallGate {
  writer: tokio::sync::Mutex<()>,
  background_network: Mutex<Option<CancellationToken>>,
}

impl InstallGate {
  async fn manual(&self) -> tokio::sync::MutexGuard<'_, ()> {
    let wait = self.writer.lock();
    tokio::pin!(wait);
    // Join the FIFO before inspecting the background token: once queued, no
    // background try_lock can slip in between cancellation and acquisition.
    if let std::task::Poll::Ready(guard) = futures_util::poll!(&mut wait) {
      return guard;
    }
    if let Some(network) = self.background_network.lock().unwrap().take() {
      network.cancel();
    }
    wait.await
  }

  fn background(&self) -> Option<(tokio::sync::MutexGuard<'_, ()>, CancellationToken)> {
    // Publish the token atomically with taking the writer. A manual waiter
    // observing a busy writer must see this token, even on another thread.
    let mut slot = self.background_network.lock().unwrap();
    let writer = self.writer.try_lock().ok()?;
    let network = CancellationToken::new();
    *slot = Some(network.clone());
    Some((writer, network))
  }
}

static GPU_GATE: LazyLock<InstallGate> = LazyLock::new(InstallGate::default);

pub(super) async fn gpu_install_guard() -> tokio::sync::MutexGuard<'static, ()> {
  GPU_GATE.manual().await
}

// Called with the lock held. Always hash a cached archive too: a matching
// length alone cannot justify stamping the extracted files as verified.
async fn install_locked(
  base: &Path, client: &reqwest::Client, cancel: &CancellationToken,
  report: &(dyn Fn(u64) + Sync), trace: &DownloadTrace,
) -> Result<(), DownloadError> {
  let asset = gpu_zip_asset().ok_or_else(unsupported_runtime)?;
  if runtime_is_installed(base, Runtime::Gpu) {
    trace.progress(asset.size);
    return Ok(());
  }
  let prepare = |context: &str, e: std::io::Error| {
    DownloadError::from(Failure::io(Stage::Prepare, context, &e).asset(AssetKind::Runtime))
  };
  let archive = base.join(asset.rel_path);
  if archive.exists() {
    // Feed a complete cached file back through the downloader's existing SHA
    // verification without issuing a request. A bad or old file is replaced.
    if fs::metadata(&archive).map(|m| m.len() == asset.size).unwrap_or(false) {
      let part = base.join(format!("{}.part", asset.rel_path));
      if !part.exists() {
        fs::rename(&archive, part).map_err(|e| prepare("could not reuse the cached runtime archive", e))?;
      }
    }
    if archive.exists() {
      fs::remove_file(&archive).map_err(|e| prepare("could not remove an old runtime archive", e))?;
    }
  }
  download_asset(report, client, base, asset, AssetKind::Runtime, cancel, 0, trace).await?;
  let dir = base.to_owned();
  tokio::task::spawn_blocking(move || -> Result<(), Failure> {
    // A previous failed extraction must not supply a missing binary or dylib.
    remove_legacy_dir(&runtime_bin_dir(&dir, Runtime::Gpu))
      .map_err(|e| Failure::anyhow(Stage::Extract, &e).asset(AssetKind::Runtime))?;
    let file = fs::File::open(dir.join(asset.rel_path)).map_err(|e| {
      Failure::io(Stage::Extract, "could not open the runtime archive", &e).asset(AssetKind::Runtime)
    })?;
    extract_runtime_archive(&dir, Runtime::Gpu, file)
  })
  .await
  .map_err(|e| Failure::new(Stage::Extract, ErrorKind::Internal, e.to_string()).asset(AssetKind::Runtime))??;
  let _ = fs::remove_file(archive);
  Ok(())
}

pub(super) async fn install_gpu(
  base: &Path, client: &reqwest::Client, cancel: &CancellationToken,
  report: &(dyn Fn(u64) + Sync), trace: &DownloadTrace,
) -> Result<(), DownloadError> {
  let _guard = tokio::select! {
    guard = GPU_GATE.manual() => guard,
    _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
  };
  install_locked(base, client, cancel, report, trace).await
}

fn gpu_pending(base: &Path) -> bool {
  !runtime_is_installed(base, Runtime::Gpu) && previous_cli(base, Runtime::Gpu).is_some()
}

async fn upgrade_gpu_if_installed(base: &Path, client: &reqwest::Client) -> Result<(), String> {
  if !gpu_pending(base) { return Ok(()); }
  let (_guard, cancel) = GPU_GATE.background().ok_or("runtime install busy")?;
  // A manual install or removal may have won between the check and try_lock.
  if !gpu_pending(base) { return Ok(()); }
  let trace = DownloadTrace::default();
  install_locked(base, client, &cancel, &|_| {}, &trace).await.map_err(|error| error.to_string())
}

/// After an app update: the CPU engine comes with the app, the GPU pack is
/// downloaded again.
pub(crate) fn start() {
  let Ok(base) = local_asr_dir() else { return };
  let cpu_base = base.clone();
  std::thread::spawn(move || bundled_engine::upgrade(&cpu_base));
  tauri::async_runtime::spawn(async move {
    let Ok(client) = crate::http::client_builder()
      .connect_timeout(Duration::from_secs(15))
      .build() else { return };
    while let Err(error) = upgrade_gpu_if_installed(&base, &client).await {
      log::warn!("local-asr: gpu runtime upgrade deferred: {error}");
      tokio::time::sleep(Duration::from_secs(3600)).await;
    }
  });
}

#[cfg(test)]
pub(super) mod tests {
  use super::*;

  pub(in crate::local_asr) fn stage_previous(base: &Path, runtime: Runtime) -> PathBuf {
    let cli = previous_dir(base, runtime).join(CLI_NAME);
    crate::local_asr::tests::stage_test_cli(&cli, previous_hash(runtime).unwrap());
    cli
  }

  #[cfg(all(windows, target_arch = "x86_64"))]
  fn offline_client() -> reqwest::Client {
    crate::http::client_builder()
      .proxy(reqwest::Proxy::all("http://127.0.0.1:0").unwrap())
      .timeout(Duration::from_secs(1)).build().unwrap()
  }

  #[tokio::test]
  async fn manual_requests_preempt_only_background_network_and_wait_for_safe_handoff() {
    let gate = InstallGate::default();
    let other = InstallGate::default();
    let (_other_guard, other_network) = other.background().unwrap();
    let (writing, background_network) = gate.background().unwrap();
    let mut manual = Box::pin(gate.manual());
    tokio::select! {
      biased;
      _ = &mut manual => panic!("must wait for the current writer to finish"),
      _ = std::future::ready(()) => {}
    }
    assert!(background_network.is_cancelled(), "wake a slow network immediately");
    assert!(!other_network.is_cancelled(), "independent gate");
    drop(writing);
    assert!(gate.background().is_none(), "do not start maintenance ahead of a waiting user");
    let first = manual.await;
    let mut second = Box::pin(gate.manual());
    tokio::select! {
      biased;
      _ = &mut second => panic!("manual writes must be serialized"),
      _ = std::future::ready(()) => {}
    }
    drop(first);
    drop(second);
    assert!(gate.background().is_some(), "a cancelled waiter cannot starve retries");
  }

  #[cfg(all(windows, target_arch = "x86_64"))]
  static TEST_PACKS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

  #[cfg(all(windows, target_arch = "x86_64"))]
  #[tokio::test]
  async fn a_real_background_transfer_yields_to_a_manual_install() {
    use std::sync::Arc;
    struct StalledDns(tokio::sync::Notify);
    impl reqwest::dns::Resolve for StalledDns {
      fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.0.notify_one();
        Box::pin(std::future::pending())
      }
    }

    let _packs = TEST_PACKS.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let previous = stage_previous(base, Runtime::Gpu);
    let stalled = Arc::new(StalledDns(tokio::sync::Notify::new()));
    let slow = crate::http::client_builder().no_proxy().dns_resolver(stalled.clone()).build().unwrap();
    let fast = offline_client();
    let cancel = CancellationToken::new();
    let foreground = async {
      stalled.0.notified().await;
      install_gpu(base, &fast, &cancel, &|_| {}, &DownloadTrace::default()).await
    };

    let (background, manual) = tokio::time::timeout(Duration::from_secs(3), async {
      tokio::join!(upgrade_gpu_if_installed(base, &slow), foreground)
    }).await.expect("manual request must not wait for stalled DNS or a network timeout");
    assert_eq!(background.unwrap_err(), "DOWNLOAD_CANCELLED");
    assert!(!matches!(manual.unwrap_err(), DownloadError::Cancelled), "only the background download was cancelled");
    assert_eq!(usable_cli(base, Runtime::Gpu), Some(previous));
  }

  #[cfg(all(windows, target_arch = "x86_64"))]
  #[tokio::test]
  async fn offline_upgrade_preserves_the_old_pack_and_skips_an_uninstalled_one() {
    let _packs = TEST_PACKS.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let client = offline_client();
    upgrade_gpu_if_installed(base, &client).await.unwrap();
    let previous = stage_previous(base, Runtime::Gpu);
    assert!(upgrade_gpu_if_installed(base, &client).await.is_err());
    assert_eq!(usable_cli(base, Runtime::Gpu).as_ref(), Some(&previous));
    assert!(!runtime_is_installed(base, Runtime::Gpu));
    assert!(!base.join("models").exists());
  }

  #[cfg(all(windows, target_arch = "x86_64"))]
  #[test]
  fn vulkan_and_cpu_upgrades_retire_only_the_pack_that_has_a_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("local-asr");
    let old_cpu = stage_previous(&base, Runtime::Cpu);
    let old_gpu = stage_previous(&base, Runtime::Gpu);
    let current_gpu = runtime_cli_path(&base, Runtime::Gpu);
    crate::local_asr::tests::stage_test_cli(&current_gpu, gpu_zip_asset().unwrap().sha256);
    cleanup_legacy_assets_at(temp.path()).unwrap();
    assert!(!old_gpu.exists());
    assert_eq!(usable_cli(&base, Runtime::Cpu), Some(old_cpu));
    assert_eq!(usable_cli(&base, Runtime::Gpu), Some(current_gpu));
  }

  // A cached official archive runs the actual hash, extraction, selection and
  // next-launch cleanup without network access or touching the user's data.
  #[cfg(all(windows, target_arch = "x86_64"))]
  #[tokio::test]
  #[ignore]
  async fn verified_cached_archive_survives_concurrent_manual_and_automatic_upgrade() {
    let _packs = TEST_PACKS.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("local-asr");
    let previous = stage_previous(&base, Runtime::Gpu);
    let asset = gpu_zip_asset().unwrap();
    fs::copy(std::env::var("TYPEALOUD_TEST_RUNTIME_ARCHIVE").unwrap(), base.join(asset.rel_path)).unwrap();
    let client = offline_client();
    let cancel = CancellationToken::new();
    let trace = DownloadTrace::default();
    let (automatic, manual) = tokio::join!(
      upgrade_gpu_if_installed(&base, &client),
      install_gpu(&base, &client, &cancel, &|_| {}, &trace),
    );
    // If the manual request won or cancelled a pending HTTP request,
    // maintenance defers to it; neither interrupts verified extraction.
    assert!(automatic.is_ok() || matches!(automatic.as_ref().map_err(String::as_str), Err("runtime install busy" | "DOWNLOAD_CANCELLED")));
    manual.unwrap();
    assert_eq!(usable_cli(&base, Runtime::Gpu), Some(runtime_cli_path(&base, Runtime::Gpu)));
    assert!(previous.exists(), "in-flight workers retain their old files");
    assert!(!base.join("models").exists());
    cleanup_legacy_assets_at(temp.path()).unwrap();
    assert!(!previous.exists());
  }
}

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

mod engine_archive;

fn git(args: &[&str]) -> Option<String> {
  let out = Command::new("git").args(args).output().ok()?;
  if !out.status.success() {
    return None;
  }
  Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Microsoft's C++ runtime for llama-mtmd-cli.exe: its archives import these
/// DLLs without carrying them, and a clean Windows has none (docs/local-asr.md).
/// tauri.windows.conf.json bundles the staged copies.
const VC_RUNTIME_FILES: [&str; 3] = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];
/// The runtime must be at least as new as the newest toolset that built the
/// engine. ggml-vulkan.dll in llama.cpp b12651 was linked by 14.52.
const VC_RUNTIME_MIN: (u32, u32) = (14, 52);

/// `Redist/MSVC/14.52.36100/x64` in a path -> (14, 52, 36100)
fn redist_version(path: &Path) -> Option<(u32, u32, u32)> {
  let mut parts = path.iter().map(|part| part.to_string_lossy());
  parts.find(|part| part.eq_ignore_ascii_case("MSVC"))?;
  let version = parts.next()?;
  let mut numbers = version.split('.').map(|number| number.parse().ok());
  Some((numbers.next()??, numbers.next()??, numbers.next()??))
}

/// The target's folder name in Visual Studio's redistributables.
fn redist_arch() -> &'static str {
  match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
    Ok("aarch64") => "arm64",
    _ => "x64",
  }
}

/// The newest redistributable folder of any installed Visual Studio.
fn find_vc_runtime(arch: &str) -> Option<((u32, u32, u32), PathBuf)> {
  let program_files = std::env::var_os("ProgramFiles(x86)")?;
  let vswhere = Path::new(&program_files).join("Microsoft Visual Studio/Installer/vswhere.exe");
  let out = Command::new(vswhere)
    .args(["-products", "*", "-utf8", "-find"])
    .arg(format!(r"VC\Redist\MSVC\*\{arch}\Microsoft.VC*.CRT\msvcp140.dll"))
    .output()
    .ok()?;
  String::from_utf8_lossy(&out.stdout)
    .lines()
    .filter_map(|line| {
      let file = PathBuf::from(line.trim());
      Some((redist_version(&file)?, file.parent()?.to_path_buf()))
    })
    .filter(|(_, dir)| VC_RUNTIME_FILES.iter().all(|name| dir.join(name).is_file()))
    .max()
}

fn stage_vc_runtime() {
  if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
    return;
  }
  let staged = Path::new("target/vc-runtime");
  for name in VC_RUNTIME_FILES {
    println!("cargo:rerun-if-changed={}", staged.join(name).display());
  }
  if !cfg!(windows) {
    println!("cargo:warning=the Visual C++ runtime can only be staged on Windows");
    return;
  }
  let arch = redist_arch();
  let (version, source) = find_vc_runtime(arch).unwrap_or_else(|| {
    panic!("no {arch} Visual C++ redistributable files found: install the C++ build tools in the Visual Studio Installer")
  });
  if std::env::var("PROFILE").as_deref() == Ok("release") && (version.0, version.1) < VC_RUNTIME_MIN {
    panic!(
      "Visual C++ runtime {version:?} in {} is older than {VC_RUNTIME_MIN:?}, which the local engine needs: update Visual Studio",
      source.display()
    );
  }
  std::fs::create_dir_all(staged).expect("could not create the Visual C++ runtime folder");
  for name in VC_RUNTIME_FILES {
    let (from, to) = (source.join(name), staged.join(name));
    let wanted = std::fs::read(&from).expect("could not read a Visual C++ runtime file");
    if std::fs::read(&to).ok().as_ref() != Some(&wanted) {
      // fs::copy keeps the modification time, so this doesn't rerun the script.
      std::fs::copy(&from, &to).expect("could not stage a Visual C++ runtime file");
    }
  }
  println!("cargo:warning=bundling {arch} Visual C++ runtime {}.{}.{}", version.0, version.1, version.2);
}

fn main() {
  // The legacy objc macros still reference this feature gate on newer rustc.
  println!("cargo:rustc-check-cfg=cfg(feature, values(\"cargo-clippy\"))");

  // Build channel: official only when CI injects TYPEALOUD_OFFICIAL_BUILD
  // (release.yml); every local build — dev mode or packaged — stays "dev",
  // so a local build can never pass itself off as a release.
  println!("cargo:rerun-if-env-changed=TYPEALOUD_OFFICIAL_BUILD");
  let channel = if std::env::var_os("TYPEALOUD_OFFICIAL_BUILD").is_some() {
    "official"
  } else {
    "dev"
  };
  println!("cargo:rustc-env=TYPEALOUD_BUILD_CHANNEL={channel}");

  // Git provenance for the dev badge tooltip. Dirty-state changes alone don't
  // retrigger this script, but every packaged build bumps .dev-build-number
  // (below) which does, so packaged builds always embed fresh values.
  println!("cargo:rerun-if-changed=../.git/HEAD");
  let hash = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
  let dirty = git(&["status", "--porcelain"]).map(|s| !s.is_empty()).unwrap_or(false);
  println!("cargo:rustc-env=TYPEALOUD_GIT_HASH={hash}");
  println!("cargo:rustc-env=TYPEALOUD_GIT_DIRTY={dirty}");

  let build_time = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0);
  println!("cargo:rustc-env=TYPEALOUD_BUILD_TIME={build_time}");

  // Local dev build counter, bumped by scripts/bump-dev-build.js before every
  // packaged build. Absent in CI and on fresh clones → 0 (never displayed on
  // the official channel anyway).
  println!("cargo:rerun-if-changed=../.dev-build-number");
  let build_number = std::fs::read_to_string("../.dev-build-number")
    .ok()
    .and_then(|s| s.trim().parse::<u64>().ok())
    .unwrap_or(0);
  println!("cargo:rustc-env=TYPEALOUD_BUILD_NUMBER={build_number}");

  engine_archive::stage();

  // Before tauri_build, which fails when a bundled resource is missing.
  stage_vc_runtime();

  tauri_build::build()
}

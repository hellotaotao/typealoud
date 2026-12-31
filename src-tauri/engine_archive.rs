//! The llama.cpp CPU engine every app carries. The build downloads upstream's
//! release archive for the target once, checks its SHA-256 and embeds it
//! (src/local_asr/bundled_engine.rs), so nobody has to download it at first run.
use sha2::Digest;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Pinned llama.cpp release. Must stay ≥ b9173 (Qwen3-ASR repetition fix,
/// ggml-org/llama.cpp#22357). Upgrading requires re-verifying CLI flags,
/// stdout format, all sha256s, and a real-dictation regression, and moving the
/// GPU pack in local_asr.rs to the same build.
const LLAMA_BUILD: &str = "b12651";

/// Target OS, target architecture, upstream's name for the archive, SHA-256.
const ENGINES: [(&str, &str, &str, &str); 6] = [
  ("macos", "aarch64", "macos-arm64.tar.gz", "264fd872de61679c45ad57e1e21c2a2a54e29b35734ecf3d50f24166447ab8d2"),
  ("macos", "x86_64", "macos-x64.tar.gz", "34c19771545479a783d3b68c446383ab703033890c052d3ff0b860a5c9f59e56"),
  ("windows", "x86_64", "win-cpu-x64.zip", "b2d794fa7587aba29f654d717ff9b73e31caeabf50a7766692903008bbe0855d"),
  ("windows", "aarch64", "win-cpu-arm64.zip", "756a62761e476536f007c866d46fa14125f6ca32d98cee6af14685659bd9f244"),
  ("linux", "x86_64", "ubuntu-x64.tar.gz", "17b242259181d5b1b1f7719aba27929700a8b0dab39bfaef1b971a992b397b38"),
  ("linux", "aarch64", "ubuntu-arm64.tar.gz", "b4a8d17e16a1b42f6a1395dc5cd6967ec0d98005eb3be85b7eb893b082306ed4"),
];

fn matches(path: &Path, sha256: &str) -> bool {
  std::fs::read(path).is_ok_and(|bytes| format!("{:x}", sha2::Sha256::digest(bytes)) == sha256)
}

/// Puts the target's archive in target/llama-engine/ unless it is there already,
/// and tells the crate where it is.
pub fn stage() {
  let os = std::env::var("CARGO_CFG_TARGET_OS").expect("cargo sets the target OS");
  let arch = std::env::var("CARGO_CFG_TARGET_ARCH").expect("cargo sets the target architecture");
  let (_, _, suffix, sha256) = ENGINES
    .iter()
    .find(|engine| engine.0 == os && engine.1 == arch)
    .unwrap_or_else(|| panic!("no llama.cpp engine is pinned for {os} {arch}"));
  let name = format!("llama-{LLAMA_BUILD}-bin-{suffix}");
  let dir = std::env::current_dir().expect("no current folder").join("target").join("llama-engine");
  let archive = dir.join(&name);

  if !matches(&archive, sha256) {
    std::fs::create_dir_all(&dir).expect("could not create the engine folder");
    fetch(&name, &archive, sha256);
  }
  println!("cargo:rerun-if-changed={}", archive.display());
  println!("cargo:rustc-env=TYPEALOUD_LLAMA_BUILD={LLAMA_BUILD}");
  println!("cargo:rustc-env=TYPEALOUD_ENGINE_ARCHIVE={}", archive.display());
  println!("cargo:rustc-env=TYPEALOUD_ENGINE_SHA256={sha256}");
}

fn fetch(name: &str, archive: &Path, sha256: &str) {
  // Unique, so two builds running at once never write into the same file.
  let part: PathBuf = archive.with_file_name(format!("{name}.{}.part", std::process::id()));
  for url in [
    format!("https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_BUILD}/{name}"),
    format!("https://models.typealoud.app/runtime/llama.cpp/{LLAMA_BUILD}/{name}"),
  ] {
    let downloaded = Command::new("curl")
      .args(["--fail", "--location", "--silent", "--show-error", "--connect-timeout", "20"])
      .args(["--speed-limit", "20000", "--speed-time", "30", "--retry", "2", "--output"])
      .arg(&part)
      .arg(&url)
      .status()
      .is_ok_and(|status| status.success());
    if downloaded && matches(&part, sha256) {
      std::fs::rename(&part, archive).expect("could not move the engine archive into place");
      return;
    }
    println!("cargo:warning=the llama.cpp engine could not be fetched from {url}");
  }
  let _ = std::fs::remove_file(&part);
  panic!("no llama.cpp engine to embed: download {name} by hand into {}", archive.parent().unwrap().display());
}

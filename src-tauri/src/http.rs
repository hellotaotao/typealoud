//! The one place HTTP clients are made.
//!
//! reqwest 0.13 verifies server certificates through the operating system
//! (Windows' certificate store and chain engine, the macOS keychain, the system
//! roots on Linux), the same as the updater. A machine whose antivirus or
//! company proxy re-signs HTTPS with a root only the system knows therefore
//! reaches model downloads, cloud transcription and polish alike.
//!
//! reqwest is built without a bundled crypto provider (its default, aws-lc-rs,
//! needs a C toolchain on every build machine), and then panics when a client
//! is built before a process-wide provider is installed. Going through these
//! functions installs rustls's ring provider first.

use std::sync::Once;

fn install_crypto_provider() {
  static INSTALL: Once = Once::new();
  INSTALL.call_once(|| {
    // Err only means another provider got there first, which serves as well.
    let _ = rustls::crypto::ring::default_provider().install_default();
  });
}

/// A client builder that is safe to `build()`.
pub fn client_builder() -> reqwest::ClientBuilder {
  install_crypto_provider();
  reqwest::Client::builder()
}

/// A default client, like `reqwest::Client::new()`.
pub fn client() -> reqwest::Client {
  client_builder().build().expect("default HTTP client")
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn clients_are_only_built_here() {
    // A client built straight from reqwest panics if it comes before the
    // provider is installed, so every one must go through this module.
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src];
    let mut offenders = Vec::new();
    while let Some(dir) = stack.pop() {
      for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
          stack.push(path);
        } else if path.extension().is_some_and(|ext| ext == "rs") && !path.ends_with("http.rs") {
          let text = std::fs::read_to_string(&path).unwrap();
          if text.contains(concat!("reqwest::Client::", "builder(")) || text.contains(concat!("reqwest::Client::", "new(")) {
            offenders.push(path.display().to_string());
          }
        }
      }
    }
    assert!(offenders.is_empty(), "build clients with crate::http: {offenders:?}");
  }

  #[test]
  fn a_default_client_builds() {
    client();
  }

  // Needs the network: run with `cargo test -- --ignored`.
  #[tokio::test]
  #[ignore]
  async fn reaches_every_host_the_app_talks_to() {
    let client = client();
    for url in [
      "https://huggingface.co/",
      "https://modelscope.cn/",
      "https://github.com/",
      "https://typealoud.app/",
      "https://openrouter.ai/",
      "https://api.openai.com/",
      "https://eu.i.posthog.com/",
    ] {
      let response = client.head(url).send().await;
      assert!(response.is_ok(), "{url}: {response:?}");
    }
  }
}

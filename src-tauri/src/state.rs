use crate::hotkey::HotkeyHandle;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub struct ActiveTranscription {
  pub session_id: Option<u64>,
  pub cancellation: CancellationToken,
}

pub struct LocalModelDownload {
  pub model: String,
  pub cancellation: CancellationToken,
}

pub struct AppState {
  pub hotkey: Mutex<Option<HotkeyHandle>>,
  pub active_transcriptions: Mutex<HashMap<u64, ActiveTranscription>>,
  pub next_transcription_id: AtomicU64,
  pub accessibility: Mutex<Option<bool>>,
  /// Last capture observation for this process only; never an OS permission grant.
  #[cfg(windows)]
  pub microphone: Mutex<crate::microphone::CaptureMicrophoneState>,
  /// Shared HTTP client for transcription requests. Reused across calls so we
  /// keep connection/TLS pooling instead of re-handshaking on every utterance,
  /// and carries the request timeouts so a hung network can't wedge the UI.
  pub http_client: reqwest::Client,
  /// Limits anonymous polish preconnect probes independently for each host.
  pub polish_probe_at: Mutex<HashMap<crate::polish::Route, Instant>>,
  /// Cancellation token of the in-flight local-model download, if any
  /// (single-flight guard for download_local_model).
  pub local_model_download: Mutex<Option<LocalModelDownload>>,
  /// Cancellation token of the in-flight GPU runtime download, if any.
  /// Separate from the model download so the two can never block each other.
  pub gpu_runtime_download: Mutex<Option<CancellationToken>>,
  /// Update downloaded and waiting for the user to restart (tray/settings).
  pub pending_update: Mutex<Option<crate::updater::PendingUpdate>>,
  /// Last known updater status, mirrored to the frontend as `update-status`.
  pub update_status: Mutex<crate::updater::UpdateStatus>,
}

impl Default for AppState {
  fn default() -> Self {
    Self {
      hotkey: Mutex::new(None),
      active_transcriptions: Mutex::new(HashMap::new()),
      next_transcription_id: AtomicU64::new(0),
      accessibility: Mutex::new(None),
      #[cfg(windows)]
      microphone: Mutex::new(crate::microphone::CaptureMicrophoneState::default()),
      http_client: crate::http::client_builder()
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .expect("failed to build transcription HTTP client"),
      polish_probe_at: Mutex::new(HashMap::new()),
      local_model_download: Mutex::new(None),
      gpu_runtime_download: Mutex::new(None),
      pending_update: Mutex::new(None),
      update_status: Mutex::new(crate::updater::UpdateStatus::default()),
    }
  }
}

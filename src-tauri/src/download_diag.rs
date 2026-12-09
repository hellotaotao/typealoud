//! Structured diagnostics for local engine downloads (Qwen models, Nemotron and
//! their runtime archives).
//!
//! Every failure is classified where it happens: the HTTP request, the body
//! stream, the `.part` write, size/SHA-256 verification, the rename into place
//! or the archive extraction. Callers never parse error strings. The anonymous
//! `model_download` event (usage.rs, PRIVACY.md) carries only the fixed labels
//! and numbers below; the readable `detail`, which may name hosts and paths,
//! stays on this computer (the Settings message and the log).

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

/// The terminal error string the Settings page already understands.
pub const CANCELLED: &str = "DOWNLOAD_CANCELLED";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
  /// The model weights.
  Model,
  /// Qwen's audio encoder (`mmproj-*.gguf`).
  AudioProjector,
  /// A runtime archive (llama.cpp or nemo-speech).
  Runtime,
}

impl AssetKind {
  pub fn label(self) -> &'static str {
    match self {
      Self::Model => "model",
      Self::AudioProjector => "audio_projector",
      Self::Runtime => "runtime",
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
  /// Directories, the HTTP client, stale files: before any request.
  Prepare,
  /// Sending the request and reading the response status.
  Request,
  /// Reading the response body.
  Transfer,
  /// Writing the `.part` file.
  Write,
  /// Size and SHA-256 check of a finished `.part` or cached archive.
  Verify,
  /// Moving the verified `.part` to its final name.
  Finalize,
  /// Unpacking a runtime archive.
  Extract,
  /// Marking an extracted runtime as installed.
  Install,
}

impl Stage {
  pub fn label(self) -> &'static str {
    match self {
      Self::Prepare => "prepare",
      Self::Request => "request",
      Self::Transfer => "transfer",
      Self::Write => "write",
      Self::Verify => "verify",
      Self::Finalize => "finalize",
      Self::Extract => "extract",
      Self::Install => "install",
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
  /// No response or connection within the time limit.
  Timeout,
  /// The body stopped arriving.
  Stalled,
  /// Our own slow-source rule moved on to the next source.
  TooSlow,
  /// Connection refused, reset, unreachable or not resolvable.
  Connect,
  /// TLS failed for a reason other than the certificate.
  Tls,
  /// The server's certificate was not trusted (an HTTPS-inspecting proxy or
  /// antivirus presents its own certificate).
  TlsCertificate,
  HttpStatus,
  /// The body broke off mid-transfer.
  Body,
  Request,
  AccessDenied,
  /// Another process holds the file (Windows sharing or lock violation).
  FileLocked,
  DiskFull,
  NotFound,
  Io,
  SizeMismatch,
  HashMismatch,
  ArchiveInvalid,
  ExecutableMissing,
  Unsupported,
  Internal,
}

impl ErrorKind {
  pub fn label(self) -> &'static str {
    match self {
      Self::Timeout => "timeout",
      Self::Stalled => "stalled",
      Self::TooSlow => "too_slow",
      Self::Connect => "connect",
      Self::Tls => "tls",
      Self::TlsCertificate => "tls_certificate",
      Self::HttpStatus => "http_status",
      Self::Body => "body",
      Self::Request => "request",
      Self::AccessDenied => "access_denied",
      Self::FileLocked => "file_locked",
      Self::DiskFull => "disk_full",
      Self::NotFound => "not_found",
      Self::Io => "io",
      Self::SizeMismatch => "size_mismatch",
      Self::HashMismatch => "hash_mismatch",
      Self::ArchiveInvalid => "archive_invalid",
      Self::ExecutableMissing => "executable_missing",
      Self::Unsupported => "unsupported",
      Self::Internal => "internal",
    }
  }
}

/// Which download host an asset came from. Only the configured URL's host is
/// classified, never a redirect target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
  HuggingFace,
  ModelScope,
  GitHub,
  /// TypeAloud's own mirror (`typealoud.app/download`).
  TypeAloud,
  Other,
  /// A complete `.part` already on disk, checked without any request.
  Cache,
}

impl Source {
  pub fn of(url: &str) -> Self {
    let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host).split(':').next().unwrap_or("");
    let under = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if under("huggingface.co") || under("hf.co") {
      Self::HuggingFace
    } else if under("modelscope.cn") {
      Self::ModelScope
    } else if under("github.com") || under("githubusercontent.com") {
      Self::GitHub
    } else if under("typealoud.app") {
      Self::TypeAloud
    } else {
      Self::Other
    }
  }

  pub fn label(self) -> &'static str {
    match self {
      Self::HuggingFace => "huggingface",
      Self::Cache => "cache",
      Self::ModelScope => "modelscope",
      Self::GitHub => "github",
      Self::TypeAloud => "typealoud",
      Self::Other => "other",
    }
  }
}

/// The host part of a URL, for readable local messages only.
pub fn host_of(url: &str) -> &str {
  url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or(url)
}

#[derive(Clone, Debug)]
pub struct Failure {
  pub asset: Option<AssetKind>,
  pub stage: Stage,
  pub kind: ErrorKind,
  pub http_status: Option<u16>,
  pub os_error: Option<i32>,
  pub source: Option<Source>,
  /// Readable, local only (Settings message and log).
  pub detail: String,
}

impl fmt::Display for Failure {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.detail)
  }
}

impl Failure {
  pub fn new(stage: Stage, kind: ErrorKind, detail: impl Into<String>) -> Self {
    Self {
      asset: None,
      stage,
      kind,
      http_status: None,
      os_error: None,
      source: None,
      detail: detail.into(),
    }
  }

  pub fn io(stage: Stage, context: &str, error: &io::Error) -> Self {
    let (kind, os_error) = classify_io(error);
    Self { os_error, ..Self::new(stage, kind, format!("{context}: {error}")) }
  }

  /// An `anyhow` error from shared helpers; classified by the I/O error it
  /// wraps, if any.
  pub fn anyhow(stage: Stage, error: &anyhow::Error) -> Self {
    let detail = format!("{error:#}");
    match error.chain().find_map(|cause| cause.downcast_ref::<io::Error>()) {
      Some(io_error) => {
        let (kind, os_error) = classify_io(io_error);
        Self { os_error, ..Self::new(stage, kind, detail) }
      }
      None => Self::new(stage, ErrorKind::Internal, detail),
    }
  }

  pub fn http(stage: Stage, error: &reqwest::Error) -> Self {
    let (kind, os_error) = classify_reqwest(error);
    Self { os_error, ..Self::new(stage, kind, error_with_causes(error)) }
  }

  pub fn status(status: reqwest::StatusCode) -> Self {
    Self {
      http_status: Some(status.as_u16()),
      ..Self::new(Stage::Request, ErrorKind::HttpStatus, format!("HTTP {status}"))
    }
  }

  /// Fill in the asset unless an inner call already named it.
  pub fn asset(mut self, asset: AssetKind) -> Self {
    self.asset.get_or_insert(asset);
    self
  }

  pub fn source(mut self, source: Source) -> Self {
    self.source.get_or_insert(source);
    self
  }

  /// One source's outcome as fixed labels: `"huggingface:http_403"`,
  /// `"modelscope:connect_10060"`, `"cache:hash_mismatch"`.
  pub fn source_label(&self) -> String {
    let source = self.source.map_or("unknown", Source::label);
    match (self.http_status, self.os_error) {
      (Some(code), _) => format!("{source}:http_{code}"),
      (None, Some(code)) => format!("{source}:{}_{code}", self.kind.label()),
      (None, None) => format!("{source}:{}", self.kind.label()),
    }
  }

}

#[derive(Debug)]
pub enum DownloadError {
  Cancelled,
  Failed(Box<Failure>),
}

impl fmt::Display for DownloadError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::Cancelled => f.write_str(CANCELLED),
      Self::Failed(failure) => failure.fmt(f),
    }
  }
}

impl From<Failure> for DownloadError {
  fn from(failure: Failure) -> Self {
    Self::Failed(Box::new(failure))
  }
}

impl DownloadError {
  pub fn failure(&self) -> Option<&Failure> {
    match self {
      Self::Failed(failure) => Some(failure),
      Self::Cancelled => None,
    }
  }
}

/// What happened during one download attempt (one press of "Download"),
/// across all of its assets. Shared by reference with the download code.
/// Enough for every source of every file in one attempt, with a retry each.
const MAX_SOURCE_FAILURES: usize = 12;

#[derive(Debug, Default)]
pub struct DownloadTrace {
  total: u64,
  progress: AtomicU64,
  mirror_switched: AtomicBool,
  resumed: AtomicBool,
  /// Every source failure of the attempt, across all its files, in order.
  source_failures: Mutex<Vec<String>>,
}

impl DownloadTrace {
  pub fn new(total: u64) -> Self {
    Self { total, ..Self::default() }
  }

  /// Aggregate bytes on disk so far (already present assets included).
  pub fn progress(&self, bytes: u64) {
    self.progress.fetch_max(bytes, Ordering::Relaxed);
  }

  /// A source after the first one in the try order was used.
  pub fn switched_source(&self) {
    self.mirror_switched.store(true, Ordering::Relaxed);
  }

  /// A server honoured a Range request and an earlier `.part` was continued.
  pub fn resumed(&self) {
    self.resumed.store(true, Ordering::Relaxed);
  }

  /// Record a source that failed. Kept for the whole attempt, so an earlier
  /// source's error survives a mirror that succeeded and a later step that
  /// failed.
  pub fn source_failed(&self, failure: &Failure) {
    let mut failures = self.source_failures.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if failures.len() < MAX_SOURCE_FAILURES {
      failures.push(failure.source_label());
    }
  }

  /// `"huggingface:http_403,modelscope:connect_10060"`, or `None` when no
  /// source failed.
  pub fn source_trail(&self) -> Option<String> {
    let failures = self.source_failures.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    (!failures.is_empty()).then(|| failures.join(","))
  }

  pub fn mirror_switched(&self) -> bool {
    self.mirror_switched.load(Ordering::Relaxed)
  }

  pub fn was_resumed(&self) -> bool {
    self.resumed.load(Ordering::Relaxed)
  }

  /// Coarse share of the whole download reached before the attempt ended.
  pub fn progress_bucket(&self) -> &'static str {
    let done = self.progress.load(Ordering::Relaxed);
    if done == 0 {
      return "0";
    }
    if self.total == 0 || done >= self.total {
      return "100";
    }
    match done.saturating_mul(100) / self.total {
      0..=24 => "0-25",
      25..=49 => "25-50",
      50..=74 => "50-75",
      _ => "75-100",
    }
  }
}

/// Deletes a `.part` that failed its size or checksum check. A network `.part`
/// that cannot be deleted is left to the next source, which restarts or
/// overwrites it; a complete cached one that cannot be deleted ends the
/// attempt, since retrying would check the same file again forever.
pub fn discard_rejected_part(path: &std::path::Path, cached: bool) -> Result<(), Failure> {
  match std::fs::remove_file(path) {
    Ok(()) => Ok(()),
    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
    Err(_) if !cached => Ok(()),
    Err(error) => {
      Err(Failure::io(Stage::Verify, "could not delete the damaged cached download", &error).source(Source::Cache))
    }
  }
}

/// Sends a download request. Gives up when `cancel` fires (as a cancel, not an
/// error) or when no response headers arrive within `stall`: a blocked host
/// often accepts the connection and then goes silent, which the connect
/// timeout alone never catches.
pub async fn send(
  request: reqwest::RequestBuilder,
  cancel: &CancellationToken,
  stall: Duration,
) -> Result<reqwest::Response, DownloadError> {
  tokio::select! {
    _ = cancel.cancelled() => Err(DownloadError::Cancelled),
    response = tokio::time::timeout(stall, request.send()) => {
      let no_response = format!("no response in {}s", stall.as_secs());
      Ok(
        response
          .map_err(|_| Failure::new(Stage::Request, ErrorKind::Timeout, no_response))?
          .map_err(|e| Failure::http(Stage::Request, &e))?,
      )
    }
  }
}

/// The next body chunk, under the same cancel and `stall` rules as `send`.
pub async fn next_chunk(
  response: &mut reqwest::Response,
  cancel: &CancellationToken,
  stall: Duration,
) -> Result<Option<impl std::ops::Deref<Target = [u8]>>, DownloadError> {
  tokio::select! {
    _ = cancel.cancelled() => Err(DownloadError::Cancelled),
    chunk = tokio::time::timeout(stall, response.chunk()) => {
      let stalled = format!("stalled for {}s", stall.as_secs());
      Ok(
        chunk
          .map_err(|_| Failure::new(Stage::Transfer, ErrorKind::Stalled, stalled))?
          .map_err(|e| Failure::http(Stage::Transfer, &e))?,
      )
    }
  }
}

/// `model_download` event properties for one finished attempt: fixed labels,
/// booleans and numbers only, never `detail`, URLs or paths.
pub fn event_properties(result: &Result<(), DownloadError>, trace: &DownloadTrace) -> Map<String, Value> {
  let mut properties = Map::new();
  let label = match result {
    Ok(()) => "ok",
    Err(DownloadError::Cancelled) => "cancelled",
    Err(DownloadError::Failed(_)) => "error",
  };
  properties.insert("result".into(), json!(label));
  properties.insert("mirror_switched".into(), json!(trace.mirror_switched()));
  properties.insert("resumed".into(), json!(trace.was_resumed()));
  // Also on success: which sources failed before one worked.
  if let Some(trail) = trace.source_trail() {
    properties.insert("source_trail".into(), json!(trail));
  }
  let Err(error) = result else {
    return properties;
  };
  properties.insert("progress_bucket".into(), json!(trace.progress_bucket()));
  let Some(failure) = error.failure() else {
    return properties;
  };
  if let Some(asset) = failure.asset {
    properties.insert("asset_kind".into(), json!(asset.label()));
  }
  properties.insert("stage".into(), json!(failure.stage.label()));
  properties.insert("error_kind".into(), json!(failure.kind.label()));
  if let Some(code) = failure.http_status {
    properties.insert("http_status".into(), json!(code));
  }
  if let Some(code) = failure.os_error {
    properties.insert("os_error_code".into(), json!(code));
  }
  if let Some(source) = failure.source {
    properties.insert("source".into(), json!(source.label()));
  }
  properties
}

/// One log line with the same fields plus the local-only detail.
pub fn log_outcome(model: &str, result: &Result<(), DownloadError>, trace: &DownloadTrace) {
  let fields = Value::Object(event_properties(result, trace));
  match result {
    Err(DownloadError::Failed(failure)) => {
      log::warn!("model_download model={model} {fields} detail={}", failure.detail)
    }
    _ => log::info!("model_download model={model} {fields}"),
  }
}

pub fn classify_io(error: &io::Error) -> (ErrorKind, Option<i32>) {
  let code = error.raw_os_error();
  (io_kind(error.kind(), code, cfg!(windows)), code)
}

/// Raw OS codes first: Windows reports a held file as PermissionDenied or
/// Uncategorized depending on the call, and the code is what tells "locked"
/// (32/33) from "denied" (5).
fn io_kind(kind: io::ErrorKind, code: Option<i32>, windows: bool) -> ErrorKind {
  if windows {
    match code {
      // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION, ERROR_USER_MAPPED_FILE
      Some(32 | 33 | 1224) => return ErrorKind::FileLocked,
      // ERROR_ACCESS_DENIED
      Some(5) => return ErrorKind::AccessDenied,
      // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL
      Some(39 | 112) => return ErrorKind::DiskFull,
      _ => {}
    }
  } else if matches!(code, Some(28) | Some(69)) {
    // ENOSPC, and EDQUOT on macOS
    return ErrorKind::DiskFull;
  }
  match kind {
    io::ErrorKind::PermissionDenied => ErrorKind::AccessDenied,
    io::ErrorKind::NotFound => ErrorKind::NotFound,
    io::ErrorKind::TimedOut => ErrorKind::Timeout,
    _ => ErrorKind::Io,
  }
}

fn classify_reqwest(error: &reqwest::Error) -> (ErrorKind, Option<i32>) {
  let os_error = scan_chain(error, &mut |cause| {
    cause.downcast_ref::<io::Error>().and_then(io::Error::raw_os_error)
  });
  let tls = scan_chain(error, &mut |cause| {
    cause.downcast_ref::<rustls::Error>().map(|tls| match tls {
      rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented => ErrorKind::TlsCertificate,
      _ => ErrorKind::Tls,
    })
  });
  let kind = if let Some(kind) = tls {
    kind
  } else if error.is_timeout() {
    ErrorKind::Timeout
  } else if error.is_connect() {
    ErrorKind::Connect
  } else if error.is_body() || error.is_decode() {
    ErrorKind::Body
  } else {
    ErrorKind::Request
  };
  (kind, os_error)
}

/// Walk an error's causes, including the error an `io::Error` wraps (its own
/// `source()` skips that one, and TLS errors travel inside it).
fn scan_chain<R>(
  error: &(dyn std::error::Error + 'static),
  probe: &mut dyn FnMut(&(dyn std::error::Error + 'static)) -> Option<R>,
) -> Option<R> {
  let mut current = Some(error);
  let mut depth = 0;
  while let Some(cause) = current {
    if depth > 16 {
      return None;
    }
    depth += 1;
    if let Some(found) = probe(cause) {
      return Some(found);
    }
    if let Some(inner) = cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
      if let Some(found) = scan_chain(inner, probe) {
        return Some(found);
      }
    }
    current = cause.source();
  }
  None
}

/// reqwest's own message is often just "error sending request"; the cause
/// says what actually happened. Local message only.
fn error_with_causes(error: &reqwest::Error) -> String {
  let mut text = error.to_string();
  let mut cause = std::error::Error::source(error);
  while let Some(next) = cause {
    let part = next.to_string();
    if !text.contains(&part) {
      text.push_str(": ");
      text.push_str(&part);
    }
    cause = next.source();
  }
  text
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn windows_codes_separate_locked_denied_and_full() {
    use io::ErrorKind as K;
    assert_eq!(io_kind(K::PermissionDenied, Some(32), true), ErrorKind::FileLocked);
    assert_eq!(io_kind(K::Other, Some(33), true), ErrorKind::FileLocked);
    assert_eq!(io_kind(K::PermissionDenied, Some(5), true), ErrorKind::AccessDenied);
    assert_eq!(io_kind(K::Other, Some(112), true), ErrorKind::DiskFull);
    // The same numbers mean something else on unix (EPIPE, EIO).
    assert_eq!(io_kind(K::BrokenPipe, Some(32), false), ErrorKind::Io);
    assert_eq!(io_kind(K::Other, Some(5), false), ErrorKind::Io);
    assert_eq!(io_kind(K::Other, Some(28), false), ErrorKind::DiskFull);
    assert_eq!(io_kind(K::PermissionDenied, Some(13), false), ErrorKind::AccessDenied);
    assert_eq!(io_kind(K::NotFound, Some(2), false), ErrorKind::NotFound);
  }

  #[test]
  fn sources_are_classified_by_configured_host_only() {
    assert_eq!(Source::of("https://huggingface.co/a/b"), Source::HuggingFace);
    assert_eq!(Source::of("https://modelscope.cn/models/x"), Source::ModelScope);
    assert_eq!(Source::of("https://github.com/ggml-org/x"), Source::GitHub);
    assert_eq!(Source::of("https://typealoud.app/download/runtime/x"), Source::TypeAloud);
    assert_eq!(Source::of("http://127.0.0.1:4000/x"), Source::Other);
    assert_eq!(Source::of("https://evil.com/huggingface.co/x"), Source::Other);
    assert_eq!(Source::of("https://nothuggingface.co/x"), Source::Other);
  }

  #[test]
  fn certificate_errors_are_told_apart_inside_io_errors() {
    let inner = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
    let wrapped = io::Error::new(io::ErrorKind::InvalidData, inner);
    let found = scan_chain(&wrapped, &mut |cause| {
      cause.downcast_ref::<rustls::Error>().map(|_| ())
    });
    assert!(found.is_some(), "io::Error::source() alone skips the wrapped error");
  }

  #[test]
  fn progress_buckets_cover_the_whole_range() {
    let trace = DownloadTrace::new(1000);
    assert_eq!(trace.progress_bucket(), "0");
    trace.progress(1);
    assert_eq!(trace.progress_bucket(), "0-25");
    trace.progress(500);
    assert_eq!(trace.progress_bucket(), "50-75");
    trace.progress(10);
    assert_eq!(trace.progress_bucket(), "50-75", "progress only moves forward");
    trace.progress(999);
    assert_eq!(trace.progress_bucket(), "75-100");
    trace.progress(1000);
    assert_eq!(trace.progress_bucket(), "100");
  }

  #[test]
  fn event_properties_carry_only_fixed_labels_and_numbers() {
    let mut first = Failure::status(reqwest::StatusCode::FORBIDDEN).source(Source::HuggingFace);
    first.detail = "huggingface.co: HTTP 403 Forbidden".into();
    let disk_full = if cfg!(windows) { 112 } else { 28 };
    let second = Failure::io(
      Stage::Write,
      "could not write C:\\Users\\Alice\\AppData\\x.part",
      &io::Error::from_raw_os_error(disk_full),
    )
    .source(Source::ModelScope);
    let mut primary = first.clone();
    primary.detail = "failed to download models/x.gguf: see the log".into();
    let error = DownloadError::from(primary.asset(AssetKind::AudioProjector));
    let trace = DownloadTrace::new(100);
    trace.source_failed(&first);
    trace.source_failed(&second);
    trace.progress(30);
    trace.switched_source();
    let properties = event_properties(&Err(error), &trace);
    let allowed = [
      "result", "mirror_switched", "resumed", "progress_bucket", "asset_kind", "stage",
      "error_kind", "http_status", "os_error_code", "source", "source_trail",
    ];
    for (key, value) in &properties {
      assert!(allowed.contains(&key.as_str()), "unexpected key {key}");
      let text = value.to_string();
      assert!(!text.contains('/') && !text.contains('\\') && !text.contains("Alice"), "{key}={text}");
    }
    assert_eq!(properties["result"], "error");
    assert_eq!(properties["asset_kind"], "audio_projector");
    assert_eq!(properties["stage"], "request");
    assert_eq!(properties["error_kind"], "http_status");
    assert_eq!(properties["http_status"], 403);
    assert_eq!(properties["source"], "huggingface");
    let disk_full_label = format!("huggingface:http_403,modelscope:disk_full_{disk_full}");
    assert_eq!(properties["source_trail"], disk_full_label.as_str());
    assert_eq!(properties["progress_bucket"], "25-50");
    assert_eq!(properties["mirror_switched"], true);
  }

  #[test]
  fn success_and_cancel_carry_no_error_fields() {
    let trace = DownloadTrace::new(100);
    trace.switched_source();
    let ok = event_properties(&Ok(()), &trace);
    assert_eq!(ok["result"], "ok");
    assert_eq!(ok["mirror_switched"], true);
    assert!(!ok.contains_key("error_kind") && !ok.contains_key("progress_bucket"));
    let cancelled = event_properties(&Err(DownloadError::Cancelled), &trace);
    assert_eq!(cancelled["result"], "cancelled");
    assert!(cancelled.contains_key("progress_bucket") && !cancelled.contains_key("error_kind"));
    assert_eq!(DownloadError::Cancelled.to_string(), CANCELLED);
  }
}

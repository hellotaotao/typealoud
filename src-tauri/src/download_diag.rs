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
use std::time::{Duration, Instant};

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

/// Why a server refused a file with 403, read from the start of its error
/// body (the XML that S3-style storage behind Hugging Face's and ModelScope's
/// CDNs returns). Only these labels leave the computer, never the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
  /// The signed link had expired (a slow or paused download, or a wrong clock).
  SignatureExpired,
  /// The signature did not match the request (often a proxy that rewrote it).
  SignatureMismatch,
  /// The storage refused access without saying more.
  AccessDenied,
  /// No recognisable reason in the body.
  Unknown,
}

impl Denied {
  pub fn label(self) -> &'static str {
    match self {
      Self::SignatureExpired => "signature_expired",
      Self::SignatureMismatch => "signature_mismatch",
      Self::AccessDenied => "access_denied",
      Self::Unknown => "unknown",
    }
  }

  /// Classify a 403 body. Expiry is checked first: S3 and Alibaba OSS report
  /// an expired link as `<Code>AccessDenied</Code>` with "Request has expired".
  pub fn of_body(body: &str) -> Self {
    let lower = body.to_ascii_lowercase();
    if lower.contains("request has expired") || lower.contains("requestexpired") || lower.contains("expiredtoken") {
      Self::SignatureExpired
    } else if lower.contains("signaturedoesnotmatch") {
      Self::SignatureMismatch
    } else if lower.contains("<code>accessdenied</code>") {
      Self::AccessDenied
    } else {
      Self::Unknown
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
  CloudflareR2,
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
    } else if host.eq_ignore_ascii_case("models.typealoud.app") {
      Self::CloudflareR2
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
      Self::CloudflareR2 => "cloudflare_r2",
      Self::TypeAloud => "typealoud",
      Self::Other => "other",
    }
  }
}

/// The host part of a URL, for readable local messages only.
pub fn host_of(url: &str) -> &str {
  url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or(url)
}

/// Which kind of server gave the final response for a source, after any
/// redirects: the source's own site, its file CDN, something else, or unknown
/// when no response arrived. Only these labels leave the computer, never a
/// host name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
  Origin,
  Cdn,
  Other,
  Unknown,
}

impl Endpoint {
  pub fn label(self) -> &'static str {
    match self {
      Self::Origin => "origin",
      Self::Cdn => "cdn",
      Self::Other => "other",
      Self::Unknown => "unknown",
    }
  }

  /// Classify the host that answered `configured` (a source URL) after
  /// redirects. CDN hosts are listed per source from where each one actually
  /// redirects its files (checked 2026-12-11): Hugging Face to `*.cdn.hf.co`
  /// (formerly `cdn-lfs*`, Xet storage under `xethub.hf.co`), ModelScope to
  /// `cdn-*.modelscope.cn` or Alibaba Cloud storage, GitHub releases to
  /// `*.githubusercontent.com`.
  pub fn classify(configured: &str, final_url: &reqwest::Url) -> Self {
    Self::classify_source(Source::of(configured), configured, final_url)
  }

  pub fn classify_source(source: Source, configured: &str, final_url: &reqwest::Url) -> Self {
    let Some(host) = final_url.host_str() else { return Self::Unknown };
    let host = host.to_ascii_lowercase();
    let under = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    let (cdn, origin) = match source {
      Source::HuggingFace => (
        under("cdn.hf.co") || under("xethub.hf.co")
          || (host.starts_with("cdn-lfs") && (under("huggingface.co") || under("hf.co"))),
        under("huggingface.co") || under("hf.co"),
      ),
      Source::ModelScope => (
        (host.starts_with("cdn-") && under("modelscope.cn")) || under("aliyuncs.com"),
        under("modelscope.cn"),
      ),
      Source::GitHub => (under("githubusercontent.com"), under("github.com")),
      Source::TypeAloud => (under("vercel-storage.com"), under("typealoud.app")),
      Source::CloudflareR2 | Source::Other | Source::Cache => {
        let configured_host = reqwest::Url::parse(configured).ok().and_then(|url| url.host_str().map(str::to_ascii_lowercase));
        (false, configured_host.as_deref() == Some(host.as_str()))
      }
    };
    if cdn {
      Self::Cdn
    } else if origin {
      Self::Origin
    } else {
      Self::Other
    }
  }
}

/// What started a download attempt, as far as the app can prove it: a click in
/// Settings or onboarding, or the setup guide itself, which starts the chosen
/// model once per run while setup is unfinished. A first click cannot be told apart from one after an
/// earlier run that left nothing on disk, so that case stays unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
  /// The user started it again after an earlier attempt for the same model:
  /// one in this run of the app, or one that left files on disk.
  UserRetry,
  /// The setup guide started or resumed it without a click.
  Automatic,
  Unknown,
}

impl Trigger {
  pub fn label(self) -> &'static str {
    match self {
      Self::UserRetry => "user_retry",
      Self::Automatic => "automatic",
      Self::Unknown => "unknown",
    }
  }
}

static ATTEMPTED_THIS_RUN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Classify a user-started attempt for `model` and remember it for the rest of
/// this run. `files_on_disk`: an earlier attempt left part of this model's
/// own downloads behind (not the bundled runtime).
pub fn user_trigger(model: &str, files_on_disk: bool) -> Trigger {
  let mut attempted = ATTEMPTED_THIS_RUN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
  let earlier_this_run = attempted.iter().any(|seen| seen == model);
  if !earlier_this_run {
    attempted.push(model.to_owned());
  }
  if earlier_this_run || files_on_disk {
    Trigger::UserRetry
  } else {
    Trigger::Unknown
  }
}

/// What one request to one source did on the wire, filled in as it goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WireNote {
  /// Set once a response arrived; `None` means none did.
  pub endpoint: Option<Endpoint>,
  /// The request asked for `Range: bytes=N-` to continue a `.part`.
  pub range: bool,
  /// The server answered 206 and the `.part` was continued.
  pub resumed: bool,
}

/// How one source's turn ended, in fixed labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
  Ok,
  Cancelled,
  /// `"http_403"`, `"connect_10061"`, `"hash_mismatch"`: see `Failure::outcome_label`;
  /// with the reason a 403 gave, when it gave one.
  Failed(String, Option<Denied>),
}

impl Outcome {
  pub fn failed(failure: &Failure) -> Self {
    Self::Failed(failure.outcome_label(), failure.denied)
  }

  fn label(&self) -> &str {
    match self {
      Self::Ok => "ok",
      Self::Cancelled => "cancelled",
      Self::Failed(label, _) => label,
    }
  }
}

/// One source's turn at one file: a network request, or the check of a
/// complete `.part` already on disk (`source` = cache, no request).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAttempt {
  pub asset: AssetKind,
  pub source: Source,
  pub wire: WireNote,
  pub outcome: Outcome,
}

impl SourceAttempt {
  fn to_json(&self) -> Value {
    let mut entry = Map::new();
    entry.insert("asset_kind".into(), json!(self.asset.label()));
    entry.insert("source".into(), json!(self.source.label()));
    if self.source != Source::Cache {
      entry.insert("endpoint".into(), json!(self.wire.endpoint.unwrap_or(Endpoint::Unknown).label()));
      entry.insert("range".into(), json!(self.wire.range));
      entry.insert("resumed".into(), json!(self.wire.resumed));
    }
    entry.insert("outcome".into(), json!(self.outcome.label()));
    if let Outcome::Failed(_, Some(denied)) = self.outcome {
      entry.insert("denied".into(), json!(denied.label()));
    }
    Value::Object(entry)
  }
}

#[derive(Clone, Debug)]
pub struct Failure {
  pub asset: Option<AssetKind>,
  pub stage: Stage,
  pub kind: ErrorKind,
  pub http_status: Option<u16>,
  pub os_error: Option<i32>,
  pub source: Option<Source>,
  /// For a 403: why the server refused, from its error body.
  pub denied: Option<Denied>,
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
      denied: None,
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
    format!("{}:{}", self.source.map_or("unknown", Source::label), self.outcome_label())
  }

  /// `"http_403"`, `"connect_10060"`, `"hash_mismatch"`.
  pub fn outcome_label(&self) -> String {
    match (self.http_status, self.os_error) {
      (Some(code), _) => format!("http_{code}"),
      (None, Some(code)) => format!("{}_{code}", self.kind.label()),
      (None, None) => self.kind.label().to_owned(),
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

/// Keep room for both Qwen files and the runtime, including rejected partials
/// already on disk and the final mirror's extra tries.
const MAX_SOURCE_FAILURES: usize = 18;
const MAX_SOURCE_ATTEMPTS: usize = 20;

/// What happened during one download attempt (one press of "Download"),
/// across all of its assets. Shared by reference with the download code.
#[derive(Debug, Default)]
pub struct DownloadTrace {
  total: u64,
  started: Option<Instant>,
  trigger: Option<Trigger>,
  progress: AtomicU64,
  mirror_switched: AtomicBool,
  resumed: AtomicBool,
  /// Every source failure of the attempt, across all its files, in order.
  source_failures: Mutex<Vec<String>>,
  /// Every source turn of the attempt, successes and cache checks included.
  source_attempts: Mutex<Vec<SourceAttempt>>,
  /// Whether mainland-China sources were put first (the time-zone rule).
  prefer_cn: Option<bool>,
  /// Windows only: the kind of system proxy set, never its address.
  system_proxy: Option<&'static str>,
}

impl DownloadTrace {
  pub fn new(total: u64) -> Self {
    Self { total, started: Some(Instant::now()), ..Self::default() }
  }

  pub fn with_trigger(mut self, trigger: Trigger) -> Self {
    self.trigger = Some(trigger);
    self
  }

  /// The machine's network context for this attempt: the source-order flag
  /// and, on Windows, which kind of system proxy is set (`none`, `manual`,
  /// `auto_config`).
  pub fn with_network(mut self, prefer_cn: bool, system_proxy: Option<&'static str>) -> Self {
    self.prefer_cn = Some(prefer_cn);
    self.system_proxy = system_proxy;
    self
  }

  /// Record how one source's turn at one file ended. Switching to a mirror
  /// inside the attempt adds a turn; it never starts a new attempt.
  pub fn source_attempt(&self, asset: AssetKind, source: Source, wire: WireNote, outcome: Outcome) {
    let mut attempts = self.source_attempts.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if attempts.len() < MAX_SOURCE_ATTEMPTS {
      attempts.push(SourceAttempt { asset, source, wire, outcome });
    }
  }

  pub fn source_attempts(&self) -> Vec<SourceAttempt> {
    self.source_attempts.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
  }

  /// Milliseconds since the attempt started.
  pub fn elapsed_ms(&self) -> Option<u64> {
    self.started.map(|started| started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64)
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

/// Most of a 403 body worth reading: storage error XML is a few hundred bytes.
const DENIAL_BODY_LIMIT: usize = 4096;
const DENIAL_BODY_WAIT: Duration = Duration::from_secs(5);

/// The failure for a response that is not a success. For a 403, reads at most
/// the first few KB of the body, briefly, to tell why access was refused; the
/// body itself is dropped and never logged or sent.
pub async fn rejected(mut response: reqwest::Response) -> Failure {
  let status = response.status();
  let mut failure = Failure::status(status);
  if status != reqwest::StatusCode::FORBIDDEN {
    return failure;
  }
  let mut body = Vec::new();
  let read = async {
    while body.len() < DENIAL_BODY_LIMIT {
      match response.chunk().await {
        Ok(Some(chunk)) => body.extend_from_slice(&chunk[..chunk.len().min(DENIAL_BODY_LIMIT - body.len())]),
        _ => break,
      }
    }
  };
  let _ = tokio::time::timeout(DENIAL_BODY_WAIT, read).await;
  let denied = Denied::of_body(&String::from_utf8_lossy(&body));
  failure.detail = format!("{} ({})", failure.detail, denied.label());
  failure.denied = Some(denied);
  failure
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
  let attempts = trace.source_attempts();
  if !attempts.is_empty() {
    properties.insert("source_attempts".into(), Value::Array(attempts.iter().map(SourceAttempt::to_json).collect()));
  }
  if let Some(ms) = trace.elapsed_ms() {
    properties.insert("duration_ms".into(), json!(ms));
  }
  if let Some(trigger) = trace.trigger {
    properties.insert("trigger".into(), json!(trigger.label()));
  }
  if let Some(prefer_cn) = trace.prefer_cn {
    properties.insert("prefer_cn".into(), json!(prefer_cn));
  }
  if let Some(proxy) = trace.system_proxy {
    properties.insert("system_proxy".into(), json!(proxy));
  }
  // Finished after at least one source failed: a fallback rescued it.
  properties.insert("recovered".into(), json!(result.is_ok() && trace.source_trail().is_some()));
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
  if let Some(denied) = failure.denied {
    properties.insert("denied".into(), json!(denied.label()));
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

/// `https://host/…`: enough to tell sources apart, without path or query.
fn url_host_only(url: &reqwest::Url) -> String {
  format!("{}://{}/…", url.scheme(), url.host_str().unwrap_or("?"))
}

/// reqwest's own message is often just "error sending request"; the cause
/// says what actually happened. Local message only.
fn error_with_causes(error: &reqwest::Error) -> String {
  let mut text = error.to_string();
  // reqwest names the full URL, which for a CDN redirect carries a signed
  // query. Keep the host only, even in the local log.
  if let Some(url) = error.url() {
    text = text.replace(url.as_str(), &url_host_only(url));
  }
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
  fn responders_are_classified_against_their_source() {
    let classify = |configured: &str, answered: &str| Endpoint::classify(configured, &reqwest::Url::parse(answered).unwrap());
    let hf = "https://huggingface.co/org/repo/resolve/abc/model.gguf";
    assert_eq!(classify(hf, hf), Endpoint::Origin);
    assert_eq!(classify(hf, "https://us.aws.cdn.hf.co/x?X-Amz-Signature=s"), Endpoint::Cdn);
    assert_eq!(classify(hf, "https://cas-bridge.xethub.hf.co/x"), Endpoint::Cdn);
    assert_eq!(classify(hf, "https://cdn-lfs-us-1.hf.co/x"), Endpoint::Cdn);
    assert_eq!(classify(hf, "https://proxy.example.com/x"), Endpoint::Other);
    let ms = "https://modelscope.cn/models/org/repo/resolve/abc/model.gguf";
    assert_eq!(classify(ms, ms), Endpoint::Origin);
    assert_eq!(classify(ms, "https://www.modelscope.cn/x"), Endpoint::Origin);
    assert_eq!(classify(ms, "https://cdn-lfs-cn-1.modelscope.cn/x"), Endpoint::Cdn);
    assert_eq!(classify(ms, "https://bucket.oss-cn-hangzhou.aliyuncs.com/x"), Endpoint::Cdn);
    assert_eq!(classify(ms, "https://us.aws.cdn.hf.co/x"), Endpoint::Other, "another source's CDN is not this one's");
    let gh = "https://github.com/org/repo/releases/download/v1/a.zip";
    assert_eq!(classify(gh, "https://release-assets.githubusercontent.com/x"), Endpoint::Cdn);
    assert_eq!(classify("https://typealoud.app/download/a.zip", "https://typealoud.app/download/a.zip"), Endpoint::Origin);
    assert_eq!(classify("http://127.0.0.1:9/a", "http://127.0.0.1:10/b"), Endpoint::Origin);
    assert_eq!(classify("http://127.0.0.1:9/a", "http://localhost:10/b"), Endpoint::Other);
  }

  #[test]
  fn a_retry_is_only_claimed_when_an_earlier_attempt_is_known() {
    assert_eq!(user_trigger("trigger-test-a", false), Trigger::Unknown, "could be a first try or a retry after a run that left nothing");
    assert_eq!(user_trigger("trigger-test-a", false), Trigger::UserRetry, "the same model again in this run");
    assert_eq!(user_trigger("trigger-test-b", true), Trigger::UserRetry, "an earlier attempt left files");
    let trace = DownloadTrace::new(10).with_trigger(Trigger::UserRetry);
    let properties = event_properties(&Ok(()), &trace);
    assert_eq!(properties["trigger"], "user_retry");
    let automatic = DownloadTrace::new(10).with_trigger(Trigger::Automatic);
    assert_eq!(event_properties(&Ok(()), &automatic)["trigger"], "automatic");
    assert!(properties["duration_ms"].is_u64());
    assert!(!properties.contains_key("source_attempts"), "no source was tried");
  }

  #[test]
  fn the_source_summary_is_capped() {
    let trace = DownloadTrace::new(10);
    for _ in 0..40 {
      trace.source_attempt(AssetKind::Model, Source::HuggingFace, WireNote::default(), Outcome::Ok);
    }
    assert_eq!(trace.source_attempts().len(), MAX_SOURCE_ATTEMPTS);
  }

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
    assert_eq!(Source::of("https://models.typealoud.app/runtime/x"), Source::CloudflareR2);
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
    let trace = DownloadTrace::new(100).with_trigger(Trigger::Unknown);
    trace.source_failed(&first);
    trace.source_attempt(AssetKind::AudioProjector, Source::HuggingFace, WireNote::default(), Outcome::failed(&first));
    trace.source_failed(&second);
    let wire = WireNote { endpoint: Some(Endpoint::Cdn), range: true, resumed: true };
    trace.source_attempt(AssetKind::AudioProjector, Source::ModelScope, wire, Outcome::failed(&second));
    trace.progress(30);
    trace.switched_source();
    let properties = event_properties(&Err(error), &trace);
    let allowed = [
      "result", "mirror_switched", "resumed", "progress_bucket", "asset_kind", "stage",
      "error_kind", "http_status", "os_error_code", "source", "source_trail", "source_attempts",
      "duration_ms", "trigger", "prefer_cn", "system_proxy", "recovered", "denied",
    ];
    let allowed_in_attempt = ["asset_kind", "source", "endpoint", "range", "resumed", "outcome", "denied"];
    for (key, value) in &properties {
      assert!(allowed.contains(&key.as_str()), "unexpected key {key}");
      let text = value.to_string();
      assert!(!text.contains('/') && !text.contains('\\') && !text.contains("Alice"), "{key}={text}");
    }
    for attempt in properties["source_attempts"].as_array().unwrap() {
      for key in attempt.as_object().unwrap().keys() {
        assert!(allowed_in_attempt.contains(&key.as_str()), "unexpected attempt key {key}");
      }
    }
    assert_eq!(
      properties["source_attempts"],
      json!([
        { "asset_kind": "audio_projector", "source": "huggingface", "endpoint": "unknown", "range": false, "resumed": false, "outcome": "http_403" },
        { "asset_kind": "audio_projector", "source": "modelscope", "endpoint": "cdn", "range": true, "resumed": true, "outcome": format!("disk_full_{disk_full}") },
      ])
    );
    assert_eq!(properties["trigger"], "unknown");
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
  fn a_403_reason_comes_only_from_known_storage_codes() {
    let expired = "<Error><Code>AccessDenied</Code><Message>Request has expired</Message></Error>";
    assert_eq!(Denied::of_body(expired), Denied::SignatureExpired, "S3 and OSS report expiry as AccessDenied");
    assert_eq!(Denied::of_body("<Code>SignatureDoesNotMatch</Code>"), Denied::SignatureMismatch);
    assert_eq!(Denied::of_body("<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>"), Denied::AccessDenied);
    assert_eq!(Denied::of_body(""), Denied::Unknown);
    assert_eq!(Denied::of_body("<html>Forbidden by your company's proxy</html>"), Denied::Unknown);
    assert_eq!(Denied::of_body("access denied"), Denied::Unknown, "plain prose is not a storage code");
  }

  #[test]
  fn network_context_is_sent_as_flags_only() {
    let trace = DownloadTrace::new(10).with_network(true, Some("auto_config"));
    let properties = event_properties(&Ok(()), &trace);
    assert_eq!(properties["prefer_cn"], true);
    assert_eq!(properties["system_proxy"], "auto_config");
    assert_eq!(properties["recovered"], false, "no source failed, so nothing was rescued");
    let failed = Failure::status(reqwest::StatusCode::FORBIDDEN).source(Source::ModelScope);
    trace.source_failed(&failed);
    assert_eq!(event_properties(&Ok(()), &trace)["recovered"], true);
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

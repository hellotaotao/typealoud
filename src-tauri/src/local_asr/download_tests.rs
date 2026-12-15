//! Download failures driven against local HTTP servers: each failure must come
//! back classified where it happened, a fallback success must stay a success,
//! and cancelling must not look like an error.
use super::*;
use crate::download_diag::{event_properties, DownloadError, DownloadTrace, ErrorKind, Stage};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone)]
enum Reply {
  Status(u16),
  /// Serves the body, honouring `Range: bytes=N-` with 206.
  Body(Arc<Vec<u8>>),
  /// Announces the full length, sends only this many bytes, then closes.
  Truncated(Arc<Vec<u8>>, usize),
  /// Reads the request and never answers.
  Silent,
  /// Answers a TLS ClientHello with plain text.
  NotTls,
  /// 302 to this URL.
  Redirect(String),
  /// Serves the whole body with 200 even when a Range was asked for.
  IgnoreRange(Arc<Vec<u8>>),
  /// 403 with this storage error body.
  Forbidden(&'static str),
  /// Serves the body only when the request carries the expected User-Agent.
  CheckUserAgent(Option<&'static str>, Arc<Vec<u8>>),
  /// The first `n` requests (counted across connections) get the inner reply,
  /// later ones get the body.
  Flaky(Arc<AtomicUsize>, usize, Box<Reply>, Arc<Vec<u8>>),
}

fn flaky(n: usize, fail: Reply, body: &Arc<Vec<u8>>) -> Reply {
  Reply::Flaky(Arc::new(AtomicUsize::new(0)), n, Box::new(fail), body.clone())
}

fn serve(reply: Reply) -> String {
  let port = serve_port(reply.clone());
  let scheme = if matches!(reply, Reply::NotTls) { "https" } else { "http" };
  format!("{scheme}://127.0.0.1:{port}/asset.gguf")
}

/// The `Range` header of every request a server saw (`None` when absent).
type Seen = Arc<std::sync::Mutex<Vec<Option<String>>>>;

fn serve_port(reply: Reply) -> u16 {
  serve_port_seen(reply, Seen::default())
}

fn serve_port_seen(reply: Reply, seen: Seen) -> u16 {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let port = listener.local_addr().unwrap().port();
  std::thread::spawn(move || {
    for stream in listener.incoming() {
      let Ok(stream) = stream else { break };
      let reply = reply.clone();
      let seen = seen.clone();
      std::thread::spawn(move || answer(stream, reply, seen));
    }
  });
  port
}

fn read_head(stream: &mut TcpStream) -> String {
  let mut head = Vec::new();
  let mut byte = [0u8; 1];
  while !head.ends_with(b"\r\n\r\n") {
    match stream.read(&mut byte) {
      Ok(1) => head.push(byte[0]),
      _ => break,
    }
  }
  String::from_utf8_lossy(&head).into_owned()
}

fn answer(mut stream: TcpStream, reply: Reply, seen: Seen) {
  let reply = match reply {
    Reply::Flaky(count, n, fail, body) => {
      if count.fetch_add(1, Ordering::SeqCst) < n { *fail } else { Reply::Body(body) }
    }
    reply => reply,
  };
  if matches!(reply, Reply::NotTls) {
    let mut hello = [0u8; 512];
    let _ = stream.read(&mut hello);
    let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\nnot tls");
    return;
  }
  let head = read_head(&mut stream).to_ascii_lowercase();
  let reply = match reply {
    Reply::CheckUserAgent(expected, body) => {
      let actual = head.lines().find_map(|line| line.strip_prefix("user-agent:").map(str::trim));
      if actual == expected.map(str::to_ascii_lowercase).as_deref() {
        Reply::Body(body)
      } else {
        Reply::Forbidden("denied by UA ACL = blacklist")
      }
    }
    reply => reply,
  };
  let range = head
    .lines()
    .find_map(|line| line.strip_prefix("range: bytes=").map(|rest| rest.trim().trim_end_matches('-').to_owned()))
    .and_then(|start| start.parse::<usize>().ok());
  seen.lock().unwrap().push(range.map(|start| format!("bytes={start}-")));
  match reply {
    Reply::Status(code) => {
      let _ = write!(stream, "HTTP/1.1 {code} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    Reply::Body(bytes) => {
      let start = range.unwrap_or(0).min(bytes.len());
      let status = if start > 0 { "206 Partial Content" } else { "200 OK" };
      let body = &bytes[start..];
      let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
      let _ = stream.write_all(body);
    }
    Reply::Truncated(bytes, sent) => {
      let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
      let _ = stream.write_all(&bytes[..sent]);
      let _ = stream.flush();
    }
    Reply::Silent => std::thread::sleep(Duration::from_secs(5)),
    Reply::NotTls | Reply::Flaky(..) | Reply::CheckUserAgent(..) => unreachable!(),
    Reply::Redirect(location) => {
      let _ = write!(stream, "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    Reply::Forbidden(body) => {
      let _ = write!(stream, "HTTP/1.1 403 Forbidden\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    }
    Reply::IgnoreRange(bytes) => {
      let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
      let _ = stream.write_all(&bytes);
    }
  }
}

fn payload() -> Arc<Vec<u8>> {
  Arc::new((0..64 * 1024u32).map(|i| (i % 251) as u8).collect())
}

fn asset_for(urls: Vec<String>, body: &[u8]) -> Asset {
  let urls: Vec<&'static str> = urls.into_iter().map(|url| &*Box::leak(url.into_boxed_str())).collect();
  Asset {
    rel_path: "models/download-test.gguf",
    urls: Box::leak(urls.into_boxed_slice()),
    bundled: None,
    size: body.len() as u64,
    sha256: Box::leak(format!("{:x}", sha2::Sha256::digest(body)).into_boxed_str()),
  }
}

// Built like the app's own clients, so certificates go through the system.
fn client() -> reqwest::Client {
  crate::http::client_builder().no_proxy().build().unwrap()
}

async fn fetch(
  dir: &Path,
  asset: &Asset,
  client: &reqwest::Client,
  cancel: &CancellationToken,
) -> (Result<(), DownloadError>, DownloadTrace) {
  let trace = DownloadTrace::new(asset.size);
  let result = download_asset(&|_| {}, client, dir, asset, AssetKind::Model, cancel, 0, &trace).await;
  (result, trace)
}

fn failure(result: &Result<(), DownloadError>) -> &crate::download_diag::Failure {
  result.as_ref().unwrap_err().failure().expect("a failure, not a cancel")
}

#[tokio::test]
async fn qwen_model_user_agent_survives_modelscope_cdn_redirect() {
  let expected = concat!("TypeAloud/", env!("CARGO_PKG_VERSION"));
  for (kind, agent) in [
    (AssetKind::Model, Some(expected)),
    (AssetKind::AudioProjector, Some(expected)),
    (AssetKind::Runtime, None),
  ] {
    let temp = tempfile::tempdir().unwrap();
    let body = payload();
    let cdn = serve_port(Reply::CheckUserAgent(agent, body.clone()));
    let redirect = serve_port(Reply::Redirect(format!("http://cdn-lfs-cn-1.modelscope.cn:{cdn}/asset.gguf")));
    let asset = asset_for(vec![format!("http://modelscope.cn:{redirect}/asset.gguf")], &body);
    let client = client_resolving(&["modelscope.cn", "cdn-lfs-cn-1.modelscope.cn"]);
    let trace = DownloadTrace::new(asset.size);
    let result = download_asset(&|_| {}, &client, temp.path(), &asset, kind, &CancellationToken::new(), 0, &trace).await;
    assert!(result.is_ok(), "{kind:?}: {result:?}");
    assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
  }
}

#[tokio::test]
#[ignore = "downloads both pinned Qwen 0.6B files from ModelScope (about 1 GB)"]
async fn real_modelscope_qwen_files_verify() {
  let temp = tempfile::tempdir().unwrap();
  let client = crate::http::client_builder().connect_timeout(Duration::from_secs(15)).build().unwrap();
  for (asset, kind) in MODEL_ASSETS.iter().zip([AssetKind::Model, AssetKind::AudioProjector]) {
    let url = asset.urls.iter().find(|url| Source::of(url) == Source::ModelScope).unwrap();
    let sources = [(url.to_string(), Source::ModelScope)];
    let trace = DownloadTrace::new(asset.size);
    download_asset_from_sources(
      &|_| {}, &client, temp.path(), asset, kind, &CancellationToken::new(), 0, &trace, &sources,
    ).await.unwrap();
    assert_eq!(fs::metadata(temp.path().join(asset.rel_path)).unwrap().len(), asset.size);
    eprintln!("ModelScope: {} ({} bytes), pinned SHA-256 verified", asset.rel_path, asset.size);
  }
}

#[tokio::test]
async fn http_errors_on_every_source_keep_the_first_one_in_front() {
  let temp = tempfile::tempdir().unwrap();
  let asset = asset_for(vec![serve(Reply::Status(403)), serve(Reply::Status(500))], &payload());
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind, failure.http_status), (Stage::Request, ErrorKind::HttpStatus, Some(403)));
  assert_eq!(failure.asset, Some(AssetKind::Model));
  assert_eq!(trace.source_trail().as_deref(), Some("other:http_403,other:http_500"));
  let message = result.as_ref().unwrap_err().to_string();
  assert!(message.contains("403") && message.contains("500"), "{message}");
  let properties = event_properties(&result, &trace);
  assert_eq!(properties["result"], "error");
  assert_eq!(properties["http_status"], 403);
  assert_eq!(properties["mirror_switched"], true);
}

#[tokio::test]
async fn a_fallback_that_succeeds_is_reported_as_ok() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Status(503)), serve(Reply::Body(body.clone()))], &body);
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  result.as_ref().unwrap();
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
  let properties = event_properties(&result, &trace);
  assert_eq!(properties["result"], "ok");
  assert_eq!(properties["mirror_switched"], true);
  assert_eq!(properties["source_trail"], "other:http_503", "why the first source was skipped");
  assert!(!properties.contains_key("error_kind"));
}

#[tokio::test]
async fn a_transfer_cut_short_resumes_on_the_next_source() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Truncated(body.clone(), 20_000)), serve(Reply::Body(body.clone()))], &body);
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  result.as_ref().unwrap();
  assert!(trace.was_resumed(), "the second source continued the .part with a Range request");
  assert!(trace.mirror_switched());
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
}

#[tokio::test]
async fn a_transfer_cut_short_everywhere_is_a_body_error_at_transfer() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Truncated(body.clone(), 20_000))], &body);
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind), (Stage::Transfer, ErrorKind::Body));
  assert_eq!(event_properties(&result, &trace)["progress_bucket"], "25-50", "the .part kept 20 of 64 KB");
}

#[tokio::test]
async fn a_checksum_failure_is_a_verify_error() {
  let temp = tempfile::tempdir().unwrap();
  let good = payload();
  let mut bad = (*good).clone();
  bad[100] ^= 0xff;
  let bad = Arc::new(bad);
  let asset = asset_for(vec![serve(Reply::Body(bad.clone())), serve(Reply::Body(bad))], &good);
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind), (Stage::Verify, ErrorKind::HashMismatch));
  assert_eq!(trace.source_trail().as_deref(), Some("other:hash_mismatch,other:hash_mismatch"));
  assert!(!asset.part_path(temp.path()).exists());
}

#[tokio::test]
async fn a_server_that_never_answers_is_a_timeout() {
  let temp = tempfile::tempdir().unwrap();
  let asset = asset_for(vec![serve(Reply::Silent)], &payload());
  let client = crate::http::client_builder().no_proxy().timeout(Duration::from_millis(300)).build().unwrap();
  let (result, _) = fetch(temp.path(), &asset, &client, &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind), (Stage::Request, ErrorKind::Timeout));
}

#[tokio::test]
async fn a_refused_connection_carries_the_os_error_code() {
  let temp = tempfile::tempdir().unwrap();
  let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
  let asset = asset_for(vec![format!("http://{closed}/asset.gguf")], &payload());
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind), (Stage::Request, ErrorKind::Connect));
  let code = failure.os_error.expect("ECONNREFUSED / WSAECONNREFUSED reaches the report");
  assert_eq!(trace.source_trail(), Some(format!("other:connect_{code}")), "the trail keeps the code too");
}

#[tokio::test]
async fn a_failed_tls_handshake_is_classified_as_tls() {
  let temp = tempfile::tempdir().unwrap();
  let asset = asset_for(vec![serve(Reply::NotTls)], &payload());
  let (result, _) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind), (Stage::Request, ErrorKind::Tls), "{}", failure.detail);
}

/// An HTTPS server whose self-signed certificate no root store trusts: what a
/// download meets behind an HTTPS-inspecting proxy whose root the system does
/// not have.
fn serve_untrusted_tls() -> String {
  let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
  let cert = certified.cert.der().clone();
  let key = rustls::pki_types::PrivateKeyDer::Pkcs8(certified.key_pair.serialize_der().into());
  let provider = Arc::new(rustls::crypto::ring::default_provider());
  let config = Arc::new(
    rustls::ServerConfig::builder_with_provider(provider)
      .with_safe_default_protocol_versions()
      .unwrap()
      .with_no_client_auth()
      .with_single_cert(vec![cert], key)
      .unwrap(),
  );
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let addr = listener.local_addr().unwrap();
  std::thread::spawn(move || {
    for stream in listener.incoming() {
      let Ok(mut stream) = stream else { break };
      let config = config.clone();
      std::thread::spawn(move || {
        let mut connection = rustls::ServerConnection::new(config).unwrap();
        while connection.is_handshaking() {
          if connection.complete_io(&mut stream).is_err() { break }
        }
      });
    }
  });
  format!("https://{addr}/asset.gguf")
}

#[tokio::test]
async fn an_untrusted_certificate_is_a_certificate_error() {
  let temp = tempfile::tempdir().unwrap();
  let asset = asset_for(vec![serve_untrusted_tls()], &payload());
  let (result, _) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!(
    (failure.stage, failure.kind),
    (Stage::Request, ErrorKind::TlsCertificate),
    "{}",
    failure.detail
  );
}

#[tokio::test]
async fn cancelling_is_not_an_error() {
  let temp = tempfile::tempdir().unwrap();
  let asset = asset_for(vec![serve(Reply::Silent), serve(Reply::Status(500))], &payload());
  let cancel = CancellationToken::new();
  let cancel_soon = cancel.clone();
  tokio::spawn(async move {
    tokio::time::sleep(Duration::from_millis(200)).await;
    cancel_soon.cancel();
  });
  let (result, trace) = fetch(temp.path(), &asset, &client(), &cancel).await;
  assert!(matches!(result, Err(DownloadError::Cancelled)));
  assert_eq!(result.as_ref().unwrap_err().to_string(), "DOWNLOAD_CANCELLED");
  let properties = event_properties(&result, &trace);
  assert_eq!(properties["result"], "cancelled");
  assert!(!properties.contains_key("error_kind"));
}

#[cfg(unix)]
#[tokio::test]
async fn an_unwritable_folder_is_a_write_error_not_a_network_one() {
  use std::os::unix::fs::PermissionsExt;
  let temp = tempfile::tempdir().unwrap();
  let models = temp.path().join("models");
  fs::create_dir(&models).unwrap();
  fs::set_permissions(&models, fs::Permissions::from_mode(0o555)).unwrap();
  if fs::write(models.join("probe"), b"x").is_ok() {
    return; // running as root: permissions are not enforced
  }
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Body(body.clone()))], &body);
  let (result, _) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  fs::set_permissions(&models, fs::Permissions::from_mode(0o755)).unwrap();
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind), (Stage::Write, ErrorKind::AccessDenied));
  assert_eq!(failure.os_error, Some(13));
}

#[tokio::test]
async fn a_failed_rename_is_a_finalize_error_after_a_good_download() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Status(502)), serve(Reply::Body(body.clone()))], &body);
  // A non-empty directory where the file must go cannot be replaced.
  let blocker = temp.path().join(asset.rel_path);
  fs::create_dir_all(blocker.join("inside")).unwrap();
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!(failure.stage, Stage::Finalize);
  assert!(failure.os_error.is_some());
  assert_eq!(trace.source_trail().as_deref(), Some("other:http_502"), "the earlier source failure is kept");
  assert_eq!(event_properties(&result, &trace)["progress_bucket"], "100");
}

/// A `.part` another process holds without delete sharing (antivirus scanning
/// it, an indexer) cannot be renamed: Windows answers ERROR_SHARING_VIOLATION
/// even after rename_replacing's retries. Runs on the Windows CI leg.
#[cfg(windows)]
#[tokio::test]
async fn a_held_part_file_is_reported_as_locked() {
  use std::os::windows::fs::OpenOptionsExt;
  const FILE_SHARE_READ: u32 = 0x1;
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec!["http://127.0.0.1:9/unused".into()], &body);
  let part = asset.part_path(temp.path());
  fs::create_dir_all(part.parent().unwrap()).unwrap();
  fs::write(&part, &*body).unwrap();
  let _held = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&part).unwrap();
  let (result, _) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind, failure.os_error), (Stage::Finalize, ErrorKind::FileLocked, Some(32)));
  assert_eq!(failure.source, Some(crate::download_diag::Source::Cache), "no request was made");
}

#[tokio::test]
async fn a_corrupt_complete_part_is_retried_from_the_first_source() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  // The second source would fail: success proves the first one was retried.
  let asset = asset_for(vec![serve(Reply::Body(body.clone())), serve(Reply::Status(500))], &body);
  let part = asset.part_path(temp.path());
  fs::create_dir_all(part.parent().unwrap()).unwrap();
  fs::write(&part, vec![0u8; body.len()]).unwrap();
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  result.as_ref().unwrap();
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
  let properties = event_properties(&result, &trace);
  assert_eq!(properties["source_trail"], "cache:hash_mismatch");
  assert_eq!(properties["mirror_switched"], false, "only one source was ever asked");
}

#[tokio::test]
async fn an_earlier_files_source_failure_survives_a_later_failure() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let first = asset_for(vec![serve(Reply::Status(403)), serve(Reply::Body(body.clone()))], &body);
  let mut second = asset_for(vec![serve(Reply::Status(404))], &body);
  second.rel_path = "models/download-test-2.gguf";
  let trace = DownloadTrace::new(body.len() as u64 * 2);
  let cancel = CancellationToken::new();
  let client = client();
  download_asset(&|_| {}, &client, temp.path(), &first, AssetKind::Model, &cancel, 0, &trace).await.unwrap();
  let result = download_asset(&|_| {}, &client, temp.path(), &second, AssetKind::AudioProjector, &cancel, body.len() as u64, &trace).await;
  let properties = event_properties(&result, &trace);
  assert_eq!(properties["asset_kind"], "audio_projector");
  assert_eq!(properties["http_status"], 404);
  assert_eq!(properties["source_trail"], "other:http_403,other:http_404");
}

#[tokio::test]
async fn waiting_for_headers_gives_way_to_cancel_and_to_the_stall_timeout() {
  let client = client();
  let url = serve(Reply::Silent);
  let cancel = CancellationToken::new();
  let cancel_soon = cancel.clone();
  tokio::spawn(async move {
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel_soon.cancel();
  });
  let sent = crate::download_diag::send(client.get(&url), &cancel, Duration::from_secs(30)).await;
  assert!(matches!(sent, Err(DownloadError::Cancelled)));

  let sent = crate::download_diag::send(client.get(&url), &CancellationToken::new(), Duration::from_millis(200)).await;
  let Err(DownloadError::Failed(failure)) = sent else { panic!("expected a timeout") };
  assert_eq!((failure.stage, failure.kind), (Stage::Request, ErrorKind::Timeout));
}

/// A damaged complete `.part` that can be read but not deleted must end the
/// attempt instead of being checked again and again.
#[cfg(unix)]
#[tokio::test]
async fn an_undeletable_damaged_cache_ends_the_attempt() {
  use std::os::unix::fs::PermissionsExt;
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Body(body.clone()))], &body);
  let part = asset.part_path(temp.path());
  let folder = part.parent().unwrap().to_owned();
  fs::create_dir_all(&folder).unwrap();
  fs::write(&part, vec![0u8; body.len()]).unwrap();
  fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
  if fs::write(folder.join("probe"), b"x").is_ok() {
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    return; // running as root: permissions are not enforced
  }
  let (client, cancel) = (client(), CancellationToken::new());
  let attempt = fetch(temp.path(), &asset, &client, &cancel);
  let (result, trace) = tokio::time::timeout(Duration::from_secs(10), attempt).await.expect("the attempt ends");
  fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind, failure.os_error), (Stage::Verify, ErrorKind::AccessDenied, Some(13)));
  assert_eq!(failure.source, Some(crate::download_diag::Source::Cache));
  assert_eq!(trace.source_trail().as_deref(), Some("cache:hash_mismatch"));
}

/// The same on Windows, with the damaged `.part` held open by another program
/// that allows reading but not deleting. Runs on the Windows CI leg.
#[cfg(windows)]
#[tokio::test]
async fn a_held_damaged_cache_ends_the_attempt() {
  use std::os::windows::fs::OpenOptionsExt;
  const FILE_SHARE_READ: u32 = 0x1;
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Body(body.clone()))], &body);
  let part = asset.part_path(temp.path());
  fs::create_dir_all(part.parent().unwrap()).unwrap();
  fs::write(&part, vec![0u8; body.len()]).unwrap();
  let _held = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&part).unwrap();
  let (client, cancel) = (client(), CancellationToken::new());
  let attempt = fetch(temp.path(), &asset, &client, &cancel);
  let (result, _) = tokio::time::timeout(Duration::from_secs(10), attempt).await.expect("the attempt ends");
  let failure = failure(&result);
  assert_eq!((failure.stage, failure.kind, failure.os_error), (Stage::Verify, ErrorKind::FileLocked, Some(32)));
  assert_eq!(failure.source, Some(crate::download_diag::Source::Cache));
}

// --- Per-source summary: which sources were tried, who answered, and which one finished ---

/// The app's client, with the real download hosts pointed at local servers so
/// redirects and origin/CDN classification run on real host names.
fn client_resolving(hosts: &[&str]) -> reqwest::Client {
  let local: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
  hosts
    .iter()
    .fold(crate::http::client_builder().no_proxy(), |builder, host| builder.resolve(host, local))
    .build()
    .unwrap()
}

fn seed_part(dir: &Path, asset: &Asset, bytes: &[u8]) {
  let part = asset.part_path(dir);
  fs::create_dir_all(part.parent().unwrap()).unwrap();
  fs::write(part, bytes).unwrap();
}

/// Runs the attempt's one terminal event through the usage queue, as
/// `download_local_model` does, and returns what would be sent.
fn queued(dir: &Path, result: &Result<(), DownloadError>, trace: &DownloadTrace) -> Vec<serde_json::Value> {
  crate::usage::queue_download_for_test(&dir.join("usage-test.json"), true, "qwen3-asr-0.6b-q8_0", result, trace)
}

#[tokio::test]
async fn a_cdn_403_then_a_resumed_fallback_is_one_event_naming_both_sources() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let half = body.len() / 2;
  let cdn = serve_port(Reply::Status(403));
  let modelscope = serve_port(Reply::Redirect(format!("http://cdn-lfs-cn-1.modelscope.cn:{cdn}/asset.gguf?Signature=secret")));
  let hf_seen = Seen::default();
  let hf = serve_port_seen(Reply::Body(body.clone()), hf_seen.clone());
  let asset = asset_for(
    vec![format!("http://modelscope.cn:{modelscope}/asset.gguf"), format!("http://huggingface.co:{hf}/asset.gguf")],
    &body,
  );
  // An earlier attempt left half the file.
  seed_part(temp.path(), &asset, &body[..half]);
  let client = client_resolving(&["modelscope.cn", "cdn-lfs-cn-1.modelscope.cn", "huggingface.co"]);
  let (result, trace) = fetch(temp.path(), &asset, &client, &CancellationToken::new()).await;
  result.as_ref().unwrap();
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
  assert_eq!(*hf_seen.lock().unwrap(), vec![Some(format!("bytes={half}-"))]);

  let events = queued(temp.path(), &result, &trace);
  assert_eq!(events.len(), 1, "one terminal event per attempt: {events:?}");
  let properties = &events[0]["properties"];
  assert_eq!(events[0]["event"], "model_download");
  assert_eq!(properties["result"], "ok");
  assert_eq!(properties["source_trail"], "modelscope:http_403");
  assert_eq!(properties["mirror_switched"], true);
  assert_eq!(properties["resumed"], true);
  assert!(properties["duration_ms"].is_u64());
  assert_eq!(
    properties["source_attempts"],
    serde_json::json!([
      { "asset_kind": "model", "source": "modelscope", "endpoint": "cdn", "range": true, "resumed": false, "outcome": "http_403", "denied": "unknown" },
      { "asset_kind": "model", "source": "huggingface", "endpoint": "origin", "range": true, "resumed": true, "outcome": "ok" },
    ])
  );
  let text = serde_json::to_string(&events).unwrap();
  for secret in ["127.0.0.1", "modelscope.cn", "huggingface.co", "Signature", "secret", "asset.gguf", "download-test"] {
    assert!(!text.contains(secret), "{secret} must not be sent: {text}");
  }
  assert!(!text.contains(&*temp.path().to_string_lossy()), "no local path: {text}");
}

#[tokio::test]
async fn a_range_answered_with_200_restarts_and_says_it_did_not_resume() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let hf = serve_port(Reply::IgnoreRange(body.clone()));
  let asset = asset_for(vec![format!("http://huggingface.co:{hf}/asset.gguf")], &body);
  seed_part(temp.path(), &asset, &body[..1000]);
  let (result, trace) = fetch(temp.path(), &asset, &client_resolving(&["huggingface.co"]), &CancellationToken::new()).await;
  result.as_ref().unwrap();
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body, "the 200 body replaced the old part");
  let events = queued(temp.path(), &result, &trace);
  assert_eq!(events.len(), 1);
  let properties = &events[0]["properties"];
  assert_eq!(properties["resumed"], false);
  assert_eq!(
    properties["source_attempts"],
    serde_json::json!([
      { "asset_kind": "model", "source": "huggingface", "endpoint": "origin", "range": true, "resumed": false, "outcome": "ok" },
    ])
  );
}

#[tokio::test]
async fn a_cancel_while_waiting_records_the_source_as_cancelled_with_no_responder() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Silent)], &body);
  let cancel = CancellationToken::new();
  let canceller = cancel.clone();
  tokio::spawn(async move {
    tokio::time::sleep(Duration::from_millis(300)).await;
    canceller.cancel();
  });
  let (result, trace) = fetch(temp.path(), &asset, &client(), &cancel).await;
  assert!(matches!(result, Err(DownloadError::Cancelled)));
  let events = queued(temp.path(), &result, &trace);
  assert_eq!(events.len(), 1);
  let properties = &events[0]["properties"];
  assert_eq!(properties["result"], "cancelled");
  assert_eq!(
    properties["source_attempts"],
    serde_json::json!([
      { "asset_kind": "model", "source": "other", "endpoint": "unknown", "range": false, "resumed": false, "outcome": "cancelled" },
    ])
  );
}

#[tokio::test]
async fn no_response_at_all_leaves_the_responder_unknown() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
  let asset = asset_for(vec![format!("http://huggingface.co:{closed}/asset.gguf")], &body);
  let (result, trace) = fetch(temp.path(), &asset, &client_resolving(&["huggingface.co"]), &CancellationToken::new()).await;
  let failure = failure(&result);
  assert_eq!(failure.kind, ErrorKind::Connect);
  let events = queued(temp.path(), &result, &trace);
  assert_eq!(events.len(), 1);
  let attempts = &events[0]["properties"]["source_attempts"];
  assert_eq!(attempts.as_array().unwrap().len(), 1);
  assert_eq!(attempts[0]["source"], "huggingface");
  assert_eq!(attempts[0]["endpoint"], "unknown");
  assert_eq!(attempts[0]["outcome"], failure.outcome_label());
  assert!(attempts[0]["outcome"].as_str().unwrap().starts_with("connect"));
}

#[tokio::test]
async fn a_finished_part_on_disk_is_reported_as_the_cache_not_a_source() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec!["https://unused.invalid/asset.gguf".into()], &body);
  seed_part(temp.path(), &asset, &body);
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  result.as_ref().unwrap();
  let events = queued(temp.path(), &result, &trace);
  assert_eq!(
    events[0]["properties"]["source_attempts"],
    serde_json::json!([{ "asset_kind": "model", "source": "cache", "outcome": "ok" }])
  );
  assert_eq!(events[0]["properties"]["mirror_switched"], false);
}

#[tokio::test]
async fn nothing_is_queued_with_statistics_off() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(Reply::Body(body.clone()))], &body);
  let (result, trace) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  result.as_ref().unwrap();
  let path = temp.path().join("usage-off.json");
  let events = crate::usage::queue_download_for_test(&path, false, "qwen3-asr-0.6b-q8_0", &result, &trace);
  assert!(events.is_empty());
  assert!(!path.exists());
}

const EXPIRED: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>AccessDenied</Code><Message>Request has expired</Message><Expires>2026-12-12T04:31:00Z</Expires></Error>";

#[tokio::test]
async fn modelscope_403_and_huggingface_refused_are_rescued_by_the_typealoud_mirror() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let modelscope = serve_port(Reply::Forbidden(EXPIRED));
  let refused = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
  let mirror = serve_port(Reply::Body(body.clone()));
  // Exercise telemetry on the direct Vercel fallback independently of the R2 test.
  let asset = asset_for(
    vec![
      format!("http://modelscope.cn:{modelscope}/asset.gguf"),
      format!("http://huggingface.co:{refused}/asset.gguf"),
      format!("http://typealoud.app:{mirror}/download/models/asset.gguf"),
    ],
    &body,
  );
  let client = client_resolving(&["modelscope.cn", "huggingface.co", "typealoud.app"]);
  let trace = DownloadTrace::new(asset.size).with_network(true, Some("none"));
  let result = download_asset(&|_| {}, &client, temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace).await;
  result.as_ref().unwrap();
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);

  let events = queued(temp.path(), &result, &trace);
  let properties = &events[0]["properties"];
  assert_eq!(properties["result"], "ok");
  assert_eq!(properties["recovered"], true);
  assert_eq!(properties["prefer_cn"], true);
  assert_eq!(properties["system_proxy"], "none");
  let attempts = properties["source_attempts"].as_array().unwrap();
  let sources: Vec<_> = attempts.iter().map(|attempt| attempt["source"].as_str().unwrap()).collect();
  assert_eq!(sources, ["modelscope", "huggingface", "typealoud"]);
  assert_eq!(attempts[0]["outcome"], "http_403");
  assert_eq!(attempts[0]["denied"], "signature_expired");
  assert!(attempts[1]["outcome"].as_str().unwrap().starts_with("connect"), "{}", attempts[1]);
  assert!(attempts[1].get("denied").is_none());
  assert_eq!(attempts[2]["outcome"], "ok");
  let text = serde_json::to_string(&events).unwrap();
  for secret in ["Request has expired", "Expires", "127.0.0.1", "typealoud.app", "asset.gguf"] {
    assert!(!text.contains(secret), "{secret} must not be sent: {text}");
  }
}

#[tokio::test]
async fn r2_resumes_the_partial_or_falls_through_to_vercel() {
  for r2_succeeds in [true, false] {
    let temp = tempfile::tempdir().unwrap();
    let body = payload();
    let asset = asset_for(vec![], &body);
    let r2_requests = Seen::default();
    let vercel_requests = Seen::default();
    let r2_reply = if r2_succeeds { Reply::Body(body.clone()) } else { Reply::Status(503) };
    let r2 = serve_port_seen(r2_reply, r2_requests.clone());
    let vercel = serve_port_seen(Reply::Body(body.clone()), vercel_requests.clone());
    let hubs = serve_port(Reply::Status(403));
    let sources: Vec<_> = ordered_download_sources(MODEL_ASSETS[0].urls, false).into_iter()
      .map(|(_, source)| {
        let port = match source {
          Source::CloudflareR2 => r2,
          Source::TypeAloud => vercel,
          _ => hubs,
        };
        (format!("http://127.0.0.1:{port}/asset.gguf"), source)
      }).collect();
    let partial_len = 256;
    fs::create_dir(temp.path().join("models")).unwrap();
    fs::write(asset.part_path(temp.path()), &body[..partial_len]).unwrap();
    let trace = DownloadTrace::new(asset.size);
    let result = download_asset_from_sources(
      &|_| {}, &client(), temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace, &sources,
    ).await;
    result.as_ref().unwrap();
    assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
    let requested_range = [Some("bytes=256-".to_owned())];
    assert_eq!(r2_requests.lock().unwrap().as_slice(), requested_range);
    assert_eq!(vercel_requests.lock().unwrap().as_slice(), if r2_succeeds { &[][..] } else { &requested_range[..] });

    let events = queued(temp.path(), &result, &trace);
    let attempts = events[0]["properties"]["source_attempts"].as_array().unwrap();
    let tried: Vec<_> = attempts.iter().map(|attempt| attempt["source"].as_str().unwrap()).collect();
    let expected = if r2_succeeds {
      &["huggingface", "modelscope", "cloudflare_r2"][..]
    } else {
      &["huggingface", "modelscope", "cloudflare_r2", "typealoud"][..]
    };
    assert_eq!(tried, expected);
    assert_eq!(attempts[2]["outcome"], if r2_succeeds { "ok" } else { "http_503" });
    assert_eq!(attempts.last().unwrap()["resumed"], true);
    assert!(!serde_json::to_string(&events).unwrap().contains("127.0.0.1"));
  }
}

#[tokio::test]
async fn when_every_source_fails_the_error_names_each_and_nothing_recovered() {
  let temp = tempfile::tempdir().unwrap();
  let refused = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
  let asset = asset_for(
    vec![
      serve(Reply::Forbidden("<Error><Code>SignatureDoesNotMatch</Code></Error>")),
      format!("http://127.0.0.1:{refused}/asset.gguf"),
      serve(Reply::Status(404)),
    ],
    &payload(),
  );
  let trace = DownloadTrace::new(asset.size).with_network(false, None);
  let result = download_asset(&|_| {}, &client(), temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace).await;
  let failure = failure(&result);
  assert_eq!(failure.http_status, Some(403), "the first source's reason leads");
  assert_eq!(failure.denied.map(|denied| denied.label()), Some("signature_mismatch"));
  let message = result.as_ref().unwrap_err().to_string();
  assert!(message.contains("signature_mismatch") && message.contains("404"), "{message}");
  let properties = event_properties(&result, &trace);
  assert_eq!(properties["result"], "error");
  assert_eq!(properties["recovered"], false);
  assert_eq!(properties["prefer_cn"], false);
  assert_eq!(properties["denied"], "signature_mismatch");
  assert!(!properties.contains_key("system_proxy"), "recorded on Windows only");
  assert_eq!(properties["source_attempts"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn a_logged_network_error_keeps_the_host_but_not_the_signed_link() {
  let temp = tempfile::tempdir().unwrap();
  let refused = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
  let asset = asset_for(vec![format!("http://127.0.0.1:{refused}/asset.gguf?X-Amz-Signature=secret")], &payload());
  let (result, _) = fetch(temp.path(), &asset, &client(), &CancellationToken::new()).await;
  let message = result.as_ref().unwrap_err().to_string();
  assert!(message.contains("127.0.0.1"), "{message}");
  assert!(!message.contains("secret") && !message.contains("asset.gguf"), "{message}");
}

fn mirror_tries(properties: &serde_json::Map<String, serde_json::Value>) -> usize {
  properties["source_attempts"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|attempt| attempt["source"] == "typealoud")
    .count()
}

fn mirror_asset(mirror_reply: Reply, body: &Arc<Vec<u8>>) -> (Asset, reqwest::Client) {
  let refused = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
  let mirror = serve_port(mirror_reply);
  let asset = asset_for(
    vec![
      format!("http://huggingface.co:{refused}/asset.gguf"),
      format!("http://typealoud.app:{mirror}/download/models/asset.gguf"),
    ],
    body,
  );
  (asset, client_resolving(&["huggingface.co", "typealoud.app"]))
}

#[tokio::test]
async fn the_mirror_gets_two_more_tries_after_a_server_error() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let (asset, client) = mirror_asset(flaky(2, Reply::Status(503), &body), &body);
  let trace = DownloadTrace::new(asset.size);
  let result = download_asset(&|_| {}, &client, temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace).await;
  result.as_ref().unwrap();
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
  let properties = event_properties(&result, &trace);
  assert_eq!(properties["result"], "ok");
  assert_eq!(mirror_tries(&properties), 3, "{properties:?}");
}

#[tokio::test]
async fn a_mirror_retry_resumes_what_the_broken_try_left() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let seen = Seen::default();
  let refused = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
  let mirror = serve_port_seen(flaky(1, Reply::Truncated(body.clone(), 20_000), &body), seen.clone());
  let asset = asset_for(
    vec![
      format!("http://huggingface.co:{refused}/asset.gguf"),
      format!("http://typealoud.app:{mirror}/download/models/asset.gguf"),
    ],
    &body,
  );
  let client = client_resolving(&["huggingface.co", "typealoud.app"]);
  let trace = DownloadTrace::new(asset.size);
  let result = download_asset(&|_| {}, &client, temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace).await;
  result.as_ref().unwrap();
  assert_eq!(fs::read(temp.path().join(asset.rel_path)).unwrap(), *body);
  assert_eq!(seen.lock().unwrap().last().cloned().flatten().as_deref(), Some("bytes=20000-"));
}

#[tokio::test]
async fn the_mirror_stops_after_three_tries() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let (asset, client) = mirror_asset(flaky(usize::MAX, Reply::Status(503), &body), &body);
  let trace = DownloadTrace::new(asset.size);
  let result = download_asset(&|_| {}, &client, temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace).await;
  assert!(result.is_err());
  let properties = event_properties(&result, &trace);
  assert_eq!(mirror_tries(&properties), 3, "{properties:?}");
  assert_eq!(properties["source_attempts"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn a_missing_file_on_the_mirror_is_not_retried() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let (asset, client) = mirror_asset(Reply::Status(404), &body);
  let trace = DownloadTrace::new(asset.size);
  let result = download_asset(&|_| {}, &client, temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace).await;
  assert!(result.is_err());
  assert_eq!(mirror_tries(&event_properties(&result, &trace)), 1);
}

#[tokio::test]
async fn other_sources_stay_single_try() {
  let temp = tempfile::tempdir().unwrap();
  let body = payload();
  let asset = asset_for(vec![serve(flaky(1, Reply::Status(503), &body))], &body);
  let trace = DownloadTrace::new(asset.size);
  let result = download_asset(&|_| {}, &client(), temp.path(), &asset, AssetKind::Model, &CancellationToken::new(), 0, &trace).await;
  assert!(result.is_err(), "a single 503 from a source that is not the mirror ends the download");
  assert_eq!(event_properties(&result, &trace)["source_attempts"].as_array().unwrap().len(), 1);
}

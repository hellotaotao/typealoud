//! Download failures driven against local HTTP servers: each failure must come
//! back classified where it happened, a fallback success must stay a success,
//! and cancelling must not look like an error.
use super::*;
use crate::download_diag::{event_properties, DownloadError, DownloadTrace, ErrorKind, Stage};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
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
}

fn serve(reply: Reply) -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let addr = listener.local_addr().unwrap();
  let scheme = if matches!(reply, Reply::NotTls) { "https" } else { "http" };
  std::thread::spawn(move || {
    for stream in listener.incoming() {
      let Ok(stream) = stream else { break };
      let reply = reply.clone();
      std::thread::spawn(move || answer(stream, reply));
    }
  });
  format!("{scheme}://{addr}/asset.gguf")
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

fn answer(mut stream: TcpStream, reply: Reply) {
  if matches!(reply, Reply::NotTls) {
    let mut hello = [0u8; 512];
    let _ = stream.read(&mut hello);
    let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\nnot tls");
    return;
  }
  let head = read_head(&mut stream).to_ascii_lowercase();
  let range = head
    .lines()
    .find_map(|line| line.strip_prefix("range: bytes=").map(|rest| rest.trim().trim_end_matches('-').to_owned()))
    .and_then(|start| start.parse::<usize>().ok());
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
    Reply::NotTls => unreachable!(),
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

#![allow(
  clippy::unwrap_used,
  clippy::expect_used,
  clippy::panic,
  clippy::float_cmp,
  clippy::needless_collect,
  clippy::unnecessary_debug_formatting,
  clippy::match_same_arms,
  clippy::option_if_let_else,
  clippy::suspicious_else_formatting,
  clippy::manual_let_else,
  clippy::match_wild_err_arm,
  clippy::match_like_matches_macro,
  clippy::too_many_lines
)]
#![forbid(unsafe_code)]

//! §20A boundary: the public `extract_fields_server` entrypoint must surface an
//! oversized provider response as typed `ClarityError::AiResponseTooLarge`,
//! commit the request and the failed terminal to the audit log, and not retry
//! (a response-shape failure cannot be fixed by resending the same prompt).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use clarity_web::domain::ClarityError;
use clarity_web::server::{extract_fields_server, AiCallEmitContext};
use clarity_web::storage::FjallEventStore;

/// Mirrors `providers::opencode::AI_MAX_RESPONSE_BYTES` (private to the crate).
const RESPONSE_LIMIT_BYTES: usize = 1_048_576;
const SESSION_ID: &str = "probe-session";

#[tokio::test]
async fn oversized_provider_response_reaches_public_entrypoint_unretried() {
  let config_dir = tempfile::tempdir().expect("config dir");
  let fjall_dir = tempfile::tempdir().expect("fjall dir");

  let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
    .await
    .expect("bind");
  let addr = listener.local_addr().expect("addr");

  let message_requests = Arc::new(AtomicUsize::new(0));
  let peer_count = Arc::clone(&message_requests);
  let peer = tokio::spawn(async move {
    loop {
      let Ok((socket, _)) = listener.accept().await else {
        break;
      };
      let (reader, mut writer) = socket.into_split();
      let mut reader = tokio::io::BufReader::new(reader);
      loop {
        let mut request_line = String::new();
        if tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut request_line)
          .await
          .unwrap_or(0)
          == 0
        {
          break;
        }
        let path = request_line
          .split_whitespace()
          .nth(1)
          .unwrap_or_default()
          .to_string();
        let mut content_length = 0usize;
        loop {
          let mut header = String::new();
          if tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut header)
            .await
            .unwrap_or(0)
            == 0
          {
            break;
          }
          let trimmed = header.trim();
          if trimmed.is_empty() {
            break;
          }
          if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
              content_length = value.trim().parse().unwrap_or(0);
            }
          }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
          tokio::io::AsyncReadExt::read_exact(&mut reader, &mut body)
            .await
            .expect("body");
        }

        let (status_line, response_body): (&str, Vec<u8>) = if path == "/session" {
          ("200 OK", br#"{"id":"probe-session"}"#.to_vec())
        } else {
          peer_count.fetch_add(1, Ordering::SeqCst);
          // Exactly RESPONSE_LIMIT_BYTES + 1 so the size gate trips before parse.
          let prefix = br#"{"data":""#;
          let suffix = br#""}"#;
          let fill = RESPONSE_LIMIT_BYTES + 1 - prefix.len() - suffix.len();
          let mut payload = Vec::with_capacity(RESPONSE_LIMIT_BYTES + 1);
          payload.extend_from_slice(prefix);
          payload.resize(payload.len() + fill, b'x');
          payload.extend_from_slice(suffix);
          debug_assert_eq!(payload.len(), RESPONSE_LIMIT_BYTES + 1);
          ("200 OK", payload)
        };

        let head = format!(
          "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
          response_body.len()
        );
        tokio::io::AsyncWriteExt::write_all(&mut writer, head.as_bytes())
          .await
          .expect("head");
        tokio::io::AsyncWriteExt::write_all(&mut writer, &response_body)
          .await
          .expect("body");
        tokio::io::AsyncWriteExt::flush(&mut writer)
          .await
          .expect("flush");
      }
    }
  });

  std::env::set_var("XDG_CONFIG_HOME", config_dir.path());
  std::env::set_var("CLARITY_FJALL_ROOT", fjall_dir.path());
  std::fs::create_dir_all(config_dir.path().join("clarity")).expect("config subdir");
  std::fs::write(
    config_dir.path().join("clarity").join("ai.toml"),
    format!(
      "[provider]\nprovider = \"opencode\"\nendpoint = \"http://{addr}\"\nsession_id = \"{SESSION_ID}\"\n"
    ),
  )
  .expect("write ai.toml");

  let store = Arc::new(FjallEventStore::open(fjall_dir.path()).expect("store opens"));
  let emit = AiCallEmitContext::new(Arc::clone(&store), SESSION_ID);

  let error = extract_fields_server(
    "a prompt that forces an oversized reply".to_string(),
    Some(SESSION_ID.to_string()),
    &emit,
  )
  .await
  .expect_err("oversized response must fail");

  let clarity = error
    .chain()
    .find_map(|e| e.downcast_ref::<ClarityError>())
    .expect("typed ClarityError in chain");
  match clarity {
    ClarityError::AiResponseTooLarge {
      bytes,
      max_bytes,
      effect_id,
    } => {
      assert_eq!(
        *bytes,
        u64::try_from(RESPONSE_LIMIT_BYTES + 1).expect("fits")
      );
      assert_eq!(
        *max_bytes,
        u64::try_from(RESPONSE_LIMIT_BYTES).expect("fits")
      );
      assert!(!effect_id.is_empty());
    }
    other => panic!("expected AiResponseTooLarge, got {other:?}"),
  }

  // A response-shape failure is non-retryable: exactly one message request.
  assert_eq!(
    message_requests.load(Ordering::SeqCst),
    1,
    "no retry on size failure"
  );

  // Audit trail: the request was committed before dispatch and the failed
  // terminal carries the response_too_large category, linked to that request.
  let events = store.load_events(SESSION_ID).expect("load events");
  let requested: Vec<_> = events
    .iter()
    .filter(|e| e.event_type == "AiCallRequested")
    .collect();
  let failed: Vec<_> = events
    .iter()
    .filter(|e| e.event_type == "AiCallFailed")
    .collect();
  assert_eq!(requested.len(), 1, "one request committed");
  assert_eq!(failed.len(), 1, "one terminal committed");
  assert_eq!(requested[0].payload["attempt_no"], 1);
  assert_eq!(failed[0].payload["failure_category"], "response_too_large");
  assert_eq!(
    failed[0].payload["request_event_id"], requested[0].event_id,
    "terminal links to the request that ran"
  );
  assert!(
    requested[0].seq < failed[0].seq,
    "request committed before its terminal"
  );

  peer.abort();
}

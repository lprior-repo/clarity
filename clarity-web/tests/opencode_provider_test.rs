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
  clippy::match_like_matches_macro
)]
#![forbid(unsafe_code)]

//! Integration tests for `OpenCode` provider

use std::time::Duration;

use clarity_web::providers::{
  AiProvider, ExtractedFields, ExtractionContext, ExtractionError, ExtractionProvider,
  OpenCodeProvider,
};
use tokio::{
  io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
  net::TcpListener,
};

const LIMIT: usize = 1_048_576;
const SESSION: &str = r#"{"id":"local"}"#;
const MESSAGE: &str = r#"{"type":"text","text":"{\"fields\":[],\"confidence\":0.91}"}"#;

#[derive(Clone, Copy)]
enum Framing {
  ContentLength,
  Chunked,
}

async fn serve_reply(
  listener: &TcpListener,
  request: &str,
  status: &str,
  body: &str,
  framing: Framing,
) -> anyhow::Result<()> {
  let (socket, _) = listener.accept().await?;
  let mut reader = BufReader::new(socket);
  let mut line = String::new();
  reader.read_line(&mut line).await?;
  assert_eq!(line.trim_end(), format!("{request} HTTP/1.1"));
  let mut length = 0;
  loop {
    line.clear();
    anyhow::ensure!(
      reader.read_line(&mut line).await? > 0,
      "incomplete HTTP headers"
    );
    if line == "\r\n" {
      break;
    }
    if let Some((name, value)) = line.split_once(':') {
      if name.eq_ignore_ascii_case("content-length") {
        length = value.trim().parse()?;
      }
    }
  }
  let received = tokio::io::copy(&mut (&mut reader).take(length), &mut tokio::io::sink()).await?;
  anyhow::ensure!(received == length, "incomplete provider request");
  let mut socket = reader.into_inner();
  let written = async {
    let headers =
      format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\n");
    match framing {
      Framing::ContentLength => {
        let headers = format!("{headers}Content-Length: {}\r\n\r\n", body.len());
        socket.write_all(headers.as_bytes()).await?;
        socket.write_all(body.as_bytes()).await
      }
      Framing::Chunked => {
        let headers = format!("{headers}Transfer-Encoding: chunked\r\n\r\n");
        socket.write_all(headers.as_bytes()).await?;
        for chunk in body.as_bytes().chunks(16 * 1024) {
          socket
            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .await?;
          socket.write_all(chunk).await?;
          socket.write_all(b"\r\n").await?;
        }
        socket.write_all(b"0\r\n\r\n").await
      }
    }
  }
  .await;
  match written {
    Err(error)
      if matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
      ) =>
    {
      Ok(())
    }
    result => Ok(result?),
  }
}

async fn extract_with_replies(
  session: &str,
  message: Option<(&str, &str, Framing)>,
) -> anyhow::Result<Result<ExtractedFields, ExtractionError>> {
  let listener = TcpListener::bind("127.0.0.1:0").await?;
  let provider = OpenCodeProvider::new(
    format!("http://{}", listener.local_addr()?),
    "fixture".into(),
  )?;
  let context = ExtractionContext::default();
  let peer = async move {
    serve_reply(
      &listener,
      "POST /session",
      "200 OK",
      session,
      Framing::ContentLength,
    )
    .await?;
    if let Some((status, body, framing)) = message {
      serve_reply(
        &listener,
        "POST /session/local/message",
        status,
        body,
        framing,
      )
      .await?;
    }
    Ok::<_, anyhow::Error>(())
  };
  let (extraction, served) = tokio::time::timeout(Duration::from_secs(5), async {
    tokio::join!(provider.extract_fields("test input", &context), peer)
  })
  .await?;
  served?;
  Ok(extraction)
}

#[tokio::test]
async fn message_limit_is_inclusive_with_or_without_content_length() -> anyhow::Result<()> {
  let mut accepted = MESSAGE.as_bytes().to_vec();
  accepted.resize(LIMIT, b' ');
  let accepted = String::from_utf8(accepted)?;
  let rejected = format!("{accepted} ");
  for framing in [Framing::ContentLength, Framing::Chunked] {
    let output = extract_with_replies(SESSION, Some(("200 OK", &accepted, framing))).await??;
    assert_eq!(output.confidence, 0.91);

    let result = extract_with_replies(SESSION, Some(("200 OK", &rejected, framing))).await?;
    assert!(
      matches!(
        result,
        Err(ExtractionError::ResponseTooLarge {
          bytes: 1_048_577,
          max_bytes: 1_048_576,
        })
      ),
      "{result:?}"
    );
  }
  Ok(())
}

#[tokio::test]
async fn session_reply_is_subject_to_the_same_size_limit() -> anyhow::Result<()> {
  let mut padded = SESSION.as_bytes().to_vec();
  padded.resize(LIMIT + 1, b' ');
  let body = String::from_utf8(padded)?;
  let result = extract_with_replies(&body, None).await?;
  assert!(
    matches!(
      result,
      Err(ExtractionError::ResponseTooLarge {
        bytes: 1_048_577,
        max_bytes: 1_048_576,
      })
    ),
    "{result:?}"
  );
  Ok(())
}

#[tokio::test]
async fn oversized_error_diagnostic_preserves_http_error_classification() -> anyhow::Result<()> {
  for body in ["Invalid credentials".to_string(), "a".repeat(LIMIT + 1)] {
    let result =
      extract_with_replies(SESSION, Some(("401 Unauthorized", &body, Framing::Chunked))).await?;
    let Err(ExtractionError::AuthenticationError(message)) = result else {
      anyhow::bail!("expected an authentication error, got {result:?}");
    };
    if body.len() > LIMIT {
      assert_eq!(message, "Response too large: 1048577 bytes > max 1048576");
    } else {
      assert_eq!(message, body);
    }
  }
  Ok(())
}

#[tokio::test]
async fn health_status_reports_a_bounded_failure_detail() -> anyhow::Result<()> {
  let listener = TcpListener::bind("127.0.0.1:0").await?;
  let provider = OpenCodeProvider::new(
    format!("http://{}", listener.local_addr()?),
    "fixture".into(),
  )?;
  let body = "a".repeat(LIMIT + 1);
  let peer = async move {
    serve_reply(
      &listener,
      "GET /health",
      "503 Service Unavailable",
      &body,
      Framing::ContentLength,
    )
    .await?;
    serve_reply(
      &listener,
      "GET /global/health",
      "404 Not Found",
      "not found",
      Framing::ContentLength,
    )
    .await
  };
  let (status, served) = tokio::time::timeout(Duration::from_secs(5), async {
    tokio::join!(provider.status(), peer)
  })
  .await?;
  served?;
  let status = status?;
  assert!(!status.healthy);
  assert_eq!(
    status.detail.as_deref(),
    Some("API request failed: Response too large: 1048577 bytes > max 1048576")
  );
  Ok(())
}

fn create_provider() -> OpenCodeProvider {
  OpenCodeProvider::new(
    "https://api.opencode.ai/v1".to_string(),
    "test-session".to_string(),
  )
  .expect("provider should be created")
}

#[test]
fn test_opencode_provider_creation() {
  let provider = OpenCodeProvider::new(
    "https://api.opencode.ai/v1".to_string(),
    "test-session-123".to_string(),
  )
  .expect("provider should be created");

  assert_eq!(provider.session_id(), "test-session-123");
  assert_eq!(provider.provider_name(), "opencode");
}

#[test]
fn test_opencode_empty_text_validation() {
  let provider = create_provider();

  let rt = tokio::runtime::Runtime::new().expect("runtime should be created");

  // Test empty text input - should fail without making network call
  let context = ExtractionContext {
    document_type: None,
    locale: None,
    schema: None,
    extra: serde_json::json!({}),
  };

  let result = rt.block_on(provider.extract_fields("", &context));

  assert!(matches!(
    result,
    Err(ExtractionError::InvalidInput(msg)) if msg == "Input text cannot be empty"
  ));
}

#[test]
fn test_opencode_empty_schema_validation() {
  let provider = create_provider();
  let rt = tokio::runtime::Runtime::new().expect("runtime should be created");

  let context = ExtractionContext {
    document_type: None,
    locale: None,
    schema: None,
    extra: serde_json::json!({}),
  };

  let result = rt.block_on(provider.extract_fields_with_schema("some text", &[], &context));

  assert!(matches!(
    result,
    Err(ExtractionError::InvalidInput(msg)) if msg == "Schema cannot be empty"
  ));
}

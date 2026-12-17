use std::{
  io::{self, BufRead},
  string::FromUtf8Error,
};
use tokio_util::sync::CancellationToken;

pub const MAX_ANSWER_BYTES: usize = 64 * 1024;
const MAX_FRAME_BYTES: usize = MAX_ANSWER_BYTES + 2;

#[derive(Debug, thiserror::Error)]
pub enum InputError {
  #[error("stdin closed before the next complete answer; no partial answer was recorded")]
  Closed,
  #[error("Answer exceeds {MAX_ANSWER_BYTES} UTF-8 bytes")]
  TooLarge,
  #[error("Answer is not valid UTF-8: {0}")]
  Encoding(#[from] FromUtf8Error),
  #[error("Could not read stdin: {0}")]
  Read(#[from] io::Error),
  #[error("Enter one line without control characters")]
  ControlCharacter,
}

impl InputError {
  #[must_use]
  pub const fn code(&self) -> &'static str {
    match self {
      Self::Closed => "StdinClosed",
      Self::TooLarge => "InputTooLarge",
      Self::Encoding(_) => "InputEncodingInvalid",
      Self::Read(_) => "InputReadFailed",
      Self::ControlCharacter => "InvalidAnswer",
    }
  }

  #[must_use]
  pub const fn exit_code(&self) -> u8 {
    if matches!(self, Self::Closed) {
      3
    } else {
      2
    }
  }
}

pub async fn read_stdin_line(interrupt: &CancellationToken) -> Result<Option<String>, InputError> {
  tokio::select! {
    biased;
    () = interrupt.cancelled() => Ok(None),
    result = stdin_line() => result.map(Some),
  }
}

async fn stdin_line() -> Result<String, InputError> {
  let (send, receive) = tokio::sync::oneshot::channel();
  std::thread::Builder::new()
    .name("clarity-stdin".into())
    .spawn(move || {
      drop(send.send(read_answer_line(io::stdin().lock())));
    })?;
  receive.await.map_err(io::Error::other)?
}

pub fn read_answer_line(source: impl BufRead) -> Result<String, InputError> {
  let mut bytes = Vec::new();
  source
    .take(MAX_FRAME_BYTES as u64)
    .read_until(b'\n', &mut bytes)?;
  let Some(line) = bytes.strip_suffix(b"\n") else {
    let pending = bytes.strip_suffix(b"\r").unwrap_or(&bytes);
    return Err(if pending.len() > MAX_ANSWER_BYTES {
      InputError::TooLarge
    } else {
      InputError::Closed
    });
  };
  let len = line.strip_suffix(b"\r").unwrap_or(line).len();
  bytes.truncate(len);
  if bytes.len() > MAX_ANSWER_BYTES {
    return Err(InputError::TooLarge);
  }
  let text = String::from_utf8(bytes)?;
  if text.chars().any(char::is_control) {
    return Err(InputError::ControlCharacter);
  }
  Ok(text)
}

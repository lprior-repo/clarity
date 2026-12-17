use super::Failure;
use clarity_web::input::read_stdin_line;
use rustix::process::{kill_process_group, Pid, Signal};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
  env, io,
  path::PathBuf,
  process::{Output, Stdio},
  time::Duration,
};
use tokio::{
  io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
  process::{Child, ChildStdin, Command},
  runtime::{Builder, Runtime},
  time::timeout,
};
use tokio_util::sync::CancellationToken;

pub struct Runner {
  path: PathBuf,
  runtime: Runtime,
  interrupt: CancellationToken,
}

impl Runner {
  pub fn new() -> Result<Self, Failure> {
    let path = match env::var_os("CLARITY_BIN") {
      Some(path) => PathBuf::from(path),
      None => env::current_exe()?.with_file_name("clarity-web"),
    };
    let runtime = Builder::new_multi_thread()
      .worker_threads(1)
      .enable_all()
      .build()?;
    let mut interrupts = runtime.block_on(async {
      tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
    })?;
    let interrupt = CancellationToken::new();
    let stopped = interrupt.clone();
    let _listener = runtime.spawn(async move {
      if interrupts.recv().await.is_some() {
        stopped.cancel();
      }
    });
    Ok(Self {
      path,
      runtime,
      interrupt,
    })
  }

  pub fn checkpoint(&self) -> Result<(), Failure> {
    if self.interrupt.is_cancelled() {
      Err(Failure::Interrupted)
    } else {
      Ok(())
    }
  }

  pub fn read_answer(&self) -> Result<String, Failure> {
    self
      .runtime
      .block_on(read_stdin_line(&self.interrupt))?
      .ok_or(Failure::Interrupted)
  }

  pub fn execute(&self, cmd: &mut Command, answer: Option<&str>) -> Result<Output, Failure> {
    cmd
      .process_group(0)
      .kill_on_drop(true)
      .stdin(if answer.is_some() {
        Stdio::piped()
      } else {
        Stdio::null()
      })
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    self.runtime.block_on(async {
      self.checkpoint()?;
      let mut child = cmd.spawn()?;
      match collect_before(&mut child, answer, Duration::from_secs(30)).await {
        Ok(output) => Ok(output),
        Err(failure) => {
          self.checkpoint()?;
          Err(failure)
        }
      }
    })
  }

  pub fn json<T: DeserializeOwned>(
    &self,
    args: &[&str],
    answer: Option<&str>,
  ) -> Result<T, Failure> {
    let output = self.execute(Command::new(&self.path).arg("--json").args(args), answer)?;
    if output.status.success() {
      if self.interrupt.is_cancelled() {
        if let Ok(committed) = serde_json::from_slice::<Value>(&output.stdout) {
          print_checkpoint(&committed);
        }
        return Err(Failure::Interrupted);
      }
      return Ok(serde_json::from_slice(&output.stdout)?);
    }
    let parsed = serde_json::from_slice::<Value>(&output.stderr).ok();
    let text = |key: &str| {
      parsed
        .as_ref()
        .and_then(|v| v.pointer(key))
        .and_then(Value::as_str)
    };
    if let Some(message) = text("/error/message") {
      eprintln!("{message}");
    } else {
      eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    let code = text("/error/error_code");
    if code == Some("Interrupted") {
      if let Some(checkpoint) = &parsed {
        print_checkpoint(checkpoint);
      }
    }
    if code == Some("CommitOutcomeUnknown") {
      if let Some(id) = text("/session_id") {
        eprintln!("Check session {id}");
      }
    }
    if matches!(code, Some("CommitOutcomeUnknown" | "CueUnavailable")) {
      if let Some(hint) = text("/error/remediation") {
        eprintln!("{hint}");
      }
    }
    self.checkpoint()?;
    if code == Some("InvalidAnswer") {
      return Err(Failure::Retry);
    }
    Err(child_failure(&output))
  }

  pub fn show(&self, args: &[&str]) -> Result<(), Failure> {
    let output = self.execute(Command::new(&self.path).args(args), None)?;
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    self.checkpoint()?;
    print!("{}", String::from_utf8_lossy(&output.stdout));
    if output.status.success() {
      Ok(())
    } else {
      Err(child_failure(&output))
    }
  }
}

async fn collect_before(
  child: &mut Child,
  answer: Option<&str>,
  deadline: Duration,
) -> Result<Output, Failure> {
  let failure = match timeout(deadline, collect_output(child, answer)).await {
    Ok(Ok(output)) => return Ok(output),
    Ok(Err(error)) => Failure::Io(error),
    Err(_) => Failure::Message("Operation timed out. Check session status before retrying."),
  };
  stop_child(child).await?;
  Err(failure)
}

async fn collect_output(child: &mut Child, answer: Option<&str>) -> io::Result<Output> {
  let ((), stdout, stderr) = tokio::try_join!(
    send_answer(child.stdin.take(), answer),
    read_output(child.stdout.take()),
    read_output(child.stderr.take()),
  )?;
  let status = child.wait().await?;
  Ok(Output {
    status,
    stdout,
    stderr,
  })
}

async fn send_answer(input: Option<ChildStdin>, answer: Option<&str>) -> io::Result<()> {
  let Some(answer) = answer else { return Ok(()) };
  let mut input = input.ok_or_else(|| io::Error::other("Missing child stdin"))?;
  let result = async {
    input.write_all(answer.as_bytes()).await?;
    input.write_all(b"\n").await
  }
  .await;
  match result {
    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
    result => result,
  }
}

async fn read_output(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
  let mut pipe = pipe.ok_or_else(|| io::Error::other("Missing child output pipe"))?;
  let mut bytes = Vec::new();
  pipe.read_to_end(&mut bytes).await?;
  Ok(bytes)
}

async fn stop_child(child: &mut Child) -> io::Result<()> {
  if let Some(group) = child
    .id()
    .and_then(|id| i32::try_from(id).ok())
    .and_then(Pid::from_raw)
  {
    match kill_process_group(group, Signal::KILL) {
      Ok(()) | Err(rustix::io::Errno::SRCH) => {}
      Err(error) => return Err(error.into()),
    }
  }
  child.wait().await?;
  Ok(())
}

fn print_checkpoint(value: &Value) {
  if let (Some(id), Some(state), Some(seq)) = (
    value["session_id"].as_str(),
    value["state"].as_str(),
    value["last_seq"].as_u64(),
  ) {
    eprintln!("Check session {id} ({state}, last_seq {seq}).");
  }
}

fn child_failure(output: &Output) -> Failure {
  let code = output
    .status
    .code()
    .and_then(|n| u8::try_from(n).ok())
    .unwrap_or(1);
  Failure::Child(code)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
  use super::*;
  use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::unix::pipe::Receiver,
  };

  #[tokio::test]
  async fn deadline_stops_the_child_and_closes_inherited_output() -> anyhow::Result<()> {
    use anyhow::Context as _;

    let mut child = Command::new("sh")
      .args(["-c", "sleep 4 & printf 'ready\\n'; wait"])
      .process_group(0)
      .kill_on_drop(true)
      .stdin(Stdio::null())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()?;
    let probe = rustix::io::dup(child.stdout.as_ref().context("child stdout")?)?;
    let mut lines = BufReader::new(Receiver::from_owned_fd(probe)?).lines();
    assert_eq!(
      timeout(Duration::from_secs(2), lines.next_line())
        .await??
        .as_deref(),
      Some("ready")
    );
    let result = collect_before(&mut child, None, Duration::from_millis(40)).await;
    assert!(matches!(result, Err(Failure::Message(message)) if message.contains("timed out")));
    assert!(child.id().is_none(), "the primary child was not reaped");
    assert_eq!(
      timeout(Duration::from_secs(1), lines.next_line()).await??,
      None
    );
    Ok(())
  }
}

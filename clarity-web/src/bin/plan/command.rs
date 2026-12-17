use super::Failure;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
  env,
  path::PathBuf,
  process::{Output, Stdio},
  time::Duration,
};
use tokio::{
  io::AsyncWriteExt,
  process::Command,
  runtime::{Builder, Runtime},
  time::timeout,
};

pub struct Runner {
  path: PathBuf,
  runtime: Runtime,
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
    // Input is synchronous. Keep an interrupt listener active while waiting for a line.
    let mut interrupts = runtime.block_on(async {
      tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
    })?;
    let _listener = runtime.spawn(async move {
      if interrupts.recv().await.is_some() {
        eprintln!("Interrupted. Check your session before retrying.");
        std::process::exit(130);
      }
    });
    Ok(Self { path, runtime })
  }

  pub fn execute(&self, cmd: &mut Command, answer: Option<&str>) -> Result<Output, Failure> {
    cmd
      .kill_on_drop(true)
      .stdin(if answer.is_some() {
        Stdio::piped()
      } else {
        Stdio::null()
      })
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    self.runtime.block_on(async {
      timeout(Duration::from_secs(30), async {
        let mut child = cmd.spawn()?;
        if let Some(text) = answer {
          let mut input = child
            .stdin
            .take()
            .ok_or(Failure::Message("Missing child stdin"))?;
          // §6A.5: clarity-web requires the answer line newline-terminated;
          // read_line trims the terminator off, so restore it here.
          input.write_all(text.as_bytes()).await?;
          input.write_all(b"\n").await?;
        }
        Ok(child.wait_with_output().await?)
      })
      .await
      .map_err(|_| Failure::Message("Operation timed out. Check session status before retrying."))?
    })
  }

  pub fn json<T: DeserializeOwned>(
    &self,
    args: &[&str],
    answer: Option<&str>,
  ) -> Result<T, Failure> {
    let output = self.execute(Command::new(&self.path).arg("--json").args(args), answer)?;
    if output.status.success() {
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
    match text("/error/error_code") {
      Some("InvalidAnswer") => return Err(Failure::Retry),
      Some("CommitOutcomeUnknown") => {
        if let Some(id) = text("/session_id") {
          eprintln!("Check session {id}");
        }
        if let Some(hint) = text("/error/remediation") {
          eprintln!("{hint}");
        }
      }
      _ => {}
    }
    Err(child_failure(&output))
  }

  pub fn show(&self, args: &[&str]) -> Result<(), Failure> {
    let output = self.execute(Command::new(&self.path).args(args), None)?;
    print!("{}", String::from_utf8_lossy(&output.stdout));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    if output.status.success() {
      Ok(())
    } else {
      Err(child_failure(&output))
    }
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

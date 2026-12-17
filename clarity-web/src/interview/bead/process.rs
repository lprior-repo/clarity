use super::{bd_unavailable, CliFailure, EMIT, RETRY_SAME_TRACKER};
use rustix::process::{kill_process_group, Pid, Signal};
use serde::Serializer;
use sha2::{Digest, Sha256};
use std::{
  io,
  process::{ExitStatus, Stdio},
};
use tokio::{
  io::AsyncReadExt,
  process::{Child, Command},
};
use tokio_util::sync::CancellationToken;

fn interrupted(id: &str) -> CliFailure {
  let mut failure = crate::interrupted_failure(EMIT, Some(id.into()));
  failure.remediation = Some(RETRY_SAME_TRACKER.into());
  failure
}

pub(super) fn checkpoint(id: &str, interrupt: &CancellationToken) -> Result<(), CliFailure> {
  if interrupt.is_cancelled() {
    return Err(interrupted(id));
  }
  Ok(())
}

fn argv<'a>(operation: &'a str, args: &'a [&'a str]) -> impl Iterator<Item = &'a str> {
  std::iter::once(operation)
    .chain(args.iter().copied())
    .chain(std::iter::once("--json"))
}

pub(super) fn args_hash(operation: &str, args: &[&str]) -> Result<String, CliFailure> {
  let mut digest = Sha256::new();
  serde_json::Serializer::new(&mut digest)
    .collect_seq(argv(operation, args))
    .map_err(|error| crate::serialization_failure(error.to_string()))?;
  Ok(format!("sha256:{:x}", digest.finalize()))
}

pub(super) async fn run(
  id: &str,
  operation: &str,
  args: &[&str],
  interrupt: &CancellationToken,
) -> Result<(ExitStatus, Vec<u8>), CliFailure> {
  checkpoint(id, interrupt)?;
  let mut child = Command::new("bd")
    .args(argv(operation, args))
    .process_group(0)
    .kill_on_drop(true)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
    .map_err(|error| bd_unavailable(id, operation, &format!("could not start: {error}")))?;
  let result = tokio::select! {
    biased;
    () = interrupt.cancelled() => Err(interrupted(id)),
    output = collect(&mut child) => output
      .map_err(|error| bd_unavailable(id, operation, &format!("could not read result: {error}"))),
  };
  match result {
    Ok(output) => Ok(output),
    Err(mut failure) => {
      if let Err(error) = stop(&mut child).await {
        failure.warnings.push(format!(
          "Could not stop the full bd {operation} process group: {error}"
        ));
      }
      Err(failure)
    }
  }
}

async fn collect(child: &mut Child) -> io::Result<(ExitStatus, Vec<u8>)> {
  let mut stdout = Vec::new();
  if let Some(pipe) = &mut child.stdout {
    pipe.read_to_end(&mut stdout).await?;
  }
  Ok((child.wait().await?, stdout))
}

async fn stop(child: &mut Child) -> io::Result<()> {
  if let Some(group) = child
    .id()
    .and_then(|id| i32::try_from(id).ok())
    .and_then(Pid::from_raw)
  {
    match kill_process_group(group, Signal::KILL) {
      Ok(()) | Err(rustix::io::Errno::SRCH) => {}
      Err(error) => {
        child.kill().await?;
        return Err(error.into());
      }
    }
  }
  child.wait().await?;
  Ok(())
}

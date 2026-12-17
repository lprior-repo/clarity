use super::{checkpoint, Error, Result};
use rustix::process::{kill_process, kill_process_group, Pid, Signal};
use std::{
  process::{ExitStatus, Stdio},
  time::Duration,
};
use tokio::{
  io::AsyncReadExt,
  process::{Child, Command},
  time::timeout,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
pub(super) enum Work {
  Replay,
  Report,
}

pub(super) async fn run(
  command: &mut Command,
  work: Work,
  interrupt: &CancellationToken,
) -> Result<(ExitStatus, Vec<u8>)> {
  checkpoint(interrupt)?;
  let (stdout, deadline) = match work {
    Work::Replay => (Stdio::null(), Duration::from_secs(45)),
    Work::Report => (Stdio::piped(), Duration::from_secs(15)),
  };
  let mut child = command
    .process_group(0)
    .kill_on_drop(true)
    .stdin(Stdio::null())
    .stdout(stdout)
    .stderr(Stdio::null())
    .spawn()?;
  finish(&mut child, work, interrupt, deadline).await
}

async fn finish(
  child: &mut Child,
  work: Work,
  interrupt: &CancellationToken,
  deadline: Duration,
) -> Result<(ExitStatus, Vec<u8>)> {
  let result = tokio::select! {
    biased;
    () = interrupt.cancelled() => Err(Error::Interrupted),
    result = timeout(deadline, collect(child)) => {
      result.map_or(Err(Error::ReviewUnavailable), std::convert::identity)
    }
  };
  match result {
    Ok(result) => Ok(result),
    Err(reason) => {
      stop(child, work).await?;
      Err(reason)
    }
  }
}

async fn collect(child: &mut Child) -> Result<(ExitStatus, Vec<u8>)> {
  // A report validation returns a JSON boolean, not the report itself.
  const MAX_RESULT: u64 = 64;
  let mut stdout = Vec::new();
  if let Some(pipe) = child.stdout.take() {
    let mut bounded = pipe.take(MAX_RESULT + 1);
    bounded.read_to_end(&mut stdout).await?;
    if bounded.limit() == 0 {
      return Err(Error::ReviewUnavailable);
    }
  }
  Ok((child.wait().await?, stdout))
}

async fn stop(child: &mut Child, work: Work) -> Result<()> {
  if let Some(pid) = child
    .id()
    .and_then(|id| i32::try_from(id).ok())
    .and_then(Pid::from_raw)
  {
    let stopped = match work {
      // The planner owns separately grouped, time-limited children. Its
      // interrupt handler drains the active operation before exiting.
      Work::Replay => kill_process(pid, Signal::INT),
      Work::Report => kill_process_group(pid, Signal::KILL),
    };
    match stopped {
      Ok(()) | Err(rustix::io::Errno::SRCH) => {}
      Err(error) => return Err(std::io::Error::from(error).into()),
    }
  }
  child.wait().await?;
  Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
  use super::*;
  use anyhow::Context as _;
  use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::unix::pipe::Receiver,
  };

  #[tokio::test]
  async fn timed_out_report_reaps_its_child_and_closes_descendant_output() -> anyhow::Result<()> {
    let mut child = Command::new("sh")
      .args(["-c", "sleep 5 & printf 'ready\\n'; wait"])
      .process_group(0)
      .kill_on_drop(true)
      .stdout(Stdio::piped())
      .spawn()?;
    let probe = rustix::io::dup(child.stdout.as_ref().context("child stdout")?)?;
    let mut lines = BufReader::new(Receiver::from_owned_fd(probe)?).lines();
    assert_eq!(
      timeout(Duration::from_secs(2), lines.next_line())
        .await??
        .as_deref(),
      Some("ready")
    );
    let result = finish(
      &mut child,
      Work::Report,
      &CancellationToken::new(),
      Duration::from_millis(40),
    )
    .await;
    assert!(matches!(result, Err(Error::ReviewUnavailable)));
    assert!(child.id().is_none(), "CUE was not reaped");
    assert_eq!(
      timeout(Duration::from_secs(1), lines.next_line()).await??,
      None
    );
    Ok(())
  }
}

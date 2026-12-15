#![cfg(unix)]
use anyhow::{Context, Result};
use std::{
  fs,
  io::Write,
  os::unix::fs::PermissionsExt,
  path::Path,
  process::{Command, Output, Stdio},
};

const PLAN: &str = env!("CARGO_BIN_EXE_clarity-plan");

fn plan(root: &Path, input: &str, cli: &str) -> Result<Output> {
  let mut child = Command::new(PLAN)
    .env_remove("CLARITY_PLAN_LAUNCHER")
    .env("CLARITY_BIN", cli)
    .env("CLARITY_FJALL_ROOT", root.join("db"))
    .arg("--output")
    .arg(root.join("someone's draft"))
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;
  child
    .stdin
    .take()
    .context("stdin")?
    .write_all(input.as_bytes())?;
  Ok(child.wait_with_output()?)
}

#[test]
fn pause_and_truncation_preserve_a_usable_destination() -> Result<()> {
  let temp = tempfile::tempdir()?;
  for (answer, expected) in [("draft\n/pause\n", 0), ("draft\n", 1)] {
    let out = plan(temp.path(), answer, env!("CARGO_BIN_EXE_clarity-web"))?;
    assert_eq!(out.status.code(), Some(expected), "{out:?}");
    let text = String::from_utf8(out.stdout)?;
    let line = text
      .lines()
      .next()
      .and_then(|s| s.strip_prefix("Resume with "))
      .context("resume")?;
    let args = shlex::split(line).context("shell quoting")?;
    let dest = temp.path().join("someone's draft");
    assert_eq!(args.first().map(String::as_str), Some(PLAN));
    assert!(args.iter().any(|s| s == "--resume"));
    assert!(args.ends_with(&["--output".into(), dest.display().to_string()]));
    assert!(!dest.exists());
  }
  Ok(())
}

#[test]
fn uncertain_commit_identifies_new_session_and_recovery() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let cli = tmp.path().join("cli");
  fs::write(
    &cli,
    r#"#!/bin/sh
echo '{"session_id":"new-revision","error":{"message":"Sync failed","error_code":"CommitOutcomeUnknown","remediation":"Inspect the session head before retrying."}}' >&2
exit 7
"#,
  )?;
  fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
  let result = plan(tmp.path(), "", cli.to_str().context("path")?)?;
  assert_eq!(result.status.code(), Some(7));
  let msg = String::from_utf8(result.stderr)?;
  assert!(
    msg.contains("new-revision") && msg.contains("Inspect the session head before retrying."),
    "{msg}"
  );
  Ok(())
}

#[test]
fn historical_assessment_scores_round_trip_byte_for_byte() -> Result<()> {
  let score = "0.9333333333333333";
  let value: serde_json::Value = serde_json::from_str(score)?;
  assert_eq!(serde_json::to_string(&value)?, score);
  Ok(())
}

#[tokio::test]
async fn interrupt_at_prompt_stops_without_publishing() -> Result<()> {
  use std::time::Duration;
  use tokio::{
    io::{AsyncBufReadExt, BufReader},
    time::timeout,
  };
  let temp = tempfile::tempdir()?;
  let output = temp.path().join("draft");
  let mut child = tokio::process::Command::new(PLAN)
    .kill_on_drop(true)
    .env("CLARITY_FJALL_ROOT", temp.path().join("db"))
    .env("CLARITY_BIN", env!("CARGO_BIN_EXE_clarity-web"))
    .arg("--output")
    .arg(&output)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()?;
  // Child::wait closes attached stdin. Keep the pipe open so EOF cannot race SIGINT.
  let input = child.stdin.take().context("stdin")?;
  let mut lines = BufReader::new(child.stdout.take().context("stdout")?).lines();
  let first = timeout(Duration::from_secs(15), lines.next_line()).await??;
  assert!(first.is_some_and(|line| line.starts_with("Resume with ")));
  let pid =
    rustix::process::Pid::from_raw(i32::try_from(child.id().context("child")?)?).context("pid")?;
  rustix::process::kill_process(pid, rustix::process::Signal::INT)?;
  let status = timeout(Duration::from_secs(5), child.wait()).await??;
  drop(input);
  assert_eq!(status.code(), Some(130));
  assert!(!output.try_exists()?);
  Ok(())
}

#[test]
fn invalid_output_parent_fails_before_opening_a_session() -> Result<()> {
  let root = tempfile::tempdir()?;
  fs::write(root.path().join("file"), "unchanged")?;
  for name in ["missing", "file"] {
    let db = root.path().join("db");
    let out = Command::new(PLAN)
      .arg("--output")
      .arg(root.path().join(name).join("draft"))
      .env("CLARITY_FJALL_ROOT", &db)
      .env("CLARITY_BIN", env!("CARGO_BIN_EXE_clarity-web"))
      .output()?;
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8(out.stderr)?.contains("parent"));
    assert!(!db.try_exists()?);
  }
  Ok(())
}

#[test]
fn missing_cue_blocks_only_saved_drafts_before_opening_a_session() -> Result<()> {
  let root = tempfile::tempdir()?;
  let db = root.path().join("db");
  let plan = || {
    let mut command = Command::new(PLAN);
    command
      .env("PATH", root.path())
      .env("CLARITY_FJALL_ROOT", &db)
      .env("CLARITY_BIN", env!("CARGO_BIN_EXE_clarity-web"));
    command
  };
  let draft = root.path().join("draft");
  for broken in [false, true] {
    if broken {
      let cue = root.path().join("cue");
      fs::write(&cue, "#!/bin/sh\nexit 1\n")?;
      fs::set_permissions(cue, fs::Permissions::from_mode(0o700))?;
    }
    let out = plan().arg("--output").arg(&draft).output()?;
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    let msg = String::from_utf8(out.stderr)?;
    assert!(msg.contains("CUE") && msg.contains("offline kit"), "{msg}");
    assert!(!db.try_exists()?);
    assert!(!draft.try_exists()?);
  }
  let out = plan().output()?;
  assert!(String::from_utf8(out.stdout)?.contains("Resume with "));
  Ok(())
}

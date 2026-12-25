#![cfg(unix)]
use anyhow::{Context, Result};
use clarity_web::storage::FjallEventStore;
use std::{
  fs,
  io::Write,
  os::unix::fs::PermissionsExt,
  path::Path,
  process::{Command, Output, Stdio},
};

const PLAN: &str = env!("CARGO_BIN_EXE_clarity-plan");

fn plan(root: &Path, input: impl AsRef<[u8]>, cli: &str) -> Result<Output> {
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
    .write_all(input.as_ref())?;
  Ok(child.wait_with_output()?)
}

#[test]
fn pause_and_truncation_preserve_a_usable_destination() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let payload = "é".repeat(32 * 1024);
  let max_crlf = format!("{payload}\r\npartial");
  let oversized = format!("draft\n{payload}x\n");
  for (input, expected, label, saved) in [
    (b"draft\n/pause\r\n".as_slice(), 0, "", "draft"),
    (b"draft\n/pause", 3, "StdinClosed", "draft"),
    (b"draft\n", 3, "StdinClosed", "draft"),
    (max_crlf.as_bytes(), 3, "StdinClosed", payload.as_str()),
    (b"draft\n\xff\n", 2, "InputEncodingInvalid", "draft"),
    (b"draft\nextra\r\r\n", 2, "InvalidAnswer", "draft"),
    (oversized.as_bytes(), 2, "InputTooLarge", "draft"),
  ] {
    let out = plan(temp.path(), input, env!("CARGO_BIN_EXE_clarity-web"))?;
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
    assert!(args.ends_with(&["--output".into(), dest.display().to_string()]));
    assert!(!dest.exists());
    let id = args
      .windows(2)
      .find_map(|pair| (pair[0] == "--resume").then_some(&pair[1]))
      .context("session id")?;
    let events = FjallEventStore::open(temp.path().join("db"))?.load_events(id)?;
    let answers: Vec<_> = events
      .iter()
      .filter(|event| event.event_type == "UserAnswerRecorded")
      .collect();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].payload["answer"], saved);
    if expected != 0 {
      let error = String::from_utf8(out.stderr)?;
      assert!(error.starts_with(label), "{error}");
      assert!(
        error.contains(&format!("{id} (Interviewing, last_seq {})", answers[0].seq)),
        "{error}"
      );
    }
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
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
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
  let mut input = child.stdin.take().context("stdin")?;
  let mut reader = BufReader::new(child.stdout.take().context("stdout")?);
  let mut prompt = Vec::new();
  timeout(
    Duration::from_secs(90),
    reader.read_until(b'>', &mut prompt),
  )
  .await??;
  let shown = String::from_utf8(prompt)?;
  let resume = shown
    .lines()
    .next()
    .and_then(|line| line.strip_prefix("Resume with "))
    .context("resume command")?;
  let args = shlex::split(resume).context("resume arguments")?;
  let id = args
    .windows(2)
    .find_map(|pair| (pair[0] == "--resume").then_some(&pair[1]))
    .context("session ID")?;
  input.write_all(b"Unfinished planner answer").await?;
  timeout(Duration::from_secs(60), async {
    while rustix::io::ioctl_fionread(&input)? != 0 {
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok::<_, rustix::io::Errno>(())
  })
  .await??;
  let pid =
    rustix::process::Pid::from_raw(i32::try_from(child.id().context("child")?)?).context("pid")?;
  rustix::process::kill_process(pid, rustix::process::Signal::INT)?;
  let status = timeout(Duration::from_secs(5), child.wait()).await??;
  drop(input);
  assert_eq!(status.code(), Some(130));
  assert!(!output.try_exists()?);
  let events = FjallEventStore::open(temp.path().join("db"))?.load_events(id)?;
  assert!(events
    .iter()
    .any(|event| event.event_type == "InterviewStarted"));
  assert!(events
    .iter()
    .all(|event| event.event_type != "UserAnswerRecorded"));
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
fn saved_plans_preflight_cue_but_interviews_can_start_without_it() -> Result<()> {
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
    assert!(
      msg.contains("Install CUE") && msg.contains("offline kit"),
      "{msg}"
    );
    assert!(!msg.contains("omit --output"), "{msg}");
    assert!(!db.try_exists()?);
    assert!(!draft.try_exists()?);
  }
  let out = plan().output()?;
  assert_eq!(out.status.code(), Some(3), "{out:?}");
  assert!(String::from_utf8(out.stdout)?.contains("Resume with "));
  Ok(())
}

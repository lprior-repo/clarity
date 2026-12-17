use super::{at, Interview, REVIEWER};
use anyhow::{Context, Result};
use rustix::{
  fs::{mkfifoat, Mode, CWD},
  process::{kill_process_group, Pid, Signal},
};
use serde_json::Value;
use std::{env, fs, io::Write, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};
use tokio::{
  io::{AsyncBufReadExt, BufReader},
  net::unix::pipe::OpenOptions,
  time::timeout,
};

const CUE_GATE: &str = r#"#!/bin/bash
set -eu
if [[ $1 == "$CLARITY_TEST_REVIEW_GATE" && ( $1 == version || ${2##*/} == reviewer-report.cue ) ]]; then
  exec 3<> "$CLARITY_TEST_RELEASE"
  printf 'ready\n' > "$CLARITY_TEST_READY"
  IFS= read -r -t 12 release <&3
  [[ $release == continue ]]
  exec 3<&-
fi
export PATH="$CLARITY_TEST_PATH"
exec cue "$@"
"#;

async fn interrupt_at(session: &Interview, gate: &str) -> Result<()> {
  let root = session.root.path();
  let hook = root.join("test cue");
  let scratch = root.join("scratch");
  fs::create_dir(&hook)?;
  fs::create_dir(&scratch)?;
  let script = hook.join("cue");
  fs::write(&script, CUE_GATE)?;
  fs::set_permissions(script, fs::Permissions::from_mode(0o700))?;
  let ready = root.join("ready");
  let release = root.join("release");
  for fifo in [&ready, &release] {
    mkfifoat(CWD, fifo, Mode::RUSR | Mode::WUSR)?;
  }
  let mut reader = BufReader::new(OpenOptions::new().read_write(true).open_receiver(&ready)?);
  let mut barrier = fs::OpenOptions::new()
    .read(true)
    .write(true)
    .open(&release)?;
  let path = env::var_os("PATH").context("PATH")?;
  let wrapped = env::join_paths(std::iter::once(hook).chain(env::split_paths(&path)))?;
  let output = root.join("reviewers");
  let mut command = session.review_command();
  if gate == "export" {
    session.write_report(&session.pass()?, at(&session.initial, "/bundle_hash")?)?;
    command.arg("--report").arg(&session.source);
  }
  let mut review = command
    .arg("--prepare")
    .arg(&output)
    .env("PATH", wrapped)
    .env("TMPDIR", &scratch)
    .env("CLARITY_TEST_PATH", path)
    .env("CLARITY_TEST_REVIEW_GATE", gate)
    .env("CLARITY_TEST_READY", &ready)
    .env("CLARITY_TEST_RELEASE", &release)
    .process_group(0)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()?;
  let mut marker = String::new();
  timeout(Duration::from_secs(10), reader.read_line(&mut marker)).await??;
  assert_eq!(marker, "ready\n");
  assert!(!output.try_exists()?);
  assert!(scratch.read_dir()?.next().is_some());
  // The source lock must not be held once detached replay or validation starts.
  let lock = fs::File::open(session.db.join("lock"))?;
  lock.try_lock()?;
  drop(lock);
  let pid = Pid::from_raw(i32::try_from(review.id().context("review pid")?)?)
    .context("review process group")?;
  kill_process_group(pid, Signal::INT)?;
  if gate == "version" {
    let early = timeout(Duration::from_millis(250), review.wait()).await;
    barrier.write_all(b"continue\n")?;
    assert!(
      early.is_err(),
      "the review abandoned its active planner: {early:?}"
    );
  }
  let stopped = timeout(Duration::from_secs(6), review.wait_with_output()).await??;
  assert_eq!(stopped.status.code(), Some(130), "{stopped:?}");
  let error: Value = serde_json::from_slice(&stopped.stdout)?;
  assert_eq!(at(&error, "/error")?, "Interrupted");
  assert_eq!(at(&error, "/release_ready")?, false);
  assert!(scratch.read_dir()?.next().is_none());
  assert!(!output.try_exists()?);
  Ok(())
}

#[tokio::test]
async fn interrupt_during_replay_drains_the_planner_before_removing_scratch() -> Result<()> {
  let session = Interview::create().await?;
  interrupt_at(&session, "version").await?;
  assert_eq!(session.review(&["--prepare"], 4).await?, session.initial);
  Ok(())
}

#[tokio::test]
async fn interrupt_during_report_validation_stops_cue_and_allows_retry() -> Result<()> {
  let session = Interview::create().await?;
  interrupt_at(&session, "export").await?;
  let completed = session.review(&["--report", "--prepare"], 4).await?;
  assert_eq!(
    at(at(&completed, REVIEWER)?, "/status")?,
    "evidence_checked"
  );
  assert!(session.root.path().join("reviewers/wardley.json").is_file());
  Ok(())
}

use super::{
  assert_create_warning, assert_created_history, assert_created_receipt, field, fill, init_tracker,
  isolated_tracker_json, isolated_tracker_process, list_tracker, Workspace, CLI,
};
use anyhow::{Context, Result};
use rustix::{
  fs::{mkfifoat, Mode, CWD},
  process::{kill_process, test_kill_process, Pid, Signal},
};
use serde_json::Value;
use std::{
  fs, io::Write, os::unix::fs::PermissionsExt, path::Path, process::Stdio, time::Duration,
};
use tokio::{
  io::{AsyncBufReadExt, BufReader},
  net::unix::pipe::OpenOptions,
  time::timeout,
};

const HOLD_BD: &str = r#"#!/bin/bash
set -eu
export PATH="${PATH#*:}"
if [[ $1 != "${CLARITY_TEST_BD_HOLD:-}" ]]; then
  exec bd "$@" --sandbox
fi
trap '' INT TERM
exec 3<> "$CLARITY_TEST_BD_RELEASE"
if [[ $CLARITY_TEST_BD_AFTER_WRITE == yes ]]; then
  bd "$@" --sandbox > "$CLARITY_TEST_BD_REPLY"
fi
printf '%s\n' "$$" > "$CLARITY_TEST_BD_READY"
IFS= read -r -t 15 release <&3
[[ $release == continue ]]
if [[ $CLARITY_TEST_BD_AFTER_WRITE == yes ]]; then
  exec cat "$CLARITY_TEST_BD_REPLY"
fi
exec bd "$@" --sandbox
"#;

#[derive(Clone, Copy)]
enum Hold {
  List,
  BeforeCreate,
  AfterCreate,
}

async fn interrupt_emission(root: &Path, emit: &[&str], hold: Hold) -> Result<Value> {
  let bin = root.join("bin");
  fs::create_dir(&bin)?;
  let shim = bin.join("bd");
  fs::write(&shim, HOLD_BD)?;
  fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
  let ready = root.join("ready");
  let release = root.join("release");
  for fifo in [&ready, &release] {
    mkfifoat(CWD, fifo, Mode::RUSR | Mode::WUSR)?;
  }
  let mut reader = BufReader::new(OpenOptions::new().read_write(true).open_receiver(&ready)?);
  let mut gate = fs::OpenOptions::new()
    .read(true)
    .write(true)
    .open(&release)?;
  let operation = if matches!(hold, Hold::List) {
    "list"
  } else {
    "create"
  };
  let after_write = if matches!(hold, Hold::AfterCreate) {
    "yes"
  } else {
    "no"
  };
  let mut cli = isolated_tracker_process(root, CLI, emit)?
    .env("CLARITY_TEST_BD_HOLD", operation)
    .env("CLARITY_TEST_BD_AFTER_WRITE", after_write)
    .env("CLARITY_TEST_BD_READY", &ready)
    .env("CLARITY_TEST_BD_RELEASE", &release)
    .env("CLARITY_TEST_BD_REPLY", root.join("reply.json"))
    .process_group(0)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;
  let mut marker = String::new();
  timeout(Duration::from_secs(15), reader.read_line(&mut marker))
    .await
    .context("Beads did not reach the interruption point")??;
  let bd_pid = Pid::from_raw(marker.trim().parse::<i32>()?).context("Beads PID")?;
  let cli_pid = Pid::from_raw(i32::try_from(cli.id().context("Clarity PID")?)?)
    .context("Clarity PID must be positive")?;
  kill_process(cli_pid, Signal::INT)?;
  let exited = if let Ok(status) = timeout(Duration::from_secs(4), cli.wait()).await {
    status?;
    true
  } else {
    gate.write_all(b"continue\n")?;
    false
  };
  let stopped = timeout(Duration::from_secs(8), cli.wait_with_output()).await??;
  assert!(exited, "Clarity waited for a blocked bd {operation} reply");
  assert_eq!(stopped.status.code(), Some(130), "{stopped:?}");
  assert_eq!(test_kill_process(bd_pid), Err(rustix::io::Errno::SRCH));
  Ok(serde_json::from_slice(&stopped.stderr)?)
}

async fn assert_interrupt_and_retry(hold: Hold) -> Result<()> {
  let temp = tempfile::tempdir()?;
  let root = temp.path();
  init_tracker(root).await?;
  let store = root.join("sessions");
  let db = Workspace(&store);
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  fill(&db, sid).await?;
  assert_eq!(
    db.ok(&["spec", "compile", sid]).await?["state"],
    "SpecComplete"
  );
  let emit = ["--json", "beads", "emit", sid, "--privacy-consent"];
  let interrupted = interrupt_emission(root, &emit, hold).await?;
  assert_eq!(interrupted["error"]["error_code"], "Interrupted");
  assert_eq!(interrupted["state"], "SpecComplete");
  assert_eq!(interrupted["session_id"], sid);
  let log = db.events(sid)?;
  assert_eq!(
    interrupted["last_seq"],
    log.last().context("saved checkpoint")?.seq
  );
  let pending = !matches!(hold, Hold::List);
  let request = log
    .iter()
    .find(|event| event.event_type == "BdCreateRequested");
  assert_eq!(request.is_some(), pending);
  assert!(!log.iter().any(|event| matches!(
    event.event_type.as_str(),
    "BdBeadCreated" | "BdBeadSkippedExisting" | "BdEmitCompleted"
  )));
  assert_create_warning(&db, sid, pending).await?;
  let before = list_tracker(root).await?;
  assert_eq!(before.len(), usize::from(matches!(hold, Hold::AfterCreate)));

  let receipt = isolated_tracker_json(root, CLI, &emit, 0).await?;
  let after = list_tracker(root).await?;
  let [issue] = after.as_slice() else {
    anyhow::bail!("expected exactly one issue after the retry");
  };
  if before.is_empty() {
    assert_created_receipt(&db, sid, issue, &receipt)?;
  } else {
    assert_eq!(after, before);
    assert_eq!(receipt["data"]["created"], 0);
    assert_eq!(receipt["data"]["skipped"], 1);
    let bd_id = field(issue, "/id")?;
    assert_eq!(receipt["data"]["skipped_mappings"][0]["bd_id"], bd_id);
    assert_created_history(
      &db,
      sid,
      bd_id,
      field(issue, "/metadata/local_bead_id")?,
      field(issue, "/metadata/content_hash")?,
    )?;
  }
  let final_log = db.events(sid)?;
  let requests: Vec<_> = final_log
    .iter()
    .filter(|event| event.event_type == "BdCreateRequested")
    .collect();
  assert_eq!(requests.len(), 1);
  if let Some(request) = request {
    assert_eq!(requests, [request]);
  }
  assert_create_warning(&db, sid, false).await?;
  Ok(())
}

#[tokio::test]
#[ignore = "requires a locally installed Beads CLI"]
async fn interrupts_beads_issue_inventory_before_create() -> Result<()> {
  assert_interrupt_and_retry(Hold::List).await
}

#[tokio::test]
#[ignore = "requires a locally installed Beads CLI"]
async fn retries_beads_issue_after_interrupt_before_write() -> Result<()> {
  assert_interrupt_and_retry(Hold::BeforeCreate).await
}

#[tokio::test]
#[ignore = "requires a locally installed Beads CLI"]
async fn reconciles_beads_issue_after_interrupt_with_committed_write() -> Result<()> {
  assert_interrupt_and_retry(Hold::AfterCreate).await
}

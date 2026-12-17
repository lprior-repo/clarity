use super::{array, field, fill, saved, Workspace, CLI, PLAN, REQUIREMENTS};
use anyhow::{Context, Result};
use rustix::{
  fs::{mkfifoat, Mode, CWD},
  process::{kill_process_group, Pid, Signal},
};
use std::{
  env, fs, io::Write, os::unix::fs::PermissionsExt, path::Path, process::Stdio, time::Duration,
};
use tokio::{
  io::{AsyncBufReadExt, BufReader},
  net::unix::pipe::OpenOptions,
  process::Command,
  time::timeout,
};

const CUE_GATE: &str = r#"#!/bin/bash
set -eu
if [[ $1 == vet && ${2##*/} == "$CLARITY_TEST_SCHEMA" && ! -e "$CLARITY_TEST_SEEN" ]]; then
  : > "$CLARITY_TEST_SEEN"
  exec 3<> "$CLARITY_TEST_RELEASE"
  printf 'ready\n' > "$CLARITY_TEST_READY"
  IFS= read -r -t 15 release <&3
  [[ $release == continue ]]
  exec 3<&-
fi
export PATH="$CLARITY_TEST_PATH"
exec cue "$@"
"#;

async fn interrupt_cue(db: &Workspace<'_>, sid: &str, output: &Path, schema: &str) -> Result<()> {
  let harness = tempfile::tempdir()?;
  let root = harness.path();
  let executable = root.join("cue");
  fs::write(&executable, CUE_GATE)?;
  fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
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
  let path = env::var_os("PATH").context("PATH")?;
  let wrapped =
    env::join_paths(std::iter::once(root.to_path_buf()).chain(env::split_paths(&path)))?;
  let mut planner = Command::new(PLAN)
    .args(["--resume", sid, "--draft-only", "--output"])
    .arg(output)
    .env("CLARITY_BIN", CLI)
    .env("CLARITY_FJALL_ROOT", db.0)
    .env("PATH", wrapped)
    .env("CLARITY_TEST_PATH", path)
    .env("CLARITY_TEST_SCHEMA", schema)
    .env("CLARITY_TEST_SEEN", root.join("seen"))
    .env("CLARITY_TEST_READY", &ready)
    .env("CLARITY_TEST_RELEASE", &release)
    .process_group(0)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()?;
  let mut marker = String::new();
  timeout(Duration::from_secs(15), reader.read_line(&mut marker))
    .await
    .with_context(|| format!("planner did not reach CUE {schema}"))??;
  assert_eq!(marker, "ready\n");
  let group = Pid::from_raw(i32::try_from(planner.id().context("planner pid")?)?)
    .context("planner process group")?;
  kill_process_group(group, Signal::INT)?;
  let early = timeout(Duration::from_millis(250), planner.wait()).await;
  gate.write_all(b"continue\n")?;
  let stopped = timeout(Duration::from_secs(8), planner.wait_with_output()).await??;
  assert!(
    early.is_err(),
    "planner exited while {schema} was blocked: {early:?}"
  );
  assert_eq!(stopped.status.code(), Some(130), "{stopped:?}");
  assert!(String::from_utf8(stopped.stderr)?.contains("Interrupted"));
  assert!(!output.try_exists()?);
  assert!(fs::read_dir(output.parent().context("draft parent")?)?
    .next()
    .is_none());
  Ok(())
}

#[tokio::test]
async fn planner_interrupt_waits_for_cue_and_leaves_a_resumable_session() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let root = temp.path();
  let db_path = root.join("db");
  let db = Workspace(&db_path);
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  fill(&db, sid).await?;
  let status = ["interview", "status", sid];
  let before = db.events(sid)?;
  let destination = root.join("output");
  fs::create_dir(&destination)?;
  let output = destination.join("private draft");

  interrupt_cue(&db, sid, &output, "schema.cue").await?;
  let committed = db.ok(&status).await?;
  assert_eq!(committed["state"], "SpecComplete");
  let journal = db.events(sid)?;
  assert!(journal.starts_with(&before));
  assert!(journal[before.len()..]
    .iter()
    .any(|event| event.event_type == "SpecCompleted"));
  interrupt_cue(&db, sid, &output, "kirk.cue").await?;
  let staged = db.events(sid)?;
  assert!(staged.starts_with(&journal));
  assert!(staged[journal.len()..].iter().all(|event| matches!(
    event.event_type.as_str(),
    "GatePassed" | "GateFailed" | "JsonlProjectionWritten"
  )));

  let args = [
    "--resume",
    sid,
    "--draft-only",
    "--output",
    output.to_str().context("draft path")?,
  ];
  db.plan(&args, "").await?;
  let spec = saved(&output, "spec.json").await?;
  let requirements: Vec<_> = array(&spec, "/requirements")?
    .iter()
    .map(|requirement| field(requirement, "/text"))
    .collect::<Result<_>>()?;
  assert_eq!(requirements, REQUIREMENTS);
  assert_eq!(spec["session_id"], sid);
  assert_eq!(db.events(sid)?, staged);
  Ok(())
}

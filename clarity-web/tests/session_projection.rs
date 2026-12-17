use anyhow::{Context, Result};
use clarity_web::storage::{EventEnvelope, FjallEventStore};
use serde_json::{json, Value};
use std::{
  fs,
  io::{PipeWriter, Write},
  os::unix::fs::{symlink, PermissionsExt},
  path::{Path, PathBuf},
  process::Stdio,
  time::Duration,
};
use tokio::{
  io::AsyncWriteExt,
  process::{Child, Command},
  time::timeout,
};

const CLI: &str = env!("CARGO_BIN_EXE_clarity-web");
const ANSWER: &str = "Ship the project planner without copying private answer text.";
const REPLACEMENT: &str = "Ship the revised planner with a separate interview history.";

struct Session {
  root: tempfile::TempDir,
  id: String,
  projection: PathBuf,
  start: Value,
}

async fn cli(root: &Path, args: &[&str], input: &str, code: i32) -> Result<Value> {
  let mut child = Command::new(CLI)
    .env("CLARITY_FJALL_ROOT", root)
    .arg("--json")
    .args(args)
    .kill_on_drop(true)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;
  child
    .stdin
    .take()
    .context("CLI stdin")?
    .write_all(input.as_bytes())
    .await?;
  cli_result(child, code).await
}

async fn cli_result(child: Child, code: i32) -> Result<Value> {
  let output = timeout(Duration::from_secs(12), child.wait_with_output()).await??;
  assert_eq!(output.status.code(), Some(code), "{output:?}");
  Ok(serde_json::from_slice(if code == 0 {
    &output.stdout
  } else {
    assert!(output.stdout.is_empty(), "{output:?}");
    &output.stderr
  })?)
}

impl Session {
  async fn start() -> Result<Self> {
    let root = tempfile::tempdir()?;
    let start = cli(
      root.path(),
      &["interview", "start", "--profile", "rust-cli"],
      "",
      0,
    )
    .await?;
    let id = start["session_id"]
      .as_str()
      .context("session id")?
      .to_owned();
    let path = start
      .pointer("/data/projection_status/path")
      .and_then(Value::as_str)
      .context("projection path")?;
    let projection = PathBuf::from(path);
    assert_eq!(projection.parent(), Some(root.path()));
    Ok(Self {
      root,
      id,
      projection,
      start,
    })
  }

  async fn interview(&self, action: &str, flags: &[&str], code: i32) -> Result<Value> {
    cli(
      self.root.path(),
      &[&["interview", action, &self.id][..], flags].concat(),
      "",
      code,
    )
    .await
  }

  async fn answer(&self, previous: &Value) -> Result<Value> {
    let seq = previous["last_seq"]
      .as_u64()
      .context("prompt sequence")?
      .to_string();
    cli(
      self.root.path(),
      &["interview", "answer", &self.id, "--expected-seq", &seq],
      &format!("{ANSWER}\n"),
      0,
    )
    .await
  }

  async fn pending_answer(&self, fragment: &str) -> Result<(Child, PipeWriter)> {
    let seq = self.start["last_seq"].as_u64().context("prompt sequence")?;
    self
      .pending_input("answer", &["--expected-seq", &seq.to_string()], fragment)
      .await
  }

  async fn pending_revision(
    &self,
    previous: &Value,
    question: &str,
    fragment: &str,
  ) -> Result<(Child, PipeWriter)> {
    let seq = previous["last_seq"].as_u64().context("source sequence")?;
    self
      .pending_input(
        "revise",
        &["--expected-seq", &seq.to_string(), "--question", question],
        fragment,
      )
      .await
  }

  async fn pending_input(
    &self,
    action: &str,
    flags: &[&str],
    fragment: &str,
  ) -> Result<(Child, PipeWriter)> {
    let (reader, mut writer) = std::io::pipe()?;
    writer.write_all(fragment.as_bytes())?;
    let probe = reader.try_clone()?;
    let child = Command::new(CLI)
      .env("CLARITY_FJALL_ROOT", self.root.path())
      .args(["--json", "interview", action, &self.id])
      .args(flags)
      .kill_on_drop(true)
      .stdin(Stdio::from(reader))
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()?;
    timeout(Duration::from_secs(5), async {
      while rustix::io::ioctl_fionread(&probe)? != 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
      }
      Ok::<_, rustix::io::Errno>(())
    })
    .await
    .context("CLI did not read the partial line")??;
    Ok((child, writer))
  }

  async fn sessions(&self) -> Result<Value> {
    cli(self.root.path(), &["sessions", "list"], "", 0).await
  }

  fn log(&self) -> Result<Vec<EventEnvelope>> {
    Ok(FjallEventStore::open(self.root.path())?.load_events(&self.id)?)
  }
}

async fn finish_pending_input((child, mut input): (Child, PipeWriter), code: i32) -> Result<Value> {
  input.write_all(b"\n")?;
  drop(input);
  cli_result(child, code).await
}

#[tokio::test]
async fn durable_projection_is_metadata_only_and_bound_to_source() -> Result<()> {
  let s = Session::start().await?;
  assert_eq!(s.start["data"]["projection_status"]["status"], "written");
  let answer = s.answer(&s.start).await?;
  let status = s.interview("status", &[], 0).await?;
  let report = &status["data"]["projection_status"];
  assert_eq!(report["status"], "written");
  assert_eq!(report["last_seq"], answer["last_seq"]);
  let log = s.log()?;
  let (receipt, prefix) = log.split_last().context("projection receipt")?;
  let source = prefix.last().context("source event")?;
  assert_eq!(source.event_type, "UserAnswerRecorded");
  assert_eq!(source.payload["answer"], ANSWER);
  assert_eq!(receipt.event_type, "JsonlProjectionWritten");
  assert_eq!(receipt.payload["source_seq"], source.seq);
  assert_eq!(
    receipt.payload["source_event_prefix_hash"],
    json!(source.event_hash)
  );
  assert_eq!(report["canonical_seq"], source.seq);
  assert_eq!(report["written_at"], receipt.created_at);
  assert_eq!(
    fs::metadata(&s.projection)?.permissions().mode() & 0o777,
    0o600
  );
  let file = fs::read_to_string(&s.projection)?;
  assert_eq!(
    receipt.payload["content_hash"],
    clarity_web::storage::canonical_sha256(file.as_bytes())
  );
  assert_eq!(receipt.payload["size_bytes"], file.len());
  let lines: Vec<Value> = file
    .lines()
    .map(serde_json::from_str)
    .collect::<Result<_, _>>()?;
  let expected: Vec<_> = prefix
    .iter()
    .map(|event| {
      json!({
        "seq":event.seq,"session_id":event.session_id,"event_id":event.event_id,
        "created_at":event.created_at,"event_type":event.event_type
      })
    })
    .collect();
  assert_eq!(
    lines, expected,
    "the complete committed source must be projected, without payloads"
  );
  assert_eq!(
    s.interview("status", &[], 0).await?["data"]["projection_status"],
    *report
  );
  assert_eq!(s.log()?, log, "status must not move the event head");
  Ok(())
}

#[tokio::test]
async fn modified_or_missing_projection_rebuilds_without_invalidating_prompt() -> Result<()> {
  let s = Session::start().await?;
  let original = fs::read_to_string(&s.projection)?;
  let tampered = original.replace("InterviewStarted", "InterviewAborted");
  assert_eq!(original.len(), tampered.len(), "same-length substitution");
  fs::write(&s.projection, tampered)?;
  let original_log = s.log()?;
  let status = s.interview("status", &[], 0).await?;
  assert_eq!(status["state"], "Interviewing");
  assert_eq!(status["last_seq"], s.start["last_seq"]);
  assert_eq!(status["data"]["projection_status"]["status"], "out_of_sync");
  assert!(status["data"]["projection_status"]["rebuild_command"]
    .as_str()
    .context("rebuild hint")?
    .ends_with(" --rebuild-projection"));
  assert_eq!(s.log()?, original_log);
  fs::write(&s.projection, &original)?;
  fs::set_permissions(&s.projection, fs::Permissions::from_mode(0o644))?;
  assert_eq!(
    s.interview("status", &[], 0).await?["data"]["projection_status"]["status"],
    "out_of_sync"
  );
  assert_eq!(
    fs::metadata(&s.projection)?.permissions().mode() & 0o777,
    0o644,
    "status must not repair the file"
  );
  fs::remove_file(&s.projection)?;
  assert_eq!(
    s.interview("status", &[], 0).await?["data"]["projection_status"]["status"],
    "out_of_sync"
  );
  let rebuilt = s.interview("resume", &["--rebuild-projection"], 0).await?;
  assert_eq!(rebuilt["data"]["projection_status"]["status"], "written");
  assert_eq!(rebuilt["data"]["question"], s.start["data"]["question"]);
  assert_eq!(rebuilt["last_seq"], s.start["last_seq"]);
  assert!(fs::read_to_string(&s.projection)?.starts_with(&original));
  let rebuilt_log = s.log()?;
  s.interview("resume", &["--rebuild-projection"], 0).await?;
  assert_eq!(
    s.log()?,
    rebuilt_log,
    "a current rebuild should not append an audit or lock event"
  );
  assert_eq!(
    s.answer(&s.start).await?["data"]["question_counts"]["answered"],
    1
  );
  Ok(())
}

#[tokio::test]
async fn pending_answer_can_commit_after_projection_rebuild() -> Result<()> {
  let s = Session::start().await?;
  let pending = s.pending_answer(ANSWER).await?;
  fs::remove_file(&s.projection)?;
  let rebuilt = s.interview("resume", &["--rebuild-projection"], 0).await?;
  assert_eq!(rebuilt["data"]["projection_status"]["status"], "written");
  assert_eq!(rebuilt["last_seq"], s.start["last_seq"]);
  assert_eq!(rebuilt["data"]["question"], s.start["data"]["question"]);
  let rebuilt_log = s.log()?;

  let saved = finish_pending_input(pending, 0).await?;
  assert_eq!(saved["data"]["question_counts"]["answered"], 1);
  let log = s.log()?;
  assert!(log.starts_with(&rebuilt_log));
  let mut answers = log
    .iter()
    .filter(|event| event.event_type == "UserAnswerRecorded");
  let committed = answers.next().context("missing answer")?;
  assert_eq!(committed.payload["answer"], ANSWER);
  assert_eq!(saved["last_seq"], committed.seq);
  assert!(answers.next().is_none());
  Ok(())
}

#[tokio::test]
async fn pending_answer_rejects_a_changed_prompt_at_the_winning_checkpoint() -> Result<()> {
  let s = Session::start().await?;
  let pending = s
    .pending_answer("This line must not replace the winning answer.")
    .await?;
  let winner = s.answer(&s.start).await?;
  assert_ne!(winner["data"]["question"], s.start["data"]["question"]);
  let committed = s.log()?;

  let rejected = finish_pending_input(pending, 3).await?;
  assert_eq!(rejected["error"]["error_code"], "StaleQuestion");
  for field in ["session_id", "state", "last_seq"] {
    assert_eq!(rejected[field], winner[field], "{field}");
  }
  assert_eq!(
    s.log()?,
    committed,
    "no event may be appended for stale input"
  );
  Ok(())
}

#[tokio::test]
async fn pending_revision_accepts_a_rebuilt_projection_and_preserves_source_answers() -> Result<()>
{
  let s = Session::start().await?;
  let first = s.answer(&s.start).await?;
  let source = s.answer(&first).await?;
  let pending = s.pending_revision(&source, "1", REPLACEMENT).await?;
  let status = s.interview("status", &[], 0).await?;
  assert_eq!(status["last_seq"], source["last_seq"]);
  assert_eq!(status["data"]["question"], source["data"]["question"]);
  fs::remove_file(&s.projection)?;
  let rebuilt = s.interview("resume", &["--rebuild-projection"], 0).await?;
  assert_eq!(rebuilt["last_seq"], source["last_seq"]);
  assert_eq!(rebuilt["data"]["projection_status"]["status"], "written");
  let source_log = s.log()?;

  let revised = finish_pending_input(pending, 0).await?;
  let revised_id = revised["session_id"].as_str().context("revision id")?;
  assert_ne!(revised_id, s.id);
  assert_eq!(revised["data"]["revision_of"], s.id);
  assert_eq!(revised["data"]["question"], source["data"]["question"]);
  assert_eq!(s.log()?, source_log);
  let log = FjallEventStore::open(s.root.path())?.load_events(revised_id)?;
  let start = log
    .iter()
    .find(|event| event.event_type == "InterviewStarted")
    .context("revision start")?;
  assert_eq!(start.payload["source_seq"], source["last_seq"]);
  let revised_answers: Vec<_> = log
    .iter()
    .filter(|event| event.event_type == "UserAnswerRecorded")
    .map(|event| event.payload["answer"].as_str())
    .collect();
  assert_eq!(revised_answers, [Some(REPLACEMENT), Some(ANSWER)]);
  Ok(())
}

#[tokio::test]
async fn pending_revision_rejects_a_competing_answer_without_forking() -> Result<()> {
  let s = Session::start().await?;
  let source = s.answer(&s.start).await?;
  let pending = s.pending_revision(&source, "1", REPLACEMENT).await?;
  let winner = s.answer(&source).await?;
  let committed = s.log()?;
  let sessions = s.sessions().await?;

  let rejected = finish_pending_input(pending, 3).await?;
  assert_eq!(rejected["error"]["error_code"], "StaleQuestion");
  for field in ["session_id", "state", "last_seq"] {
    assert_eq!(rejected[field], winner[field], "{field}");
  }
  assert_eq!(s.log()?, committed);
  assert_eq!(s.sessions().await?, sessions);
  Ok(())
}

#[tokio::test]
async fn pending_revision_rejects_an_aborted_source_without_forking() -> Result<()> {
  let s = Session::start().await?;
  let source = s.answer(&s.start).await?;
  let pending = s.pending_revision(&source, "1", REPLACEMENT).await?;
  s.interview("abort", &[], 0).await?;
  let checkpoint = s.interview("status", &[], 0).await?;
  assert_eq!(checkpoint["state"], "Aborted");
  let committed = s.log()?;
  let sessions = s.sessions().await?;

  let rejected = finish_pending_input(pending, 3).await?;
  assert_eq!(rejected["error"]["error_code"], "CommandNotAllowedInState");
  for field in ["session_id", "state", "last_seq"] {
    assert_eq!(rejected[field], checkpoint[field], "{field}");
  }
  assert_eq!(s.log()?, committed);
  assert_eq!(s.sessions().await?, sessions);
  Ok(())
}

#[tokio::test]
async fn revision_of_an_unanswered_question_does_not_wait_for_input() -> Result<()> {
  let s = Session::start().await?;
  let source = s.answer(&s.start).await?;
  let committed = s.log()?;
  let sessions = s.sessions().await?;
  let (child, input) = s.pending_revision(&source, "2", "").await?;
  let rejected = cli_result(child, 2).await?;
  drop(input);
  assert_eq!(rejected["error"]["error_code"], "InvalidQuestion");
  for field in ["session_id", "state", "last_seq"] {
    assert_eq!(rejected[field], source[field], "{field}");
  }
  assert_eq!(s.log()?, committed);
  assert_eq!(s.sessions().await?, sessions);
  Ok(())
}

#[tokio::test]
async fn projection_write_failure_keeps_committed_answer_and_can_be_rebuilt() -> Result<()> {
  let s = Session::start().await?;
  let outside = tempfile::tempdir()?;
  let unrelated = outside.path().join("not-a-projection.jsonl");
  fs::write(&unrelated, b"unrelated")?;
  fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o644))?;
  fs::remove_file(&s.projection)?;
  symlink(&unrelated, &s.projection)?;
  let answer = s.answer(&s.start).await?;
  assert_eq!(answer["data"]["question_counts"]["answered"], 1);
  assert_eq!(answer["data"]["projection_status"]["status"], "out_of_sync");
  let log = s.log()?;
  let (failed, prefix) = log.split_last().context("failure receipt")?;
  assert_eq!(failed.event_type, "JsonlProjectionFailed");
  assert_eq!(failed.payload["source_seq"], answer["last_seq"]);
  assert_eq!(
    prefix.last().context("committed answer")?.payload["answer"],
    ANSWER
  );
  let resumed = s.interview("resume", &[], 0).await?;
  assert_eq!(resumed["state"], "Interviewing");
  assert_eq!(resumed["last_seq"], answer["last_seq"]);
  let blocked = s.interview("resume", &["--rebuild-projection"], 7).await?;
  assert_eq!(blocked["error"]["error_code"], "ProjectionOutOfSync");
  assert_eq!(blocked["last_seq"], answer["last_seq"]);
  assert!(blocked["error"]["message"]
    .as_str()
    .context("rebuild failure detail")?
    .contains("destination is not a regular file"));
  assert_eq!(fs::read(&unrelated)?, b"unrelated");
  assert_eq!(
    fs::metadata(&unrelated)?.permissions().mode() & 0o777,
    0o644
  );
  assert!(fs::symlink_metadata(&s.projection)?.is_symlink());
  fs::remove_file(&s.projection)?;
  let rebuilt = s.interview("resume", &["--rebuild-projection"], 0).await?;
  assert_eq!(rebuilt["data"]["projection_status"]["status"], "written");
  assert_eq!(rebuilt["last_seq"], answer["last_seq"]);
  assert_eq!(rebuilt["data"]["question"], answer["data"]["question"]);
  assert_eq!(rebuilt["data"]["question_counts"]["answered"], 1);
  Ok(())
}

#[tokio::test]
async fn unprojected_canonical_event_is_visible_without_rewriting_stale_file() -> Result<()> {
  let s = Session::start().await?;
  let before = fs::read(&s.projection)?;
  let start = s.log()?;
  let source = start.last().context("start receipt")?;
  let mut appended = source.clone();
  appended.seq += 1;
  appended.event_id = uuid::Uuid::now_v7().to_string();
  appended.idempotency_key = "crash-after-canonical-commit".into();
  appended.event_type = "GatePassed".into();
  appended.payload = json!({"kind":"gate", "gate_id":"ears", "passed":true});
  appended.prev_event_hash = None;
  appended.event_hash = None;
  {
    let store = FjallEventStore::open(s.root.path())?;
    drop(store.append_acquiring_lock_sync_all(std::slice::from_ref(&appended), &[])?);
    store.write_projection_status(
      &s.id,
      "written",
      Some(appended.seq),
      Some(appended.created_at.clone()),
    )?;
  }
  let observed = s.interview("status", &[], 0).await?;
  assert_eq!(
    observed["data"]["projection_status"]["status"],
    "out_of_sync"
  );
  assert_eq!(
    observed["data"]["projection_status"]["canonical_seq"],
    appended.seq
  );
  assert_eq!(
    observed["data"]["projection_status"]["last_seq"],
    s.start["last_seq"]
  );
  assert_eq!(fs::read(&s.projection)?, before);
  assert_eq!(observed["last_seq"], s.start["last_seq"]);
  let store = FjallEventStore::open(s.root.path())?;
  let cached = store
    .read_projection_status(&s.id)?
    .context("cached record")?;
  assert_eq!(
    cached.last_seq,
    Some(appended.seq),
    "polling status must not rewrite the cache"
  );
  Ok(())
}

//! Black-box checks for local review of a real, isolated interview.
#[cfg(target_os = "linux")]
#[path = "review/interrupt.rs"]
mod interrupt;

use std::{
  env, fs,
  io::{Seek, Write},
  os::unix::fs::PermissionsExt,
  path::PathBuf,
  time::Duration,
};

use anyhow::{Context, Result};
use clarity_web::storage::FjallEventStore;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{process::Command, time::timeout};

const PRIVATE: &str = "Private local example";
const FRICTION: &str =
  "Users are lazy and abandon the CLI after 2 failed runs because there is no clear error message.";
const REVIEWER: &str = "/reviewers/wardley";

fn at<'a>(data: &'a Value, pointer: &str) -> Result<&'a Value> {
  data
    .pointer(pointer)
    .with_context(|| format!("Missing {pointer}"))
}

fn replace(mut data: Value, pointer: &str, value: Value) -> Result<Value> {
  *data
    .pointer_mut(pointer)
    .with_context(|| format!("Missing {pointer}"))? = value;
  Ok(data)
}

fn without(data: &Value, field: &str) -> Result<Value> {
  let mut reduced = data.clone();
  reduced
    .as_object_mut()
    .context("expected an object")?
    .remove(field)
    .context("missing field")?;
  Ok(reduced)
}

async fn run(cmd: &mut Command, code: i32) -> Result<Vec<u8>> {
  let output = timeout(Duration::from_secs(30), cmd.kill_on_drop(true).output()).await??;
  assert_eq!(
    output.status.code(),
    Some(code),
    "command {cmd:?}: {} {}",
    String::from_utf8_lossy(&output.stdout),
    String::from_utf8_lossy(&output.stderr)
  );
  Ok(output.stdout)
}

#[cfg(target_os = "linux")]
fn set_default_read_acl(path: &std::path::Path) -> Result<()> {
  use rustix::fs::{setxattr, XattrFlags};

  // Linux's little-endian POSIX ACL xattr (version 2, no named IDs).
  let read_acl = [
    2, 0, 0, 0, // version
    1, 0, 7, 0, 255, 255, 255, 255, // owner: rwx
    4, 0, 5, 0, 255, 255, 255, 255, // group: r-x
    32, 0, 5, 0, 255, 255, 255, 255, // other: r-x
  ];
  match setxattr(
    path,
    "system.posix_acl_default",
    &read_acl,
    XattrFlags::empty(),
  ) {
    Ok(()) | Err(rustix::io::Errno::NOTSUP) => Ok(()),
    Err(error) => Err(error.into()),
  }
}

struct Interview {
  root: TempDir,
  db: PathBuf,
  bundle: PathBuf,
  source: PathBuf,
  initial: Value,
}

impl Interview {
  async fn create() -> Result<Self> {
    let root = tempfile::tempdir()?;
    let db = root.path().join("db");
    let bundle = root.path().join("saved plan");
    let source = root.path().join("review.json");
    let mut answers = tempfile::tempfile()?;
    // Q5 (index 4) must model human friction so the straw-man gate passes.
    // interview.rs assigns a Lazy limitation when "lazy" appears in answer
    // indexes 3-4, with severity from calculate_specificity(index 4). FRICTION
    // caps at 1.0 (18 words, a number, "because"); PRIVATE scores 0.15, below
    // MIN_REALISM_SEVERITY (0.3).
    for _ in 0..4 {
      writeln!(answers, "{PRIVATE}")?;
    }
    writeln!(answers, "{FRICTION}")?;
    for _ in 0..9 {
      writeln!(answers, "{PRIVATE}")?;
    }
    writeln!(answers, "The CLI shall preserve local drafts.")?;
    writeln!(answers, "When resumed, the CLI shall show progress.")?;
    writeln!(
      answers,
      "If saving fails, the CLI shall not report success."
    )?;
    answers.rewind()?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clarity-plan"));
    cmd
      .env("CLARITY_FJALL_ROOT", &db)
      .env("CLARITY_BIN", env!("CARGO_BIN_EXE_clarity-web"))
      .arg("--output")
      .arg(&bundle)
      .stdin(answers);
    run(&mut cmd, 0).await?;
    let mut session = Self {
      root,
      db,
      bundle,
      source,
      initial: Value::Null,
    };
    session.initial = session.review(&[], 4).await?;
    Ok(session)
  }

  fn review_command(&self) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clarity-review"));
    cmd
      .env("CLARITY_FJALL_ROOT", &self.db)
      .env("CLARITY_BIN", env!("CARGO_BIN_EXE_clarity-web"))
      .arg(&self.bundle);
    cmd
  }

  async fn review(&self, args: &[&str], code: i32) -> Result<Value> {
    let mut cmd = self.review_command();
    for arg in args {
      cmd.arg(arg);
      if *arg == "--prepare" {
        cmd.arg(self.root.path().join("reviewers"));
      } else {
        cmd.arg(&self.source);
      }
    }
    let bytes = run(&mut cmd, code).await?;
    assert!(!String::from_utf8_lossy(&bytes).contains(PRIVATE));
    let data: Value = serde_json::from_slice(&bytes)?;
    if code == 4 {
      assert_eq!(at(&data, "/release_ready")?, false);
    }
    Ok(data)
  }

  fn pass(&self) -> Result<Value> {
    let evidence = at(&self.initial, "/reviewers/wardley/evidence")?
      .as_object()
      .context("evidence map")?;
    let mut claims = Vec::new();
    for (category, ids) in evidence {
      claims.push(
        json!({"gate_id": category, "claim":"Reviewed the evidence for this category.",
        "evidence_event_ids":[at(ids,"/0")?]}),
      );
    }
    assert_eq!(claims.len(), 4);
    Ok(
      json!({"reviewer":"wardley","verdict":"Pass","confidence":0.9,
      "warnings":[],"blocking_findings":[],"required_questions":[],"required_gate_rechecks":[],
      "reviewed_event_prefix_hash":at(&self.initial,"/event_prefix_hash")?,"pass_claims":claims}),
    )
  }

  fn requirement_id(&self) -> Result<Value> {
    let spec: Value = serde_json::from_slice(&fs::read(self.bundle.join("spec.json"))?)?;
    Ok(at(&spec, "/requirements/0/evidence_event_ids/0")?.clone())
  }

  fn write_report(&self, report: &Value, bundle_hash: &Value) -> Result<()> {
    let envelope = json!({"bundle_hash":bundle_hash,"report":report});
    fs::write(&self.source, serde_json::to_vec(&envelope)?)?;
    Ok(())
  }

  async fn check(&self, report: &Value, status: &str) -> Result<Value> {
    self.write_report(report, at(&self.initial, "/bundle_hash")?)?;
    let result = self.review(&["--report"], 4).await?;
    let slot = at(&result, REVIEWER)?;
    assert_eq!(at(slot, "/status")?, status);
    Ok(slot.clone())
  }

  async fn reject(&self, report: &Value) -> Result<()> {
    self.write_report(report, at(&self.initial, "/bundle_hash")?)?;
    let result = self.review(&["--report"], 5).await?;
    assert_eq!(at(&result, "/error")?, "InvalidReport");
    Ok(())
  }

  fn finding(&self) -> Result<Value> {
    Ok(
      json!({"finding_id":"missing-alternative","claim":"Alternative needs confirmation.",
      "gate_ids":["build-buy"],"evidence_event_ids":at(&self.initial,"/reviewers/wardley/evidence/build-buy")?}),
    )
  }

  fn failure(&self, finding: &Value) -> Result<Value> {
    let failed = replace(self.pass()?, "/verdict", json!("Fail"))?;
    let failed = replace(failed, "/pass_claims", json!([]))?;
    replace(failed, "/blocking_findings", json!([finding]))
  }
}

#[tokio::test]
async fn reviewer_packets_are_scoped_and_repeatable() -> Result<()> {
  let session = Interview::create().await?;
  let initial = &session.initial;
  assert_eq!(*initial, session.review(&[], 4).await?);
  assert_eq!(*initial, session.review(&["--prepare"], 4).await?);
  let folder = session.root.path().join("reviewers");
  let mut cmd = session.review_command();
  cmd
    .current_dir(session.root.path())
    .args(["--prepare", "repeat checklists"]);
  let repeated: Value = serde_json::from_slice(&run(&mut cmd, 4).await?)?;
  assert_eq!(*initial, repeated);
  let repeated_folder = session.root.path().join("repeat checklists");
  assert_eq!(folder.metadata()?.permissions().mode() & 0o777, 0o700);
  let reviewers = at(initial, "/reviewers")?
    .as_object()
    .context("reviewers")?;
  assert_eq!(reviewers.len(), 6);
  assert_eq!(
    fs::read_dir(&folder)?
      .collect::<std::io::Result<Vec<_>>>()?
      .len(),
    6
  );
  for (role, details) in reviewers {
    let name = format!("{role}.json");
    let path = folder.join(&name);
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    let packet = fs::read_to_string(&path)?;
    assert_eq!(packet, fs::read_to_string(repeated_folder.join(name))?);
    assert!(!packet.contains(PRIVATE));
    let rubric: Value = serde_json::from_str(&packet)?;
    assert_eq!(at(&rubric, "/reviewer")?, role);
    assert_eq!(
      at(&rubric, "/eligible_event_ids")?,
      at(details, "/evidence")?
    );
    assert_eq!(at(&rubric, "/bundle_hash")?, at(initial, "/bundle_hash")?);
    assert!(rubric.get("verdict").is_none() && rubric.get("report_hash").is_none());
  }
  for role in ["sre", "security"] {
    let missing = at(initial, &format!("/reviewers/{role}/unavailable"))?;
    assert!(missing.as_array().is_some_and(|items| !items.is_empty()));
  }
  let existing = session.review(&["--prepare"], 5).await?;
  assert_eq!(at(&existing, "/error")?, "OutputExists");
  Ok(())
}

#[tokio::test]
async fn review_keeps_the_temporary_report_private_under_umask_022() -> Result<()> {
  let session = Interview::create().await?;
  session.write_report(&session.pass()?, at(&session.initial, "/bundle_hash")?)?;
  fs::set_permissions(&session.source, fs::Permissions::from_mode(0o600))?;
  let scratch = session.root.path().join("scratch");
  let hook = session.root.path().join("cue-bin");
  fs::create_dir(&scratch)?;
  #[cfg(target_os = "linux")]
  set_default_read_acl(&scratch)?;
  fs::create_dir(&hook)?;
  let path = env::var_os("PATH").context("PATH")?;
  let cue = env::split_paths(&path)
    .map(|dir| dir.join("cue"))
    .find(|file| file.is_file())
    .context("Install CUE for integration tests")?
    .canonicalize()?;
  let wrapper = hook.join("cue");
  let modes = session.root.path().join("modes");
  fs::write(
    &wrapper,
    r#"#!/bin/sh
if [ "$1" = export ] && [ "${3##*/}" = report.json ]; then
  stat -c '%a' -- "${3%/*}" "$3" > "$CLARITY_TEST_MODES" || exit 1
fi
exec "$CLARITY_TEST_CUE" "$@"
"#,
  )?;
  fs::set_permissions(wrapper, fs::Permissions::from_mode(0o700))?;

  let mut cmd = Command::new("/bin/sh");
  cmd
    .args(["-c", "umask 022; exec \"$@\"", "review"])
    .arg(env!("CARGO_BIN_EXE_clarity-review"))
    .arg(&session.bundle)
    .arg("--report")
    .arg(&session.source)
    .env("CLARITY_FJALL_ROOT", &session.db)
    .env("CLARITY_BIN", env!("CARGO_BIN_EXE_clarity-web"))
    .env("CLARITY_TEST_MODES", &modes)
    .env("CLARITY_TEST_CUE", cue)
    .env("TMPDIR", &scratch)
    .env(
      "PATH",
      env::join_paths(std::iter::once(hook).chain(env::split_paths(&path)))?,
    );
  let output: Value = serde_json::from_slice(&run(&mut cmd, 4).await?)?;
  assert_eq!(at(at(&output, REVIEWER)?, "/status")?, "evidence_checked");
  assert_eq!(fs::read_to_string(modes)?, "700\n600\n");
  assert!(scratch.read_dir()?.next().is_none());
  Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn draft_and_checklists_are_private_under_a_default_acl() -> Result<()> {
  let mut session = Interview::create().await?;
  let parent = session.root.path().join("shared-work");
  fs::create_dir(&parent)?;
  set_default_read_acl(&parent)?;
  let draft = parent.join("draft");
  let id = at(&session.initial, "/session_id")?
    .as_str()
    .context("session id")?;
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_clarity-plan"));
  cmd
    .env("CLARITY_FJALL_ROOT", &session.db)
    .env("CLARITY_BIN", env!("CARGO_BIN_EXE_clarity-web"))
    .args(["--resume", id, "--draft-only", "--output"])
    .arg(&draft);
  run(&mut cmd, 0).await?;
  assert_eq!(draft.metadata()?.permissions().mode() & 0o777, 0o700);
  for name in ["spec.json", "kirk.json", "bead.json", "assessment.json"] {
    let file = draft.join(name);
    assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read(file)?, fs::read(session.bundle.join(name))?);
  }
  session.bundle = draft;
  let checklists = parent.join("checklists");
  let mut cmd = session.review_command();
  cmd.arg("--prepare").arg(&checklists);
  let status: Value = serde_json::from_slice(&run(&mut cmd, 4).await?)?;
  assert_eq!(status, session.initial);
  assert_eq!(checklists.metadata()?.permissions().mode() & 0o777, 0o700);
  let reviewers = at(&status, "/reviewers")?
    .as_object()
    .context("reviewers")?;
  for role in reviewers.keys() {
    let file = checklists.join(format!("{role}.json"));
    assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
  }
  Ok(())
}

#[tokio::test]
async fn review_can_retry_when_cue_becomes_available() -> Result<()> {
  let session = Interview::create().await?;
  let empty_path = session.root.path().join("without cue");
  fs::create_dir(&empty_path)?;
  let destination = session.root.path().join("reviewers");
  let mut cmd = session.review_command();
  cmd
    .env("PATH", empty_path)
    .arg("--prepare")
    .arg(&destination);
  let response: Value = serde_json::from_slice(&run(&mut cmd, 7).await?)?;
  assert_eq!(
    response,
    json!({"error":"ReviewUnavailable","release_ready":false})
  );
  assert!(!destination.try_exists()?);
  assert_eq!(session.review(&["--prepare"], 4).await?, session.initial);
  assert!(destination.join("wardley.json").is_file());
  Ok(())
}

#[tokio::test]
async fn review_refuses_an_open_database_and_retries_after_release() -> Result<()> {
  let session = Interview::create().await?;
  let id = at(&session.initial, "/session_id")?
    .as_str()
    .context("session id")?;
  let owner = FjallEventStore::open(&session.db)?;
  let committed = owner.load_events(id)?;
  let destination = session.root.path().join("reviewers");
  let scratch = session.root.path().join("scratch");
  fs::create_dir(&scratch)?;
  let mut cmd = session.review_command();
  cmd
    .env("TMPDIR", &scratch)
    .arg("--prepare")
    .arg(&destination);
  let blocked: Value = serde_json::from_slice(&run(&mut cmd, 6).await?)?;
  assert_eq!(at(&blocked, "/error")?, "DatabaseAlreadyOpen");
  assert_eq!(at(&blocked, "/release_ready")?, false);
  assert!(!destination.try_exists()?);
  assert!(scratch.read_dir()?.next().is_none());
  assert_eq!(owner.load_events(id)?, committed);
  drop(owner);

  assert_eq!(session.review(&["--prepare"], 4).await?, session.initial);
  assert!(destination.join("wardley.json").is_file());
  assert_eq!(
    FjallEventStore::open(&session.db)?.load_events(id)?,
    committed
  );
  Ok(())
}

#[tokio::test]
async fn review_evidence_survives_relocation_and_projection_rebuild() -> Result<()> {
  let mut session = Interview::create().await?;
  let id = at(&session.initial, "/session_id")?
    .as_str()
    .context("session id")?;
  let before = FjallEventStore::open(&session.db)?.load_events(id)?;
  let validation = before
    .iter()
    .find(|event| event.event_type == "EnhancedBeadsValidated")
    .context("draft task validation")?;
  assert_eq!(
    at(&session.initial, "/event_prefix_hash")?,
    &json!(validation.event_hash)
  );
  let eligible = at(&session.initial, "/reviewers/test/evidence/property-tests")?;
  assert!(eligible
    .as_array()
    .context("property test evidence")?
    .contains(&json!(validation.event_id)));

  let restored = session.root.path().join("restored db");
  fs::rename(&session.db, &restored)?;
  session.db = restored;
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_clarity-web"));
  cmd.env("CLARITY_FJALL_ROOT", &session.db).args([
    "--json",
    "interview",
    "resume",
    id,
    "--rebuild-projection",
  ]);
  let rebuilt: Value = serde_json::from_slice(&run(&mut cmd, 0).await?)?;
  assert_eq!(at(&rebuilt, "/data/projection_status/status")?, "written");
  let after = FjallEventStore::open(&session.db)?.load_events(id)?;
  assert!(after
    .iter()
    .skip(before.len())
    .any(|event| event.event_type == "JsonlProjectionWritten"));
  assert_eq!(session.review(&[], 4).await?, session.initial);
  Ok(())
}

#[tokio::test]
async fn bundle_must_match_the_committed_interview() -> Result<()> {
  let session = Interview::create().await?;
  let spec = session.bundle.join("spec.json");
  let original = fs::read_to_string(&spec)?;
  fs::write(&spec, original.replace("preserve", "replace"))?;
  let changed = session.review(&[], 5).await?;
  assert_eq!(at(&changed, "/error")?, "ArtifactMismatch");
  let absent = replace(
    serde_json::from_str(&original)?,
    "/session_id",
    json!("clarity-00000000-0000-0000-0000-000000000000"),
  )?;
  fs::write(&spec, serde_json::to_vec(&absent)?)?;
  let changed = session.review(&[], 5).await?;
  assert_eq!(at(&changed, "/error")?, "ReplayFailed");
  fs::write(spec, original)?;
  assert_eq!(session.review(&[], 4).await?, session.initial);
  let assessment = session.bundle.join("assessment.json");
  fs::OpenOptions::new()
    .append(true)
    .open(assessment)?
    .write_all(b"\n")?;
  let changed = session.review(&[], 5).await?;
  assert_eq!(at(&changed, "/error")?, "ArtifactMismatch");
  Ok(())
}

#[tokio::test]
async fn required_lists_must_be_explicit_in_submitted_json() -> Result<()> {
  let session = Interview::create().await?;
  let report = session.pass()?;
  for key in [
    "warnings",
    "blocking_findings",
    "pass_claims",
    "required_questions",
    "required_gate_rechecks",
  ] {
    session.reject(&without(&report, key)?).await?;
  }
  let warning = json!([{"warning_id":"warning","claim":"No evidence"}]);
  session
    .reject(&replace(report, "/warnings", warning)?)
    .await?;
  let finding = session.finding()?;
  for field in ["gate_ids", "evidence_event_ids"] {
    session
      .reject(&session.failure(&without(&finding, field)?)?)
      .await?;
  }
  Ok(())
}

#[tokio::test]
async fn duplicate_reviewers_and_malformed_input_are_rejected() -> Result<()> {
  let session = Interview::create().await?;
  session.check(&session.pass()?, "evidence_checked").await?;
  let duplicates = session.review(&["--report", "--report"], 5).await?;
  assert_eq!(at(&duplicates, "/error")?, "DuplicateReviewer");
  let valid = fs::read_to_string(&session.source)?;
  let duplicate = valid.replacen(r#""report":"#, r#""report":{},"report":"#, 1);
  assert_ne!(valid, duplicate);
  for bad in [r#"{"report":"#, duplicate.as_str()] {
    fs::write(&session.source, bad)?;
    assert_eq!(
      at(&session.review(&["--report"], 5).await?, "/error")?,
      "InvalidReport"
    );
  }
  Ok(())
}

#[tokio::test]
async fn passes_require_fresh_hashes_coverage_and_confidence() -> Result<()> {
  let session = Interview::create().await?;
  let report = session.pass()?;
  let stale = json!(format!("sha256:{}", "0".repeat(64)));
  session.write_report(&report, &stale)?;
  let changed = session.review(&["--report"], 4).await?;
  assert_eq!(at(&changed, "/reviewers/wardley/status")?, "stale");
  session
    .check(
      &replace(report.clone(), "/reviewed_event_prefix_hash", stale)?,
      "stale",
    )
    .await?;
  for (confidence, status) in [(0.74, "low_confidence"), (0.75, "evidence_checked")] {
    session
      .check(
        &replace(report.clone(), "/confidence", json!(confidence))?,
        status,
      )
      .await?;
  }
  let mut partial = report.clone();
  let claims = partial
    .get_mut("pass_claims")
    .and_then(Value::as_array_mut)
    .context("claims")?;
  claims.pop().context("last claim")?;
  session.check(&partial, "missing_categories").await?;
  session
    .check(
      &replace(
        report.clone(),
        "/required_questions",
        json!(["Which alternative?"]),
      )?,
      "repair_requested",
    )
    .await?;
  let evidence = json!([session.requirement_id()?]);
  session
    .check(
      &replace(report, "/pass_claims/0/evidence_event_ids", evidence)?,
      "invalid_evidence",
    )
    .await?;
  Ok(())
}

#[tokio::test]
async fn findings_need_repair_questions_or_a_terminal_flag() -> Result<()> {
  let session = Interview::create().await?;
  let mut finding = session.finding()?;
  let failed = session.failure(&finding)?;
  session.check(&failed, "invalid_failure").await?;
  let repair = replace(
    failed,
    "/required_questions",
    json!(["What alternative was considered?"]),
  )?;
  session.check(&repair, "repair_requested").await?;
  finding
    .as_object_mut()
    .context("finding")?
    .insert("unrecoverable".into(), json!(true));
  session
    .check(&session.failure(&finding)?, "unrecoverable")
    .await?;
  Ok(())
}

#[tokio::test]
async fn multi_category_findings_require_relevant_distinct_evidence() -> Result<()> {
  let session = Interview::create().await?;
  let slot = at(&session.initial, "/reviewers/wardley/evidence")?;
  let user = at(slot, "/user-value/0")?;
  let boundary = at(slot, "/commodity-boundaries")?
    .as_array()
    .and_then(|v| v.last())
    .context("boundary")?;
  let foreign = session.requirement_id()?;
  let multi = json!({"finding_id":"missing-alternative","claim":"Alternative needs confirmation.",
    "gate_ids":["user-value","commodity-boundaries"],"evidence_event_ids":[user,boundary],
    "required_questions":["Which boundaries apply?"]});
  let failed = session.failure(&multi)?;
  session.check(&failed, "repair_requested").await?;
  let pointer = "/blocking_findings/0/evidence_event_ids";
  for bad in [
    json!([user]),
    json!([user, boundary, foreign]),
    json!([user, boundary, user, boundary]),
  ] {
    session
      .check(&replace(failed.clone(), pointer, bad)?, "invalid_evidence")
      .await?;
  }
  let mut terminal = replace(failed, "/confidence", json!(0.74))?;
  let finding = terminal
    .pointer_mut("/blocking_findings/0")
    .and_then(Value::as_object_mut)
    .context("finding")?;
  finding.insert("unrecoverable".into(), json!(true));
  finding.insert("required_questions".into(), json!([]));
  let result = session.check(&terminal, "unrecoverable").await?;
  assert_eq!(at(&result, "/confidence")?, &json!(0.74));
  assert_eq!(at(&result, "/low_confidence")?, true);
  session
    .check(
      &replace(terminal, pointer, json!([foreign]))?,
      "invalid_evidence",
    )
    .await?;
  Ok(())
}

#[tokio::test]
async fn confidence_does_not_round_across_report_boundaries() -> Result<()> {
  let session = Interview::create().await?;
  session.write_report(&session.pass()?, at(&session.initial, "/bundle_hash")?)?;
  let raw = fs::read_to_string(&session.source)?;
  for (number, status) in [
    ("0.74999999999999999", "low_confidence"),
    ("7.5e-1", "evidence_checked"),
    ("1.0000000000000001", "InvalidReport"),
    ("-1e-400", "InvalidReport"),
  ] {
    let exact = raw.replace("\"confidence\":0.9", &format!("\"confidence\":{number}"));
    fs::write(&session.source, exact)?;
    let invalid = status == "InvalidReport";
    let result = session
      .review(&["--report"], if invalid { 5 } else { 4 })
      .await?;
    let pointer = if invalid {
      "/error"
    } else {
      "/reviewers/wardley/status"
    };
    assert_eq!(at(&result, pointer)?, status, "{number}");
  }
  Ok(())
}

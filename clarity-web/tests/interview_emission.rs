//! Emission contract for the interview answer flow.
//!
//! schemas/events.cue requires the answer event type `UserAnswerRecorded`.
//! These tests drive the real CLI against an isolated store root and assert
//! the emitted label, so a regression to the legacy `AnswerRecorded` name
//! fails here before event validation is wired against the schema.
use clarity_web::storage::FjallEventStore;
use serde_json::Value;
use std::{
  error::Error,
  io::Write,
  path::Path,
  process::{Command, Stdio},
};

type TestResult = Result<(), Box<dyn Error>>;
const CLI: &str = env!("CARGO_BIN_EXE_clarity-web");
const PROFILE: &str = "rust-cli";
const FIRST_ANSWER: &str = "Ship the clarity interview CLI";
const LEGACY_LABEL: &str = "\"AnswerRecorded\"";

fn run(
  root: &Path,
  args: &[&str],
  stdin_line: &str,
) -> Result<std::process::Output, Box<dyn Error>> {
  let mut child = Command::new(CLI)
    .env("CLARITY_FJALL_ROOT", root)
    .arg("--json")
    .args(args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;
  let mut stdin = child.stdin.take().ok_or("missing CLI stdin")?;
  stdin.write_all(stdin_line.as_bytes())?;
  drop(stdin);
  let output = child.wait_with_output()?;
  if !output.status.success() {
    return Err(format!("{args:?}: {}", String::from_utf8_lossy(&output.stderr)).into());
  }
  Ok(output)
}

fn json_output(output: &std::process::Output) -> Result<Value, Box<dyn Error>> {
  Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn interview_answer_emits_user_answer_recorded() -> TestResult {
  let root = tempfile::tempdir()?;
  let start = run(
    root.path(),
    &["interview", "start", "--profile", PROFILE],
    "",
  )?;
  let sid = json_output(&start)?["session_id"]
    .as_str()
    .ok_or("missing session_id")?
    .to_string();

  let answer = run(
    root.path(),
    // SessionLockAcquired is seq 1, InterviewStarted seq 2, so the first
    // answer must continue after seq 2.
    &["interview", "answer", &sid, "--expected-seq", "2"],
    &format!("{FIRST_ANSWER}\n"),
  )?;
  let answer_json = json_output(&answer)?;
  assert_eq!(answer_json["state"], "Interviewing");

  let events = FjallEventStore::open(root.path())?.load_events(&sid)?;
  let mut answers = events
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded");
  let recorded = answers.next().ok_or("missing UserAnswerRecorded")?;
  assert!(answers.next().is_none());
  assert!(events.iter().all(|e| e.event_type != "AnswerRecorded"));
  assert_eq!(answer_json["last_seq"], recorded.seq);
  assert_eq!(recorded.actor, "User");
  assert_eq!(recorded.payload["section"], "Original Prompt");
  assert_eq!(recorded.payload["answer"], FIRST_ANSWER);

  Ok(())
}

#[test]
fn interview_status_and_export_report_user_answer_recorded() -> TestResult {
  let root = tempfile::tempdir()?;
  let start = run(
    root.path(),
    &["interview", "start", "--profile", PROFILE],
    "",
  )?;
  let sid = json_output(&start)?["session_id"]
    .as_str()
    .ok_or("missing session_id")?
    .to_string();
  run(
    root.path(),
    &["interview", "answer", &sid, "--expected-seq", "2"],
    &format!("{FIRST_ANSWER}\n"),
  )?;

  // The status consumer counts answers by the same label the emitter writes:
  // a stale "AnswerRecorded" filter would report zero answered questions.
  let status = run(root.path(), &["interview", "status", &sid], "")?;
  let status_json = json_output(&status)?;
  assert_eq!(status_json["data"]["question_counts"]["answered"], 1);
  let status_text = String::from_utf8_lossy(&status.stdout).into_owned();
  assert!(
    !status_text.contains(LEGACY_LABEL),
    "legacy AnswerRecorded label leaked into status output"
  );

  // The export payload consumers validate against schemas/events.cue must
  // carry the same label.
  let export = run(root.path(), &["interview", "export", &sid], "")?;
  let export_path = json_output(&export)?["data"]["export_path"]
    .as_str()
    .ok_or("missing export_path")?
    .to_string();
  let exported: Vec<Value> = std::fs::read_to_string(&export_path)?
    .lines()
    .map(serde_json::from_str)
    .collect::<Result<_, _>>()?;
  let exported_types: Vec<&str> = exported
    .iter()
    .map(|e| {
      e["event_type"]
        .as_str()
        .ok_or("missing event_type in export")
    })
    .collect::<Result<_, _>>()?;
  assert_eq!(exported_types, ["InterviewStarted", "UserAnswerRecorded"]);
  assert!(!std::fs::read_to_string(&export_path)?.contains(LEGACY_LABEL));

  Ok(())
}

fn started_with_answer(root: &Path, answer: &str) -> Result<String, Box<dyn Error>> {
  let start = run(root, &["interview", "start", "--profile", PROFILE], "")?;
  let sid = json_output(&start)?["session_id"]
    .as_str()
    .ok_or("missing session_id")?
    .to_string();
  run(
    root,
    &["interview", "answer", &sid, "--expected-seq", "2"],
    &format!("{answer}\n"),
  )?;
  Ok(sid)
}

fn export_answer_line(export_path: &str) -> Result<Value, Box<dyn Error>> {
  let lines: Vec<Value> = std::fs::read_to_string(export_path)?
    .lines()
    .map(serde_json::from_str)
    .collect::<Result<_, _>>()?;
  lines
    .into_iter()
    .find(|line| line["event_type"] == "UserAnswerRecorded")
    .ok_or_else(|| "missing UserAnswerRecorded line".into())
}

#[test]
fn raw_export_with_consent_commits_reducer_events_and_writes_payloads() -> TestResult {
  let root = tempfile::tempdir()?;
  let sid = started_with_answer(root.path(), FIRST_ANSWER)?;

  let export = run(
    root.path(),
    &["interview", "export", &sid, "--raw", "--export-consent"],
    "",
  )?;
  let export_json = json_output(&export)?;
  assert_eq!(export_json["data"]["raw"], true);
  let export_path = export_json["data"]["export_path"]
    .as_str()
    .ok_or("missing export_path")?;

  let events = FjallEventStore::open(root.path())?.load_events(&sid)?;
  let mut audits = events.iter().filter(|e| {
    matches!(
      e.event_type.as_str(),
      "RawExportRequested" | "RawExportWritten"
    )
  });
  let request = audits.next().ok_or("missing request")?;
  assert_eq!(request.event_type, "RawExportRequested");
  assert_eq!(request.payload["consent_granted"], true);
  let written = audits.next().ok_or("missing receipt")?;
  assert_eq!(written.event_type, "RawExportWritten");
  assert_eq!(
    written.payload["source_seq"],
    export_json["data"]["source_seq"]
  );
  assert_eq!(
    request.payload["destination_path_hash"],
    written.payload["destination_path_hash"]
  );
  let bytes = std::fs::read(export_path)?;
  assert_eq!(
    written.payload["content_hash"],
    clarity_web::storage::canonical_sha256(&bytes)
  );
  assert_eq!(written.payload["size_bytes"], bytes.len());
  assert!(audits.next().is_none());

  let answer_line = export_answer_line(export_path)?;
  assert_eq!(answer_line["payload"]["answer"], FIRST_ANSWER);
  Ok(())
}

#[test]
fn raw_export_without_consent_is_rejected_with_named_error() -> TestResult {
  let root = tempfile::tempdir()?;
  let sid = started_with_answer(root.path(), FIRST_ANSWER)?;

  let out = Command::new(CLI)
    .env("CLARITY_FJALL_ROOT", root.path())
    .args(["--json", "interview", "export", &sid, "--raw"])
    .output()?;
  assert_eq!(out.status.code(), Some(9));
  let body: Value = serde_json::from_slice(&out.stderr)?;
  assert_eq!(
    body["error"]["error_code"],
    "RawExportRequiresExplicitConsent"
  );

  let events = FjallEventStore::open(root.path())?.load_events(&sid)?;
  assert!(!events
    .iter()
    .any(|e| e.event_type == "RawExportRequested" || e.event_type == "RawExportWritten"));
  Ok(())
}

#[test]
fn sanitized_export_keeps_content_and_redacts_secrets() -> TestResult {
  let root = tempfile::tempdir()?;
  let secret = "ghp_0123456789abcdef0123456789abcdefABCD";
  let sid = started_with_answer(
    root.path(),
    &format!("Ship the clarity interview CLI with token {secret}"),
  )?;

  let export = run(root.path(), &["interview", "export", &sid], "")?;
  let export_json = json_output(&export)?;
  assert_eq!(
    export_json["data"]["redaction_summary"]["secrets_redacted"],
    1
  );
  let export_path = export_json["data"]["export_path"]
    .as_str()
    .ok_or("missing export_path")?;

  let text = std::fs::read_to_string(export_path)?;
  assert!(
    !text.contains(secret),
    "secret leaked into sanitized export"
  );
  let answer_line = export_answer_line(export_path)?;
  // §6 / 13ddf3b export privacy: the default sanitized export is metadata-only,
  // so the answer payload is dropped entirely and the secret never surfaces in
  // the file. Redaction is still proven by the summary count and the absent text.
  assert!(
    answer_line.get("payload").is_none(),
    "sanitized export must be metadata-only (no payload)"
  );
  assert!(
    !text.contains("Ship the clarity interview CLI"),
    "sanitized export leaked answer content"
  );
  Ok(())
}

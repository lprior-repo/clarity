//! Emission contract for the interview answer flow.
//!
//! schemas/events.cue requires the answer event type `UserAnswerRecorded`.
//! These tests drive the real CLI against an isolated store root and assert
//! the emitted label, so a regression to the legacy `AnswerRecorded` name
//! fails here before event validation is wired against the schema.
use clarity_web::storage::{canonical_sha256, EventEnvelope, FjallEventStore};
use serde_json::{json, Value};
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
  let status = run(root.path(), &["interview", "status", &sid], "")?;
  assert_eq!(
    json_output(&status)?["data"]["pending_raw_exports"],
    json!([])
  );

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
fn unresolved_raw_export_is_visible_after_reopen_and_later_exports() -> TestResult {
  let root = tempfile::tempdir()?;
  let sid = started_with_answer(root.path(), FIRST_ANSWER)?;
  let status = || -> Result<Value, Box<dyn Error>> {
    json_output(&run(root.path(), &["interview", "status", &sid], "")?)
  };
  let before = status()?;
  let request = {
    let store = FjallEventStore::open(root.path())?;
    let events = store.load_events(&sid)?;
    let head = events.last().ok_or("missing source event")?;
    let mut request = head.clone();
    request.seq = head.seq.checked_add(1).ok_or("invalid sequence")?;
    request.event_id = uuid::Uuid::now_v7().to_string();
    request.idempotency_key = format!("interview export:{sid}:{}", request.seq);
    request.event_type = "RawExportRequested".into();
    request.prev_event_hash = None;
    request.event_hash = None;
    let path = root.path().join("clarity-export-interrupted.jsonl");
    request.payload = json!({
      "kind": "projection", "mode": "raw", "consent_granted": true,
      "destination_path_hash": canonical_sha256(path.as_os_str().as_encoded_bytes()),
      "source_seq": head.seq, "source_event_prefix_hash": head.event_hash,
      "redaction_policy_version": clarity_web::redaction::REDACTION_POLICY_VERSION,
    });
    drop(store.append_acquiring_lock_sync_all(std::slice::from_ref(&request), &[])?);
    request
  };
  let expected = json!([{
    "request_event_id": request.event_id,
    "destination_path_hash": request.payload["destination_path_hash"],
    "source_seq": request.payload["source_seq"],
  }]);
  let pending = status()?;
  assert_eq!(pending["data"]["pending_raw_exports"], expected);
  assert_eq!(pending["last_seq"], before["last_seq"]);
  assert_eq!(pending["data"]["question"], before["data"]["question"]);
  assert!(pending["warnings"]
    .to_string()
    .contains("Raw export is unconfirmed"));

  let denied = Command::new(CLI)
    .env("CLARITY_FJALL_ROOT", root.path())
    .args(["--json", "interview", "export", &sid, "--raw"])
    .output()?;
  assert_eq!(denied.status.code(), Some(9));
  let rejected: Value = serde_json::from_slice(&denied.stderr)?;
  assert_eq!(
    rejected["error"]["error_code"],
    "RawExportRequiresExplicitConsent"
  );

  run(root.path(), &["interview", "export", &sid], "")?;
  let other = run(
    root.path(),
    &["interview", "export", &sid, "--raw", "--export-consent"],
    "",
  )?;
  let report = json_output(&other)?;
  let path = report["data"]["export_path"]
    .as_str()
    .ok_or("missing export path")?;
  assert_eq!(export_answer_line(path)?["payload"]["answer"], FIRST_ANSWER);
  assert_eq!(status()?["data"]["pending_raw_exports"], expected);
  Ok(())
}

fn append_ai_audit(
  root: &Path,
  sid: &str,
  event_type: &str,
  payload: Value,
) -> Result<EventEnvelope, Box<dyn Error>> {
  let store = FjallEventStore::open(root)?;
  let events = store.load_events(sid)?;
  let head = events.last().ok_or("missing interview")?;
  let mut event = head.clone();
  event.seq = head.seq.checked_add(1).ok_or("invalid sequence")?;
  event.event_id = uuid::Uuid::now_v7().to_string();
  event.idempotency_key = format!("ai-status-fixture:{}", event.event_id);
  event.event_type = event_type.into();
  event.payload = payload;
  event.actor = "System".into();
  event.prev_event_hash = None;
  event.event_hash = None;
  drop(store.append_acquiring_lock_sync_all(std::slice::from_ref(&event), &[])?);
  Ok(event)
}

fn record_ai_attempt(
  root: &Path,
  sid: &str,
  effect_id: &str,
  attempt_no: u64,
) -> Result<EventEnvelope, Box<dyn Error>> {
  append_ai_audit(
    root,
    sid,
    "AiCallRequested",
    json!({
      "kind": "ai-call-requested",
      "effect_id": effect_id,
      "operation": "extract_fields",
      "provider": "local",
      "model": "private-fixture-model",
      "attempt_no": attempt_no,
      "max_attempts": 3,
      "schema_hash": canonical_sha256(b"fixture schema"),
      "prompt_hash": canonical_sha256(b"fixture prompt"),
      "redaction_policy_version": clarity_web::redaction::REDACTION_POLICY_VERSION,
      "secret_scan_result": "pass",
      "input_event_ids": [],
      "timeout_ms": 30_000,
    }),
  )
}

fn record_ai_verdict(
  root: &Path,
  request: &EventEnvelope,
  event_type: &str,
  attempt_no: u64,
) -> Result<EventEnvelope, Box<dyn Error>> {
  let passed = event_type == "AiExtractionSucceeded";
  let mut payload = json!({
    "kind": "ai-terminal",
    "effect_id": request.payload["effect_id"],
    "request_event_id": request.event_id,
    "attempt_no": attempt_no,
    "validation_result": if passed {"pass"} else {"fail"},
  });
  if passed {
    payload["response_hash"] = canonical_sha256(b"fixture response").into();
  }
  append_ai_audit(root, &request.session_id, event_type, payload)
}

#[test]
fn interview_status_reports_unconfirmed_ai_outcomes_without_mutating_history() -> TestResult {
  let root = tempfile::tempdir()?;
  let path = root.path();
  let sid = started_with_answer(path, FIRST_ANSWER)?;
  let status = || json_output(&run(path, &["interview", "status", &sid], "")?);
  let human = || -> Result<String, Box<dyn Error>> {
    let output = Command::new(CLI)
      .env("CLARITY_FJALL_ROOT", path)
      .args(["interview", "status", &sid])
      .output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(String::from_utf8(output.stderr)?)
  };
  let before = status()?;
  assert_eq!(before["data"]["pending_ai_effects"], json!([]));
  let request = record_ai_attempt(path, &sid, "effect-1", 1)?;
  let mut expected = json!([{
    "request_event_id": request.event_id,
    "effect_id": "effect-1",
    "operation": "extract_fields",
    "attempt_no": 1,
    "ambiguity_event_id": null,
  }]);
  let unconfirmed = status()?;
  assert_eq!(unconfirmed["state"], before["state"]);
  assert_eq!(unconfirmed["data"]["question"], before["data"]["question"]);
  assert_eq!(unconfirmed["data"]["pending_ai_effects"], expected);
  assert!(!unconfirmed.to_string().contains("private-fixture-model"));

  let recorded = record_ai_verdict(path, &request, "AiEffectAmbiguous", 1)?;
  expected[0]["ambiguity_event_id"] = recorded.event_id.into();
  let committed = FjallEventStore::open(path)?.load_events(&sid)?;
  let ambiguous = status()?;
  let warning = "AI provider outcomes are unconfirmed";
  assert_eq!(ambiguous["data"]["pending_ai_effects"], expected);
  assert!(ambiguous["warnings"].to_string().contains(warning));
  assert!(human()?.contains(warning));
  assert_eq!(FjallEventStore::open(path)?.load_events(&sid)?, committed);

  record_ai_verdict(path, &request, "AiExtractionSucceeded", 1)?;
  let confirmed = status()?;
  assert_eq!(confirmed["data"]["pending_ai_effects"], json!([]));
  assert!(!confirmed["warnings"].to_string().contains(warning));
  assert!(!human()?.contains(warning));
  Ok(())
}

#[test]
fn interview_status_requires_the_latest_ai_request_and_attempt_to_match() -> TestResult {
  let root = tempfile::tempdir()?;
  let path = root.path();
  let sid = started_with_answer(path, FIRST_ANSWER)?;
  let pending = || -> Result<Value, Box<dyn Error>> {
    Ok(
      json_output(&run(path, &["interview", "status", &sid], "")?)?["data"]["pending_ai_effects"]
        .clone(),
    )
  };
  let first = record_ai_attempt(path, &sid, "effect-1", 1)?;
  record_ai_verdict(path, &first, "AiEffectAmbiguous", 1)?;
  let retry = record_ai_attempt(path, &sid, "effect-1", 2)?;
  let other = record_ai_attempt(path, &sid, "effect-2", 1)?;
  let expected = json!([{
    "request_event_id": retry.event_id,
    "effect_id": "effect-1",
    "operation": "extract_fields",
    "attempt_no": 2,
    "ambiguity_event_id": null,
  }]);
  record_ai_verdict(path, &other, "AiCallFailed", 1)?;
  assert_eq!(pending()?, expected);
  record_ai_verdict(path, &first, "AiExtractionSucceeded", 1)?;
  assert_eq!(pending()?, expected);
  record_ai_verdict(path, &retry, "AiExtractionSucceeded", 1)?;
  assert_eq!(pending()?, expected);
  record_ai_verdict(path, &retry, "AiCallFailed", 2)?;
  assert_eq!(pending()?, json!([]));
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

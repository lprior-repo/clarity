//! Exercise the shipped command boundaries on private temporary sessions.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
  collections::BTreeSet,
  path::Path,
  process::{Output, Stdio},
  time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

const CLI: &str = env!("CARGO_BIN_EXE_clarity-web");
const PLAN: &str = env!("CARGO_BIN_EXE_clarity-plan");
const REQUIREMENTS: [&str; 3] = [
  "The CLI shall save the plan.",
  "When resumed, the CLI shall display the next question.",
  "If saving fails, the CLI shall not report success.",
];
const RISKS: &str = concat!(
  "technical: Two terminals could save 2 conflicting answers because the database lock expires before commit. | ",
  "adoption: Developers might ignore warnings because the CLI only shows them after the session ends. | ",
  "resources: Replaying 10000 answers on every write could exceed the memory budget for small machines."
);

const PERSONA_FRICTION: &str =
  "Developers get distracted by multiple terminals and forget which session holds the lock.";

const WORKAROUND_FRICTION: &str = concat!(
  "Lazy teams copy answers manually because the CLI latency is unacceptable under load ",
  "and developers get impatient waiting for the lock; Private example for planning."
);

const VORP_ANSWER: &str = concat!(
  "Ship the interview CLI immediately to save developers 2 hours per session across the whole team | ",
  "The value is immediately clear because saving 2 hours per session right away is obvious | ",
  "Survey research with 40 developers confirms simultaneous submissions cause real data loss weekly | ",
  "The team can build this with existing Rust technology and skill within 2 weeks"
);
const VALUE: &str = concat!(
  "Prevent 2 simultaneous submissions from saving answers under the wrong question. | ",
  "The developer immediately sees a clear message identifying the stale question. | ",
  "A local interview using 2 concurrent terminals reproduced the issue reliably. | ",
  "The team can build this using the existing database sequence checks."
);
const CHANGED: &str = "The CLI shall preserve the session after a restart.";

struct Workspace<'a>(&'a Path);

impl Workspace<'_> {
  async fn process_env(
    &self,
    program: &str,
    args: &[&str],
    input: &str,
    extra: &[(&str, &str)],
  ) -> Result<Output> {
    let mut cmd = Command::new(program);
    cmd
      .args(args)
      .env("CLARITY_FJALL_ROOT", self.0)
      .env("CLARITY_BIN", CLI)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .kill_on_drop(true);
    for (key, value) in extra {
      cmd.env(key, value);
    }
    let mut child = cmd.spawn()?;
    child
      .stdin
      .take()
      .context("missing child stdin")?
      .write_all(input.as_bytes())
      .await?;
    Ok(timeout(Duration::from_secs(30), child.wait_with_output()).await??)
  }

  async fn process(&self, program: &str, args: &[&str], input: &str) -> Result<Output> {
    self.process_env(program, args, input, &[]).await
  }

  async fn run_with(
    &self,
    args: &[&str],
    answer: &str,
    code: i32,
    extra: &[(&str, &str)],
  ) -> Result<Value> {
    let full = [&["--json"][..], args].concat();
    // §6A.5: clarity-web requires the stdin answer line newline-terminated.
    let framed = if answer.is_empty() || answer.ends_with('\n') {
      answer.to_string()
    } else {
      format!("{answer}\n")
    };
    let out = self.process_env(CLI, &full, &framed, extra).await?;
    if out.status.code() != Some(code) {
      eprintln!(
        "DBG run args={args:?} answer={answer:?} expected={code} got={:?} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
      );
    }
    assert_eq!(
      out.status.code(),
      Some(code),
      "{args:?}: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    let stream: &[u8] = if code == 0 { &out.stdout } else { &out.stderr };
    Ok(serde_json::from_slice(stream)?)
  }

  async fn run(&self, args: &[&str], answer: &str, code: i32) -> Result<Value> {
    self.run_with(args, answer, code, &[]).await
  }

  async fn ok(&self, args: &[&str]) -> Result<Value> {
    self.run(args, "", 0).await
  }

  async fn plan(&self, args: &[&str], input: &str) -> Result<String> {
    let out = self.process(PLAN, args, input).await?;
    assert!(
      out.status.success(),
      "{args:?}: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
  }

  async fn answer(&self, sid: &str, seq: u8, text: &str, code: i32) -> Result<Value> {
    // §6A.5 stdin framing requires a newline terminator; provide one so the
    // answer reaches its semantic check (staleness, validity) rather than
    // failing framing outright.
    let framed = if text.ends_with('\n') {
      text.to_string()
    } else {
      format!("{text}\n")
    };
    self
      .run(
        &[
          "interview",
          "answer",
          sid,
          "--expected-seq",
          &seq.to_string(),
        ],
        &framed,
        code,
      )
      .await
  }

  async fn revise(
    &self,
    sid: &str,
    (number, seq): (u8, u8),
    text: &str,
    code: i32,
  ) -> Result<Value> {
    self
      .run(
        &[
          "interview",
          "revise",
          sid,
          "--question",
          &number.to_string(),
          "--expected-seq",
          &seq.to_string(),
        ],
        text,
        code,
      )
      .await
  }
}

fn field<'a>(data: &'a Value, path: &str) -> Result<&'a str> {
  data
    .pointer(path)
    .and_then(Value::as_str)
    .with_context(|| format!("missing string {path}"))
}

fn array<'a>(data: &'a Value, path: &str) -> Result<&'a [Value]> {
  data
    .pointer(path)
    .and_then(Value::as_array)
    .map(Vec::as_slice)
    .with_context(|| format!("missing array {path}"))
}

fn gate<'a>(data: &'a Value, id: &str) -> Result<&'a Value> {
  array(data, "/data/gates")?
    .iter()
    .find(|g| g["gate_id"] == id)
    .with_context(|| format!("missing gate {id}"))
}

/// Assert a failing command emits the stable §6A.2 `error_code` string, not just
/// the exit code, so tests and machine consumers pin the same contract.
async fn fail_code(
  db: &Workspace<'_>,
  args: &[&str],
  code: i32,
  error_code: &str,
) -> Result<Value> {
  let out = db.run(args, "", code).await?;
  assert_eq!(
    field(&out, "/error/error_code")?,
    error_code,
    "{args:?} exit {code}"
  );
  Ok(out)
}

fn evidence(data: &Value) -> Result<BTreeSet<&str>> {
  array(data, "/evidence_event_ids")?
    .iter()
    .map(|v| v.as_str().context("expected an event ID"))
    .collect()
}

async fn saved(folder: &Path, file: &str) -> Result<Value> {
  Ok(serde_json::from_slice(
    &tokio::fs::read(folder.join(file)).await?,
  )?)
}

async fn fill(db: &Workspace<'_>, sid: &str) -> Result<()> {
  let ordinary = "Private example for planning";
  let answers = [
    ordinary,
    ordinary,
    RISKS,
    PERSONA_FRICTION,
    WORKAROUND_FRICTION,
    ordinary,
    VALUE,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
  ];
  for (seq, answer) in (1_u8..=17).zip(answers.into_iter().chain(REQUIREMENTS)) {
    db.process(CLI, &["interview", "resume", sid], "").await?;
    let before = db.ok(&["interview", "resume", sid]).await?;
    // SessionLockAcquired occupies seq 1, so InterviewStarted sits at seq 2 and
    // every interview-only event is offset by one.
    assert_eq!(before["last_seq"], seq + 1);
    assert!(!field(&before, "/data/question")?.is_empty());
    match seq {
      2 => {
        let conflict = db.answer(sid, 1, "stale", 3).await?;
        assert_eq!(conflict["error"]["error_code"], "StaleQuestion");
        let st = db.ok(&["interview", "status", sid]).await?;
        assert_eq!(st["last_seq"], 3);
      }
      3 => {
        db.answer(
          sid,
          seq + 1,
          "technical: one | invalid: two | adoption: three",
          2,
        )
        .await?;
      }
      7 => {
        db.answer(sid, seq + 1, "a | b | c", 2).await?;
      }
      15..=17 => {
        if seq == 15 {
          assert_eq!(gate(&before, "hole-punching")?["passed"], true);
          assert_eq!(gate(&before, "ears")?["passed"], false);
        }
        db.answer(sid, seq + 1, "Vague", 2).await?;
      }
      _ => {}
    }
    db.answer(sid, seq + 1, answer, 0).await?;
  }
  db.answer(sid, 19, "extra", 3).await?;
  Ok(())
}

async fn verify_gates(db: &Workspace<'_>, sid: &str) -> Result<Value> {
  fail_code(db, &["gates", "run", sid], 4, "GateScoreBelowThreshold").await?;
  let report = db.ok(&["gates", "run", sid, "--draft"]).await?;
  assert_eq!(report["data"]["release_ready"], false);
  for name in ["antithesis", "vorp", "hole-punching", "ears"] {
    let result = gate(&report, name)?;
    assert_eq!(result["passed"], true);
    if matches!(name, "hole-punching" | "ears") {
      assert_eq!(evidence(result)?.len(), 3);
    }
  }
  assert!(report["data"]["assessment"]["vorp"]["score"]
    .as_f64()
    .is_some_and(|s| s >= 0.75));
  assert_eq!(array(&report, "/data/assessment/risks")?.len(), 3);
  assert!(!report.to_string().contains("conflicting answers"));
  let status = db.ok(&["interview", "status", sid]).await?;
  assert_eq!(status["data"]["gates"], report["data"]["gates"]);
  let vorp = &status["data"]["assessment"]["vorp"];
  let justification = vorp["justification"]
    .as_str()
    .context("interview status must expose vorp.justification")?;
  assert!(
    justification.contains("simultaneous submissions"),
    "vorp.justification must carry the VORP answer evidence: {justification}"
  );
  let comparison = vorp["replacement_comparison"]
    .as_str()
    .context("interview status must expose vorp.replacement_comparison")?;
  assert!(
    comparison.contains("Private example for planning"),
    "vorp.replacement_comparison must carry the straw man workaround evidence: {comparison}"
  );
  let draft = db.ok(&["spec", "compile", sid]).await?;
  // §8A.4: with all draft gates passing, `spec compile` drives the full terminal
  // chain and lands in `SpecComplete`.
  assert_eq!(draft["state"], "SpecComplete");
  let sections = array(&draft, "/data/kirk/sections")?;
  assert_eq!(sections.len(), 16);
  assert_eq!(
    sections.last().context("metadata")?["metadata"]["gate_results"],
    report["data"]["gates"]
  );
  let requirements: Vec<_> = array(&draft, "/data/spec/requirements")?
    .iter()
    .map(|r| field(r, "/text"))
    .collect::<Result<_>>()?;
  assert_eq!(requirements, REQUIREMENTS);
  assert_eq!(
    draft["data"]["spec"]["gate_results"],
    report["data"]["gates"]
  );
  assert_eq!(draft, db.ok(&["spec", "compile", sid]).await?);
  // §12: compile must commit PME evidence derived from the real interview
  // assessment (VORP scoring + antithesis failure categories).
  let post_compile = db.ok(&["interview", "status", sid]).await?;
  assert_eq!(
    post_compile["data"]["pme_evidence"]["vorp_scored"],
    json!(true),
    "spec compile must emit PmeVorpScored from the real VORP assessment"
  );
  assert_eq!(
    post_compile["data"]["pme_evidence"]["failure_categories_mapped"],
    json!(true),
    "spec compile must emit PmeFailureCategoriesMapped from the real antithesis risks"
  );
  Ok(report)
}

async fn verify_bead(db: &Workspace<'_>, sid: &str, report: &Value) -> Result<String> {
  let args = ["beads", "generate", sid];
  let generated = db.ok(&args).await?;
  assert_eq!(generated, db.ok(&args).await?);
  // `beads generate` carries the compiled gate results, so readiness keeps the
  // terminal `SpecComplete` state.
  assert_eq!(generated["state"], "SpecComplete");
  let data = &generated["data"];
  assert_eq!(data["draft"], true);
  assert_eq!(data["count"], 1);
  let bead = &data["beads"][0];
  assert_eq!(data["bead_artifact_ids"], json!([bead["id"]]));
  let schema = include_bytes!("../../schemas/enhanced-bead.cue");
  assert_eq!(
    data["schema_hash"],
    format!("sha256:{:x}", Sha256::digest(schema))
  );
  let canonical = serde_json::to_vec(&json!({"bead":bead,"schema_hash":data["schema_hash"]}))?;
  assert_eq!(
    data["content_hash"],
    format!("sha256:{:x}", Sha256::digest(canonical))
  );
  let human = db.process(CLI, &args, "").await?;
  assert!(human.status.success());
  let text = String::from_utf8(human.stdout)?;
  assert!(REQUIREMENTS.iter().all(|r| text.contains(r)));
  assert_eq!(
    bead["clarifications"]["clarification_status"],
    "HAS_OPEN_QUESTIONS"
  );
  assert_eq!(
    bead["bead_evidence"][0]["evidence_event_ids"],
    gate(report, "interview-coverage")?["evidence_event_ids"]
  );
  assert_eq!(
    bead["ears_requirements"]["unwanted"][0]["shall_not"],
    "THE SYSTEM SHALL NOT report success."
  );
  assert_eq!(
    bead["e2e_tests"]["pipeline_test"]["execute"]["command"],
    "moon run clarity-web:test"
  );
  db.run(&["beads", "emit", sid], "", 9).await?;
  Ok(field(bead, "/id")?.to_owned())
}

async fn scored_session(db: &Workspace<'_>) -> Result<String> {
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  assert!(!field(&start, "/data/question")?.is_empty());
  assert_eq!(
    field(
      &db.ok(&["sessions", "list"]).await?,
      "/data/sessions/0/session_id"
    )?,
    sid
  );
  // A well-formed but nonexistent session id passes §22A.6 format validation and
  // reaches the missing-start check, yielding exit 7 `InvalidHistory`. A bare
  // token like "absent" is rejected earlier with exit 2 `InvalidSessionId`.
  fail_code(
    db,
    &["interview", "abort", "clarity-absent"],
    7,
    "InvalidHistory",
  )
  .await?;
  let missing = db
    .run(&["interview", "answer", sid], "unguarded", 2)
    .await?;
  assert_eq!(missing["error"]["error_code"], "ExpectedSequenceRequired");
  // §18A.2: SessionLockAcquired occupies seq 1, so the first prompt's head is
  // seq 2; the blank answer must pass the staleness check to reach InvalidAnswer.
  let blank = db.answer(sid, 2, "   ", 2).await?;
  assert_eq!(field(&blank, "/error/error_code")?, "InvalidAnswer");
  for (group, action) in [("gates", "run"), ("spec", "compile"), ("beads", "generate")] {
    fail_code(db, &[group, action, sid], 4, "GateScoreBelowThreshold").await?;
  }
  fill(db, sid).await?;
  let report = verify_gates(db, sid).await?;
  let bead = verify_bead(db, sid, &report).await?;
  let export = db.ok(&["interview", "export", sid]).await?;
  let path = Path::new(field(&export, "/data/export_path")?);
  assert_eq!(path.parent(), Some(db.0));
  let lines = tokio::fs::read_to_string(path).await?;
  assert_eq!(lines.lines().count(), 18);
  // §6: the default sanitized export is metadata-only — payloads removed.
  assert!(!lines.contains("Private example for planning"));
  assert!(!lines.contains("\"payload\""));
  fail_code(
    db,
    &["interview", "export", sid, "--raw"],
    9,
    "RawExportRequiresExplicitConsent",
  )
  .await?;
  db.ok(&["interview", "abort", sid]).await?;
  for (group, action) in [
    ("interview", "abort"),
    ("interview", "resume"),
    ("spec", "compile"),
    ("beads", "generate"),
  ] {
    fail_code(db, &[group, action, sid], 3, "CommandNotAllowedInState").await?;
  }
  assert_eq!(
    db.ok(&["interview", "status", sid]).await?["state"],
    "Aborted"
  );
  Ok(bead)
}

async fn interactive_session(db: &Workspace<'_>, prior_bead: &str) -> Result<String> {
  let pause = db.plan(&[], "A CLI project\n/pause\n").await?;
  let list = db.ok(&["sessions", "list"]).await?;
  let active = field(&list, "/data/sessions/0/session_id")?;
  assert!(pause.contains(active));
  let status = db.ok(&["interview", "status", active]).await?;
  // SessionLockAcquired is seq 1, InterviewStarted seq 2, first answer seq 3.
  assert_eq!(status["last_seq"], 3);
  let partial = db
    .revise(active, (1, 3), "A revised CLI project", 0)
    .await?;
  assert_eq!(partial["data"]["question_counts"]["answered"], 1);
  assert!(
    field(&partial, "/data/answered_questions/0/prompt")?.contains("What exact Rust work scope")
  );
  assert_eq!(partial["data"]["question"], status["data"]["question"]);
  // q0 is pre-answered by the pause plan, then stdin lines fill q1..q16 in
  // order: input_lines[j] answers question j+1 (answers index j+1). The §12
  // evidence slots map as: idx2=q2 antithesis (RISKS), idx4=q4 workaround
  // (replacement comparison + friction), idx3=q3 friction, idx6=q6 VORP.
  // q14..q16 carry the EARS requirements.
  let mut input_lines = vec!["Example answer".to_string(); 16];
  input_lines[1] = RISKS.to_string();
  input_lines[2] = PERSONA_FRICTION.to_string();
  input_lines[3] = WORKAROUND_FRICTION.to_string();
  input_lines[5] = VORP_ANSWER.to_string();
  input_lines[13] = REQUIREMENTS[0].to_string();
  input_lines[14] = REQUIREMENTS[1].to_string();
  input_lines[15] = REQUIREMENTS[2].to_string();
  let input = format!("{}\n", input_lines.join("\n"));
  let finished = db.plan(&["--resume", active], &input).await?;
  assert!(finished.contains("The CLI shall save the plan."));
  let result = db.ok(&["interview", "status", active]).await?;
  let assessment = &result["data"]["assessment"];
  assert_eq!(
    assessment["risks"].as_array().map(Vec::len),
    Some(3),
    "structured antithesis answer must produce three failure categories"
  );
  assert!(
    assessment["vorp"]["score"]
      .as_f64()
      .is_some_and(|s| s >= 0.75),
    "structured VORP answer must score at or above the draft threshold"
  );
  let dir = db.0.join("private-plan");
  let args = [
    "--resume",
    active,
    "--output",
    dir.to_str().context("destination path")?,
  ];
  let output = db.plan(&args, "").await?;
  assert!(!output.contains("The CLI shall"));
  assert_eq!(
    array(&saved(&dir, "kirk.json").await?, "/sections")?.len(),
    16
  );
  assert_eq!(
    array(&saved(&dir, "spec.json").await?, "/requirements")?.len(),
    3
  );
  let bead = saved(&dir, "bead.json").await?;
  assert_eq!(
    bead,
    db.ok(&["beads", "generate", active]).await?["data"]["beads"][0]
  );
  assert_ne!(bead["id"], prior_bead);
  let report = saved(&dir, "assessment.json").await?;
  assert_eq!(report["session_id"], active);
  assert_eq!(report["data"]["assessment"], *assessment);
  // Failure at the rename boundary itself is covered in plan/draft.rs.
  assert!(!db.process(PLAN, &args, "").await?.status.success());
  assert_eq!(bead, saved(&dir, "bead.json").await?);
  Ok(active.to_owned())
}

async fn verify_revisions(db: &Workspace<'_>, active: &str) -> Result<()> {
  let original = db.ok(&["spec", "compile", active]).await?;
  let before = db.ok(&["sessions", "list"]).await?;
  db.revise(active, (15, 19), "vague", 2).await?;
  db.revise(active, (18, 19), "No question", 2).await?;
  db.revise(active, (1, 17), "Lost edit", 3).await?;
  assert_eq!(db.ok(&["sessions", "list"]).await?, before);
  let edited = db.revise(active, (15, 19), CHANGED, 0).await?;
  let new_id = field(&edited, "/session_id")?;
  assert_ne!(active, new_id);
  // Revised session renumbers from seq 1: 18 copied events (start + 17 answers).
  assert_eq!(edited["last_seq"], 18);
  assert_eq!(edited["data"]["revision_of"], active);
  assert!(!edited.to_string().contains(CHANGED));
  let revised = db.ok(&["spec", "compile", new_id]).await?;
  assert_eq!(field(&revised, "/data/spec/requirements/0/text")?, CHANGED);
  assert_eq!(
    field(&revised, "/data/spec/requirements/1/text")?,
    "When resumed, the CLI shall display the next question."
  );
  assert_eq!(db.ok(&["spec", "compile", active]).await?, original);
  let bead = db.ok(&["beads", "generate", new_id]).await?;
  assert_ne!(
    bead["data"]["beads"][0]["id"],
    saved(&db.0.join("private-plan"), "bead.json").await?["id"]
  );
  let old_ids = evidence(&original["data"]["spec"]["gate_results"][0])?;
  let new_ids = evidence(&revised["data"]["spec"]["gate_results"][0])?;
  assert_eq!(old_ids.len(), 17);
  assert_eq!(new_ids.len(), 17);
  assert!(old_ids.is_disjoint(&new_ids));
  let out = db.0.join("revision");
  db.plan(
    &[
      "--resume",
      active,
      "--revise",
      "15",
      "--output",
      out.to_str().context("revision path")?,
    ],
    &format!("bad\n{CHANGED}\n"),
  )
  .await?;
  assert_eq!(
    field(&saved(&out, "spec.json").await?, "/requirements/0/text")?,
    CHANGED
  );
  assert_eq!(db.ok(&["spec", "compile", active]).await?, original);
  Ok(())
}

async fn verify_pages(db: &Workspace<'_>) -> Result<()> {
  let all = db.ok(&["sessions", "list"]).await?;
  let rows = array(&all, "/data/sessions")?;
  let mut paged = Vec::new();
  let mut cursor = None::<String>;
  for _ in rows {
    let mut args = vec!["sessions", "list", "--limit", "1"];
    if let Some(token) = cursor.as_deref() {
      args.extend(["--after", token]);
    }
    let page = db.ok(&args).await?;
    paged.extend_from_slice(array(&page, "/data/sessions")?);
    cursor = page
      .pointer("/data/next_cursor")
      .and_then(Value::as_str)
      .map(str::to_owned);
    if cursor.is_none() {
      break;
    }
  }
  assert_eq!(paged, rows);
  fail_code(db, &["sessions", "list", "--limit", "0"], 2, "InvalidPage").await?;
  for cursor in [
    "invalid",
    "/",
    "garbage/foo",
    "2026-02-30T00:00:00Z/clarity-00000000-0000-4000-8000-000000000000",
    "2026-02-01T00:00:00Z/clarity-wrong",
    "2026-01-01T00:00:00Z/",
    "2026-01-01T00:00:00Z/not-a-session",
    "2026-01-01T00:00:00Z/id/extra",
  ] {
    let error = db
      .run(&["sessions", "list", "--after", cursor], "", 2)
      .await?;
    assert_eq!(field(&error, "/error/error_code")?, "InvalidPage");
  }
  Ok(())
}

#[tokio::test]
async fn dogfood_private_planning_across_processes() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let previous = scored_session(&db).await?;
  let active = interactive_session(&db, &previous).await?;
  verify_revisions(&db, &active).await?;
  verify_pages(&db).await
}

/// §23/§26.10 fail-closed: `beads generate` runs the real CUE validation of the
/// enhanced bead and must reject with exit 5 `SchemaValidationFailed` when the
/// validation cannot pass, committing no `EnhancedBeadsValidated` evidence. A
/// session with complete answers and clean draft gates still fails closed while
/// `cue` is unavailable, then succeeds once validation can run.
#[tokio::test]
async fn beads_generate_fails_closed_without_cue_validation() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?.to_owned();
  fill(&db, &sid).await?;
  // Strip `cue` from PATH so the §8A.3 CUE validation cannot run. Generation
  // must fail closed rather than fabricate validated bead evidence.
  let rejected = db
    .run_with(
      &["beads", "generate", &sid],
      "",
      5,
      &[("PATH", "/nonexistent")],
    )
    .await?;
  assert_eq!(
    field(&rejected, "/error/error_code")?,
    "SchemaValidationFailed",
    "generation must fail closed when CUE validation cannot run"
  );
  // Fail closed means no bead-validation event reached the committed log.
  let status = db.ok(&["interview", "status", &sid]).await?;
  assert!(
    !array(&status, "/data/artifacts")?
      .iter()
      .any(|artifact| artifact["event_type"] == "EnhancedBeadsValidated"),
    "a rejected generate must not commit EnhancedBeadsValidated"
  );
  // With the real `cue` available, the same session generates successfully.
  let generated = db.ok(&["beads", "generate", &sid]).await?;
  assert_eq!(generated["data"]["count"], 1);
  Ok(())
}

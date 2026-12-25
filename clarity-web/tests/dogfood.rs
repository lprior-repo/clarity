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

#[cfg(target_os = "linux")]
#[path = "dogfood/beads_interrupt.rs"]
mod beads_interrupt;
#[cfg(target_os = "linux")]
#[path = "dogfood/plan_interrupt.rs"]
mod plan_interrupt;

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
// A freeform VORP answer that scores nothing: `parse_vorp` finds no `|`-separated
// quartet, so the VORP gate fails closed and the PME gate fails on the missing
// scored section. This is the repair trigger for the reviewer-repair regressions.
const WEAK_VORP: &str = "freeform: no measurable benefit yet";
const CHANGED: &str = "The CLI shall preserve the session after a restart.";

struct Workspace<'a>(&'a Path);

impl Workspace<'_> {
  fn events(&self, id: &str) -> Result<Vec<clarity_web::storage::EventEnvelope>> {
    Ok(clarity_web::storage::FjallEventStore::open(self.0)?.load_events(id)?)
  }

  async fn process_env(
    &self,
    program: &str,
    args: &[&str],
    input: impl AsRef<[u8]>,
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
      .write_all(input.as_ref())
      .await?;
    Ok(timeout(Duration::from_secs(90), child.wait_with_output()).await??)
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

  async fn review(&self, bundle: &Path, code: i32) -> Result<Value> {
    let args = [bundle.to_str().context("draft path")?];
    let out = self
      .process(env!("CARGO_BIN_EXE_clarity-review"), &args, "")
      .await?;
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    let review: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(review["release_ready"], false);
    Ok(review)
  }

  async fn answer(&self, sid: &str, seq: u64, text: &str, code: i32) -> Result<Value> {
    self
      .run(
        &[
          "interview",
          "answer",
          sid,
          "--expected-seq",
          &seq.to_string(),
        ],
        text,
        code,
      )
      .await
  }

  async fn revise(
    &self,
    sid: &str,
    (number, seq): (u8, u64),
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

fn sequence(envelope: &Value) -> Result<u64> {
  envelope["last_seq"]
    .as_u64()
    .context("missing prompt sequence")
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

/// Find a gate inside a compiled spec's `gate_results` array (the canonical
/// compile routing table), distinct from the `gates run` draft report.
fn spec_gate<'a>(data: &'a Value, id: &str) -> Result<&'a Value> {
  array(data, "/data/spec/gate_results")?
    .iter()
    .find(|g| g["gate_id"] == id)
    .with_context(|| format!("missing spec gate {id}"))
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
  fill_with(db, sid, VALUE).await
}

async fn fill_with(db: &Workspace<'_>, sid: &str, slot6: &str) -> Result<()> {
  fill_with_requirements(db, sid, slot6, REQUIREMENTS).await
}

async fn fill_with_requirements(
  db: &Workspace<'_>,
  sid: &str,
  slot6: &str,
  requirements: [&str; 3],
) -> Result<()> {
  let ordinary = "Private example for planning";
  let answers = [
    ordinary,
    ordinary,
    RISKS,
    PERSONA_FRICTION,
    WORKAROUND_FRICTION,
    ordinary,
    slot6,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
    ordinary,
  ];
  let mut head = sequence(&db.ok(&["interview", "resume", sid]).await?)?;
  let initial = head;
  for (question, answer) in (1..=17).zip(answers.into_iter().chain(requirements)) {
    let before = db.ok(&["interview", "resume", sid]).await?;
    assert_eq!(sequence(&before)?, head);
    assert!(!field(&before, "/data/question")?.is_empty());
    match question {
      2 => {
        let conflict = db.answer(sid, initial, "stale", 3).await?;
        assert_eq!(conflict["error"]["error_code"], "StaleQuestion");
        let st = db.ok(&["interview", "status", sid]).await?;
        assert_eq!(sequence(&st)?, head);
      }
      3 => {
        db.answer(
          sid,
          head,
          "technical: one | invalid: two | adoption: three",
          2,
        )
        .await?;
      }
      7 => {
        db.answer(sid, head, "a | b | c", 2).await?;
      }
      15..=17 => {
        if question == 15 {
          assert_eq!(gate(&before, "hole-punching")?["passed"], true);
          assert_eq!(gate(&before, "ears")?["passed"], false);
        }
        db.answer(sid, head, "Vague", 2).await?;
      }
      _ => {}
    }
    head = sequence(&db.answer(sid, head, answer, 0).await?)?;
  }
  let extra = db.answer(sid, head, "extra", 3).await?;
  assert_eq!(
    field(&extra, "/error/error_code")?,
    "CommandNotAllowedInState"
  );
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
  let events = db.events(sid)?;
  let position = |event_type| {
    events
      .iter()
      .position(|event| event.event_type == event_type)
      .with_context(|| format!("missing {event_type}"))
  };
  assert!(position("ArtifactCompileRequested")? < position("KirkCompiled")?);
  assert!(position("BeadGenerationRequested")? < position("EnhancedBeadsValidated")?);
  assert!(position("EnhancedBeadsValidated")? < position("SpecCompleted")?);
  let path = field(&draft, "/data/projection_status/path")?;
  let transcript = tokio::fs::read(path).await?;
  assert_eq!(draft, db.ok(&["spec", "compile", sid]).await?);
  assert_eq!(events, db.events(sid)?);
  assert_eq!(transcript, tokio::fs::read(path).await?);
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
  let events = db.events(sid)?;
  let generated = db.ok(&args).await?;
  assert_eq!(generated, db.ok(&args).await?);
  assert_eq!(events, db.events(sid)?);
  // `beads generate` carries the compiled gate results, so readiness keeps the
  // terminal `SpecComplete` state.
  assert_eq!(generated["state"], "SpecComplete");
  let data = &generated["data"];
  assert_eq!(data["draft"], true);
  assert_eq!(data["count"], 1);
  let bead = &data["beads"][0];
  assert_eq!(data["bead_artifact_ids"], json!([bead["id"]]));
  let validation = events
    .iter()
    .find(|event| event.event_type == "EnhancedBeadsValidated")
    .context("committed bead validation")?;
  assert_eq!(validation.payload["artifact_id"], bead["id"]);
  assert_eq!(validation.payload["schema_hash"], data["schema_hash"]);
  assert_eq!(
    validation.payload["payload_hash"],
    format!("sha256:{:x}", Sha256::digest(serde_json::to_vec(bead)?))
  );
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
    "moon run :test"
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
  let blank = db.answer(sid, sequence(&start)?, "   ", 2).await?;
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
  let head = sequence(&status)?;
  let partial = db
    .revise(active, (1, head), "A revised CLI project", 0)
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
    "--draft-only",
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
  let head = sequence(&db.ok(&["interview", "status", active]).await?)?;
  db.revise(active, (15, head), "vague", 2).await?;
  db.revise(active, (18, head), "No question", 2).await?;
  db.revise(active, (1, head - 1), "Lost edit", 3).await?;
  assert_eq!(db.ok(&["sessions", "list"]).await?, before);
  let edited = db.revise(active, (15, head), CHANGED, 0).await?;
  let new_id = field(&edited, "/session_id")?;
  assert_ne!(active, new_id);
  assert_eq!(edited["data"]["question_counts"]["answered"], 17);
  assert_eq!(edited["data"]["projection_status"]["status"], "written");
  assert_eq!(edited["data"]["revision_of"], active);
  assert!(!edited.to_string().contains(CHANGED));
  let revised = db.ok(&["spec", "compile", new_id]).await?;
  assert_eq!(field(&revised, "/data/spec/requirements/0/text")?, CHANGED);
  assert_eq!(
    field(&revised, "/data/spec/requirements/1/text")?,
    "When resumed, the CLI shall display the next question."
  );
  let regenerated = db.ok(&["spec", "compile", active]).await?;
  for key in ["kirk", "spec"] {
    assert_eq!(regenerated["data"][key], original["data"][key]);
  }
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
  let regenerated = db.ok(&["spec", "compile", active]).await?;
  for key in ["kirk", "spec"] {
    assert_eq!(regenerated["data"][key], original["data"][key]);
  }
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
    "2026-02-01T00:00:00Z/clarity-",
    "2026-02-01T00:00:00Z/clarity-invalid token",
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

/// Put a `cue` first on PATH that rejects only the enhanced bead definition and
/// passes everything else to the real one. Returns the PATH to use.
async fn reject_bead_schema(dir: &Path) -> Result<String> {
  use std::os::unix::fs::PermissionsExt;
  tokio::fs::create_dir(dir).await?;
  let found = Command::new("sh")
    .args(["-c", "command -v cue"])
    .output()
    .await?;
  let real = String::from_utf8(found.stdout)?;
  let shim = dir.join("cue");
  tokio::fs::write(
    &shim,
    format!(
      "#!/bin/sh\ncase \"$*\" in *'#ClarityEnhancedBead'*) echo 'rejected by test' >&2; exit 1;; esac\nexec '{}' \"$@\"\n",
      real.trim()
    ),
  )
  .await?;
  tokio::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).await?;
  Ok(format!("{}:{}", dir.display(), std::env::var("PATH")?))
}

#[tokio::test]
async fn compile_does_not_complete_when_cue_rejects_the_enhanced_bead() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  fill(&db, sid).await?;
  let before = db.ok(&["interview", "status", sid]).await?;
  // Outside the database root, where the CLI clears execute permissions.
  let shims = tempfile::tempdir()?;
  let path = reject_bead_schema(&shims.path().join("cue shim")).await?;
  let rejected = db
    .run_with(&["spec", "compile", sid], "", 5, &[("PATH", &path)])
    .await?;
  assert_eq!(
    field(&rejected, "/error/error_code")?,
    "SchemaValidationFailed"
  );
  assert!(field(&rejected, "/error/message")?.contains("enhanced bead failed CUE validation"));
  assert_eq!(rejected["state"], before["state"]);
  assert_eq!(rejected["last_seq"], before["last_seq"]);
  let committed = db.events(sid)?;
  assert!(committed
    .iter()
    .any(|event| event.event_type == "ArtifactCompileRequested"));
  assert!(committed
    .iter()
    .any(|event| event.event_type == "BeadGenerationRequested"));
  assert!(!committed.iter().any(|event| matches!(
    event.event_type.as_str(),
    "CueSpecValidated" | "EnhancedBeadsValidated" | "SpecCompleted"
  )));
  assert_eq!(
    db.ok(&["interview", "status", sid]).await?["state"],
    before["state"]
  );
  Ok(())
}

/// A requirement without its condition used to be saved, then failed schema
/// validation after the last question. It must be refused at the prompt.
#[tokio::test]
async fn requirements_without_a_condition_are_refused_at_the_prompt() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  fill(&db, sid).await?;
  let head = sequence(&db.ok(&["interview", "status", sid]).await?)?;
  for (question, answer) in [
    (2, "freeform:"),
    (16, "The CLI shall display the next question."),
    (17, "The CLI shall not report success."),
    (17, "If saving fails, the CLI shall report an error."),
  ] {
    let rejected = db.revise(sid, (question, head), answer, 2).await?;
    assert_eq!(field(&rejected, "/error/error_code")?, "InvalidAnswer");
  }
  Ok(())
}

async fn reject_answer_frame(
  db: &Workspace<'_>,
  args: &[&str],
  before: &Value,
  input: &[u8],
  (code, exit): (&str, i32),
) -> Result<()> {
  let full = [&["--json"][..], args].concat();
  let out = db.process_env(CLI, &full, input, &[]).await?;
  check_rejected_answer(&out, args, before, (code, exit))
}

fn check_rejected_answer(
  out: &Output,
  args: &[&str],
  before: &Value,
  (code, exit): (&str, i32),
) -> Result<()> {
  assert_eq!(out.status.code(), Some(exit), "{args:?}: {out:?}");
  assert!(out.stdout.is_empty());
  let err: Value = serde_json::from_slice(&out.stderr)?;
  assert_eq!(err["error"]["error_code"], code);
  for field in ["session_id", "state", "last_seq"] {
    assert_eq!(
      err[field], before[field],
      "{field} must identify the saved prompt"
    );
  }
  Ok(())
}

#[tokio::test]
async fn answer_and_revision_preserve_prompt_on_incomplete_or_invalid_input() -> Result<()> {
  const LIMIT: usize = 65_536;
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  let text = "é".repeat(LIMIT / 2);
  let over = format!("{text}x\n");
  let frames = [
    (b"".as_slice(), "StdinClosed", 3),
    (b"partial answer", "StdinClosed", 3),
    (text.as_bytes(), "StdinClosed", 3),
    (b"not UTF-8\xff\n", "InputEncodingInvalid", 2),
    (b"answer\r\r\n", "InvalidAnswer", 2),
    (over.as_bytes(), "InputTooLarge", 2),
  ];
  let first_seq = sequence(&start)?.to_string();
  let answer = ["interview", "answer", sid, "--expected-seq", &first_seq];
  let before = db.events(sid)?;
  for (bytes, code, exit) in frames {
    reject_answer_frame(&db, &answer, &start, bytes, (code, exit)).await?;
  }
  assert_eq!(db.events(sid)?, before);
  let first = db.run(&answer, &format!("{text}\r\n"), 0).await?;
  assert_eq!(first["data"]["question_counts"]["answered"], 1);
  let second_seq = sequence(&first)?.to_string();
  let revise = [
    "interview",
    "revise",
    sid,
    "--question",
    "1",
    "--expected-seq",
    &second_seq,
  ];
  let answered = db.events(sid)?;
  for (bytes, code, exit) in frames {
    reject_answer_frame(&db, &revise, &first, bytes, (code, exit)).await?;
  }
  assert_eq!(db.events(sid)?, answered);
  let list = db.ok(&["sessions", "list"]).await?;
  assert_eq!(array(&list, "/data/sessions")?.len(), 1);
  let replacement = "à".repeat(LIMIT / 2);
  let revised = db.run(&revise, &format!("{replacement}\n"), 0).await?;
  assert_ne!(revised["session_id"], sid);
  for (id, saved) in [(sid, text), (field(&revised, "/session_id")?, replacement)] {
    let events = db.events(id)?;
    let answer = events
      .iter()
      .find(|event| event.event_type == "UserAnswerRecorded")
      .context("committed answer")?;
    assert_eq!(answer.payload["answer"], saved);
  }
  Ok(())
}

#[cfg(unix)]
async fn interrupt_incomplete_answer(
  db: &Workspace<'_>,
  args: &[&str],
  before: &Value,
) -> Result<()> {
  use std::io::Write;

  let (reader, mut input) = std::io::pipe()?;
  input.write_all(b"An interrupted answer must not be committed")?;
  let probe = reader.try_clone()?;
  let child = Command::new(CLI)
    .arg("--json")
    .args(args)
    .env("CLARITY_FJALL_ROOT", db.0)
    .stdin(Stdio::from(reader))
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()?;
  timeout(Duration::from_secs(90), async {
    while rustix::io::ioctl_fionread(&probe)? != 0 {
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok::<_, rustix::io::Errno>(())
  })
  .await
  .context("CLI did not read the partial line")??;
  drop(probe);
  let pid = rustix::process::Pid::from_raw(i32::try_from(child.id().context("child pid")?)?)
    .context("invalid child pid")?;
  rustix::process::kill_process(pid, rustix::process::Signal::INT)?;
  let out = timeout(Duration::from_secs(5), child.wait_with_output())
    .await
    .context("SIGINT must exit while stdin remains open")??;
  drop(input);
  check_rejected_answer(&out, args, before, ("Interrupted", 130))
}

#[cfg(unix)]
#[tokio::test]
async fn direct_interrupt_preserves_the_prompt_and_creates_no_revision() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let started = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&started, "/session_id")?;
  let resume = ["interview", "resume", sid];
  let before = db.events(sid)?;
  let seq = sequence(&started)?.to_string();
  let answer = ["interview", "answer", sid, "--expected-seq", &seq];
  interrupt_incomplete_answer(&db, &answer, &started).await?;
  assert_eq!(db.events(sid)?, before);
  let resumed = db.ok(&resume).await?;
  assert_eq!(resumed["last_seq"], started["last_seq"]);
  assert_eq!(resumed["data"]["question"], started["data"]["question"]);
  let saved = db
    .run(&answer, "Save the confirmed plan on restart", 0)
    .await?;
  assert_eq!(saved["data"]["question_counts"]["answered"], 1);
  let answered = db.events(sid)?;
  let seq = sequence(&saved)?.to_string();
  let revise = [
    "interview",
    "revise",
    sid,
    "--question",
    "1",
    "--expected-seq",
    &seq,
  ];
  interrupt_incomplete_answer(&db, &revise, &saved).await?;
  let list = db.ok(&["sessions", "list"]).await?;
  assert_eq!(array(&list, "/data/sessions")?.len(), 1);
  assert_eq!(db.events(sid)?, answered);
  let revised = db
    .run(&revise, "Save and reopen the private plan", 0)
    .await?;
  assert_ne!(revised["session_id"], sid);
  assert_eq!(revised["data"]["revision_of"], sid);
  assert_eq!(db.events(sid)?, answered);
  Ok(())
}

#[tokio::test]
async fn terminal_draft_can_resume_after_cue_is_restored() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  fill(&db, sid).await?;
  let status = ["interview", "status", sid];
  let before = db.ok(&status).await?;
  let empty_path = tmp.path().join("without cue");
  tokio::fs::create_dir(&empty_path).await?;
  let args = ["--resume", sid];
  let rejected = db
    .process_env(
      PLAN,
      &args,
      "",
      &[("PATH", empty_path.to_str().context("empty PATH")?)],
    )
    .await?;
  assert_eq!(rejected.status.code(), Some(7), "{rejected:?}");
  let error = String::from_utf8(rejected.stderr)?;
  assert!(
    error.contains("CueUnavailable") && error.contains("Install CUE"),
    "{error}"
  );
  let printed = String::from_utf8(rejected.stdout)?;
  assert!(
    printed.contains(sid) && !printed.contains("Private draft for"),
    "{printed}"
  );
  let after = db.ok(&status).await?;
  assert_eq!(after["state"], before["state"]);
  assert_eq!(after["last_seq"], before["last_seq"]);
  assert_eq!(after["data"]["question_counts"]["answered"], 17);
  assert_eq!(after["data"]["artifacts"], before["data"]["artifacts"]);
  let pending = db.events(sid)?;
  let request = pending
    .iter()
    .find(|event| event.event_type == "ArtifactCompileRequested")
    .context("saved compile request")?;
  assert!(!pending.iter().any(|event| matches!(
    event.event_type.as_str(),
    "CueSpecValidated" | "EnhancedBeadsValidated" | "SpecCompleted"
  )));

  let printed = db.plan(&args, "").await?;
  assert!(
    printed.contains(&format!("Private draft for {sid}")),
    "{printed}"
  );
  assert!(REQUIREMENTS
    .iter()
    .all(|requirement| printed.contains(requirement)));
  assert_eq!(db.ok(&status).await?["state"], "SpecComplete");
  let completed = db.events(sid)?;
  assert_eq!(
    completed
      .iter()
      .filter(|event| event.event_type == "ArtifactCompileRequested")
      .collect::<Vec<_>>(),
    [request]
  );
  assert!(completed
    .iter()
    .any(|event| event.event_type == "CueSpecValidated" && event.seq > request.seq));
  Ok(())
}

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
      7,
      &[("PATH", "/nonexistent")],
    )
    .await?;
  assert_eq!(
    field(&rejected, "/error/error_code")?,
    "CueUnavailable",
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
  let interrupted = db.events(&sid)?;
  let request = interrupted
    .iter()
    .find(|event| event.event_type == "BeadGenerationRequested")
    .context("durable bead request despite validation error")?;
  let generated = db.ok(&["beads", "generate", &sid]).await?;
  assert_eq!(generated["data"]["count"], 1);
  let completed = db.events(&sid)?;
  let requests: Vec<_> = completed
    .iter()
    .filter(|event| event.event_type == "BeadGenerationRequested")
    .collect();
  assert_eq!(requests, [request]);
  let outcome = completed
    .iter()
    .find(|event| event.event_type == "EnhancedBeadsValidated")
    .context("successful retry must commit validation")?;
  assert!(outcome.seq > request.seq);
  assert_eq!(outcome.payload["validated"], true);
  Ok(())
}

fn isolated_tracker_process(root: &Path, program: &str, args: &[&str]) -> Result<Command> {
  let path = std::env::var_os("PATH").context("PATH")?;
  let sandbox_path =
    std::env::join_paths(std::iter::once(root.join("bin")).chain(std::env::split_paths(&path)))?;
  let mut cmd = Command::new(program);
  cmd
    .args(args)
    .current_dir(root)
    .env_clear()
    .env("PATH", sandbox_path)
    .env("HOME", root.join("home"))
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env("GIT_AUTHOR_NAME", "Clarity test")
    .env("GIT_AUTHOR_EMAIL", "clarity-test@example.invalid")
    .env("GIT_COMMITTER_NAME", "Clarity test")
    .env("GIT_COMMITTER_EMAIL", "clarity-test@example.invalid")
    .env("CLARITY_FJALL_ROOT", root.join("sessions"))
    .stdin(Stdio::null())
    .kill_on_drop(true);
  Ok(cmd)
}

async fn isolated_tracker_command(root: &Path, program: &str, args: &[&str]) -> Result<Output> {
  let mut cmd = isolated_tracker_process(root, program, args)?;
  Ok(timeout(Duration::from_secs(90), cmd.output()).await??)
}

async fn isolated_tracker_json(
  root: &Path,
  program: &str,
  args: &[&str],
  exit: i32,
) -> Result<Value> {
  let out = isolated_tracker_command(root, program, args).await?;
  assert_eq!(out.status.code(), Some(exit), "{args:?}: {out:?}");
  Ok(serde_json::from_slice(if exit == 0 {
    &out.stdout
  } else {
    &out.stderr
  })?)
}

async fn init_tracker(root: &Path) -> Result<()> {
  tokio::fs::create_dir(root.join("home")).await?;
  let init_git = isolated_tracker_command(root, "git", &["init", "--quiet", "--template="]).await?;
  assert!(init_git.status.success(), "{init_git:?}");
  let init_bd = isolated_tracker_command(
    root,
    "bd",
    &[
      "init",
      "--prefix",
      "claritytest",
      "--non-interactive",
      "--skip-hooks",
      "--skip-agents",
      "--sandbox",
    ],
  )
  .await?;
  assert!(init_bd.status.success(), "{init_bd:?}");
  assert!(root.join(".beads/metadata.json").is_file());
  Ok(())
}

async fn list_tracker(root: &Path) -> Result<Vec<Value>> {
  let listed =
    isolated_tracker_json(root, "bd", &["list", "--all", "--json", "--sandbox"], 0).await?;
  Ok(serde_json::from_value(listed)?)
}

fn assert_created_receipt(
  db: &Workspace<'_>,
  sid: &str,
  row: &Value,
  receipt: &Value,
) -> Result<()> {
  let bd_id = field(row, "/id")?;
  let local_bead_id = field(receipt, "/data/local_bead_id")?;
  let expected = field(row, "/metadata/content_hash")?;
  assert!(bd_id.starts_with("claritytest-"));
  assert_eq!(receipt["data"]["created"], 1);
  assert_eq!(receipt["data"]["mappings"][0]["bd_id"], bd_id);
  assert_eq!(receipt["data"]["content_hash"], expected);
  assert_created_history(db, sid, bd_id, local_bead_id, expected)
}

fn assert_created_history(
  db: &Workspace<'_>,
  sid: &str,
  bd_id: &str,
  local_bead_id: &str,
  expected: &str,
) -> Result<()> {
  let log = db.events(sid)?;
  let created = log
    .iter()
    .find(|e| e.event_type == "BdBeadCreated")
    .context("creation event")?;
  let request = log
    .iter()
    .find(|e| e.event_type == "BdCreateRequested")
    .context("request event")?;
  let consent = log
    .iter()
    .rev()
    .find(|e| {
      e.seq < request.seq
        && e.event_type == "PrivacyConsentRecorded"
        && e.payload["consent_kind"] == "bd_privacy"
    })
    .context("last Beads consent before the create request")?;
  assert_eq!(consent.payload["granted"], true);
  assert!(consent.seq < request.seq && request.seq < created.seq);
  assert_eq!(
    request.payload["privacy_consent_event_id"],
    consent.event_id
  );
  assert_eq!(created.payload["request_event_id"], request.event_id);
  assert_eq!(created.payload["bd_id"], bd_id);
  assert_eq!(created.payload["local_bead_id"], local_bead_id);
  assert_eq!(created.payload["content_hash"], expected);
  let mapping = clarity_web::storage::FjallEventStore::open(db.0)?
    .read_bd_mapping(sid, local_bead_id)?
    .context("durable mapping")?;
  assert_eq!(mapping.bd_id, bd_id);
  assert_eq!(mapping.content_hash, expected);
  Ok(())
}

fn assert_bead_outcome(
  log: &[clarity_web::storage::EventEnvelope],
  summary: &clarity_web::storage::EventEnvelope,
  succeeded: &[&str],
  skipped: &[&str],
  failed: &[&str],
) -> Result<()> {
  let started = log
    .iter()
    .rev()
    .find(|event| event.seq < summary.seq && event.event_type == "BdEmitStarted")
    .context("start of the audited emission")?;
  assert_eq!(
    summary.payload,
    json!({
      "kind": "bd-terminal",
      "request_event_id": started.event_id,
      "created": succeeded.len(),
      "skipped": skipped.len(),
      "failed": failed.len(),
      "succeeded_local_bead_ids": succeeded,
      "skipped_local_bead_ids": skipped,
      "failed_local_bead_ids": failed,
      "pending_local_bead_ids": failed,
    })
  );
  Ok(())
}

async fn observe_bead_scan(root: &Path, key: &str) -> Result<Value> {
  let args = [
    "list",
    "--all",
    "--limit",
    "0",
    "--desc-contains",
    key,
    "--json",
  ];
  let observed = isolated_tracker_command(root, "bd", &args).await?;
  assert!(observed.status.success(), "{observed:?}");
  let inventory: Vec<Value> = serde_json::from_slice(&observed.stdout)?;
  assert_eq!(inventory.len(), 2);
  Ok(json!({
    "bd_command_args_hash": format!("sha256:{:x}", Sha256::digest(serde_json::to_vec(&args)?)),
    "response_hash": format!("sha256:{:x}", Sha256::digest(&observed.stdout)),
    "matching_issue_count": 1,
  }))
}

fn assert_reused_bead_audit(
  log: &[clarity_web::storage::EventEnvelope],
  key: &str,
  bd_id: &str,
  content_hash: &Value,
  scan_evidence: &Value,
) -> Result<()> {
  let skip_receipt = log
    .iter()
    .find(|e| e.event_type == "BdBeadSkippedExisting")
    .context("receipt for reusing the real issue")?;
  assert_eq!(skip_receipt.payload["bd_id"], bd_id);
  assert_eq!(&skip_receipt.payload["content_hash"], content_hash);
  assert_eq!(&skip_receipt.payload["scan_evidence"], scan_evidence);
  let completed: Vec<_> = log
    .iter()
    .filter(|e| e.event_type == "BdEmitCompleted")
    .collect();
  let [created_outcome, skipped_outcome] = completed.as_slice() else {
    anyhow::bail!("expected two completed emissions");
  };
  assert_bead_outcome(log, created_outcome, &[key], &[], &[])?;
  assert_bead_outcome(log, skipped_outcome, &[], &[key], &[])?;
  assert_eq!(
    skip_receipt.payload["request_event_id"],
    skipped_outcome.payload["request_event_id"]
  );
  assert_eq!(
    log
      .iter()
      .filter(|event| event.event_type == "BdCreateRequested")
      .count(),
    1
  );
  Ok(())
}

#[tokio::test]
#[ignore = "requires a locally installed Beads CLI"]
async fn emits_and_reconciles_real_beads_issue() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let root = temp.path();
  init_tracker(root).await?;
  let db_root = root.join("sessions");
  let db = Workspace(&db_root);
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?;
  fill(&db, sid).await?;
  assert_eq!(
    db.ok(&["spec", "compile", sid]).await?["state"],
    "SpecComplete"
  );

  let denied = isolated_tracker_json(root, CLI, &["--json", "beads", "emit", sid], 9).await?;
  assert_eq!(
    denied["error"]["error_code"],
    "RawExportRequiresExplicitConsent"
  );
  assert!(list_tracker(root).await?.is_empty());
  let emit = ["--json", "beads", "emit", sid, "--privacy-consent"];
  let receipt = isolated_tracker_json(root, CLI, &emit, 0).await?;
  let rows = list_tracker(root).await?;
  let [row] = rows.as_slice() else {
    anyhow::bail!("expected one issued task")
  };
  assert_created_receipt(&db, sid, row, &receipt)?;
  let bd_id = field(row, "/id")?;
  let key = field(&receipt, "/data/local_bead_id")?;

  let closed = isolated_tracker_command(
    root,
    "bd",
    &["close", bd_id, "--reason", "synthetic fixture", "--sandbox"],
  )
  .await?;
  assert!(closed.status.success(), "{closed:?}");
  let near_key = format!("Clarity-Bead-Key: {key}extra");
  isolated_tracker_json(
    root,
    "bd",
    &[
      "create",
      "Similar key",
      "--description",
      &near_key,
      "--json",
      "--sandbox",
    ],
    0,
  )
  .await?;
  let scan_evidence = observe_bead_scan(root, key).await?;
  let replayed = isolated_tracker_json(root, CLI, &emit, 0).await?;
  assert_eq!(replayed["data"]["created"], 0);
  assert_eq!(replayed["data"]["skipped"], 1);
  assert_eq!(replayed["data"]["skipped_mappings"][0]["bd_id"], bd_id);
  let before = list_tracker(root).await?;
  assert_eq!(before.len(), 2);
  assert!(before
    .iter()
    .any(|row| row["id"] == bd_id && row["status"] == "closed"));

  let exact_key = format!("Clarity-Bead-Key: {key}");
  isolated_tracker_json(
    root,
    "bd",
    &[
      "create",
      "Conflicting key",
      "--description",
      &exact_key,
      "--json",
      "--sandbox",
    ],
    0,
  )
  .await?;
  let duplicate = isolated_tracker_json(root, CLI, &emit, 10).await?;
  assert_eq!(duplicate["error"]["error_code"], "BdExistingIssueAmbiguous");
  assert_eq!(list_tracker(root).await?.len(), 3);
  assert_reused_bead_audit(
    &db.events(sid)?,
    key,
    bd_id,
    &receipt["data"]["content_hash"],
    &scan_evidence,
  )
}

#[cfg(unix)]
enum CreateFailure {
  BeforeWrite,
  AfterWrite,
}

#[cfg(unix)]
async fn fail_beads_create(root: &Path, failure: CreateFailure) -> Result<std::path::PathBuf> {
  use std::os::unix::fs::PermissionsExt;

  let bin = root.join("bin");
  tokio::fs::create_dir(&bin).await?;
  let shim = bin.join("bd");
  let action = match failure {
    CreateFailure::BeforeWrite => "",
    CreateFailure::AfterWrite => "  bd \"$@\" --sandbox >/dev/null\n",
  };
  let script = format!(
    r#"#!/bin/sh
set -eu
export PATH="${{PATH#*:}}"
if [ "$1" = create ]; then
  printf '%s\000' "$@" > observed-create.argv
{action}  exit 1
fi
exec bd "$@" --sandbox
"#,
  );
  tokio::fs::write(&shim, script).await?;
  tokio::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700)).await?;
  Ok(shim)
}

#[cfg(unix)]
async fn assert_create_warning(db: &Workspace<'_>, sid: &str, pending: bool) -> Result<()> {
  let status = db.ok(&["interview", "status", sid]).await?;
  assert_eq!(status["state"], "SpecComplete");
  assert_eq!(status["data"]["lock"]["held"], false);
  assert_eq!(
    array(&status, "/warnings")?.iter().any(|warning| {
      warning
        .as_str()
        .is_some_and(|w| w.starts_with("Beads creation is unconfirmed."))
    }),
    pending
  );
  Ok(())
}

#[cfg(unix)]
async fn update_tracker_issue(root: &Path, id: &str, flag: &str, value: &str) -> Result<()> {
  isolated_tracker_json(
    root,
    "bd",
    &["update", id, flag, value, "--json", "--sandbox"],
    0,
  )
  .await?;
  Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires a locally installed Beads CLI"]
async fn retries_uncreated_beads_issue_with_original_request() -> Result<()> {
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
  let shim = fail_beads_create(root, CreateFailure::BeforeWrite).await?;
  let partial = isolated_tracker_json(root, CLI, &emit, 10).await?;
  assert_eq!(partial["error"]["error_code"], "BdEmissionPartialFailure");
  assert!(list_tracker(root).await?.is_empty());
  assert_create_warning(&db, sid, true).await?;
  let before = db.events(sid)?;
  let pending = before
    .iter()
    .find(|event| event.event_type == "BdCreateRequested")
    .context("original create request")?;
  assert!(!before
    .iter()
    .any(|event| event.event_type == "BdBeadCreated"));
  let observed = tokio::fs::read(root.join("observed-create.argv")).await?;
  let argv = observed
    .strip_suffix(b"\0")
    .context("captured NUL-delimited Beads argv")?
    .split(|&byte| byte == 0)
    .map(std::str::from_utf8)
    .collect::<Result<Vec<_>, _>>()?;
  assert!(matches!(argv.as_slice(), ["create", .., "--json"]));
  let args_hash = format!("sha256:{:x}", Sha256::digest(serde_json::to_vec(&argv)?));
  let key = format!(
    "bd-create:{sid}:{}:{}",
    field(&pending.payload, "/local_bead_id")?,
    field(&pending.payload, "/content_hash")?
  );
  assert_eq!(pending.payload["bd_command_args_hash"], args_hash);
  assert_eq!(pending.payload["idempotency_key"], key);
  assert_eq!(pending.idempotency_key, key);
  tokio::fs::remove_file(shim).await?;

  let receipt = isolated_tracker_json(root, CLI, &emit, 0).await?;
  let issues = list_tracker(root).await?;
  let [issue] = issues.as_slice() else {
    anyhow::bail!("expected exactly one issue created on retry");
  };
  assert_created_receipt(&db, sid, issue, &receipt)?;
  assert_create_warning(&db, sid, false).await?;
  let log = db.events(sid)?;
  assert_eq!(
    log
      .iter()
      .filter(|event| event.event_type == "BdCreateRequested")
      .collect::<Vec<_>>(),
    [pending]
  );
  Ok(())
}

#[cfg(unix)]
fn seed_beads_request(db: &Workspace<'_>, sid: &str, draft: &Value) -> Result<String> {
  let local_bead_id = field(draft, "/data/local_bead_id")?;
  let content_hash = field(draft, "/data/content_hash")?;
  let key = format!("bd-create:{sid}:{local_bead_id}:{content_hash}");
  let store = clarity_web::storage::FjallEventStore::open(db.0)?;
  let mut consent = store.load_events(sid)?.pop().context("session head")?;
  consent.seq += 1;
  consent.event_id = uuid::Uuid::now_v7().to_string();
  consent.event_type = "PrivacyConsentRecorded".into();
  consent.payload = json!({"kind": "projection", "consent_kind": "bd_privacy", "granted": true});
  consent.idempotency_key = format!("bd:privacyconsentrecorded:{sid}:{}", consent.seq);
  consent.actor = "Bd".into();
  let request_event_id = uuid::Uuid::now_v7().to_string();
  let request = clarity_web::storage::EventEnvelope {
    seq: consent.seq + 1,
    event_id: request_event_id.clone(),
    event_type: "BdCreateRequested".into(),
    payload: json!({
      "kind": "bd-create-requested",
      "local_bead_id": local_bead_id,
      "canonical_task_id": "scenario",
      "content_hash": content_hash,
      "schema_hash": field(draft, "/data/schema_hash")?,
      "bd_command_args_hash": format!("sha256:{:x}", Sha256::digest(b"previous command arguments")),
      "idempotency_key": key,
      "privacy_consent_event_id": consent.event_id,
      "redaction_policy_version": clarity_web::redaction::REDACTION_POLICY_VERSION,
    }),
    idempotency_key: key,
    ..consent.clone()
  };
  store.append_batch_sync_all(&[consent, request])?;
  Ok(request_event_id)
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires a locally installed Beads CLI"]
async fn refuses_to_retry_beads_create_with_different_arguments() -> Result<()> {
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
  let draft = db.ok(&["beads", "generate", sid]).await?;
  let request = seed_beads_request(&db, sid, &draft)?;
  fail_beads_create(root, CreateFailure::BeforeWrite).await?;

  let emit = ["--json", "beads", "emit", sid, "--privacy-consent"];
  let blocked = isolated_tracker_json(root, CLI, &emit, 7).await?;
  assert_eq!(blocked["error"]["error_code"], "IdempotencyKeyCollision");
  assert!(!root.join("observed-create.argv").exists());
  assert!(list_tracker(root).await?.is_empty());
  assert_create_warning(&db, sid, true).await?;
  let log = db.events(sid)?;
  let pending: Vec<_> = log
    .iter()
    .filter(|event| event.event_type == "BdCreateRequested")
    .map(|event| event.event_id.as_str())
    .collect();
  assert_eq!(pending, [request.as_str()]);
  Ok(())
}

#[cfg(unix)]
fn assert_recovered_bead_audit(
  log: &[clarity_web::storage::EventEnvelope],
  skipped_receipts: usize,
) -> Result<()> {
  let recovered = log
    .iter()
    .find(|e| e.event_type == "BdBeadCreated")
    .context("recovered creation receipt")?;
  assert_eq!(
    recovered.payload["scan_evidence"]["matching_issue_count"],
    1
  );
  for (event_type, count) in [
    ("BdCreateRequested", 1),
    ("BdBeadCreated", 1),
    ("BdBeadSkippedExisting", skipped_receipts),
  ] {
    assert_eq!(
      log.iter().filter(|e| e.event_type == event_type).count(),
      count
    );
  }
  Ok(())
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires a locally installed Beads CLI"]
async fn reconciles_committed_beads_issue_after_lost_create_reply() -> Result<()> {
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
  assert_create_warning(&db, sid, false).await?;
  let emit = ["--json", "beads", "emit", sid, "--privacy-consent"];
  let shim = fail_beads_create(root, CreateFailure::AfterWrite).await?;
  let partial = isolated_tracker_json(root, CLI, &emit, 10).await?;
  assert_eq!(partial["error"]["error_code"], "BdEmissionPartialFailure");
  tokio::fs::remove_file(shim).await?;
  let issues = list_tracker(root).await?;
  let [issue] = issues.as_slice() else {
    anyhow::bail!("expected a real issue despite the lost create reply")
  };
  let bd_id = field(issue, "/id")?;
  let key = field(issue, "/metadata/local_bead_id")?;
  let hash = field(issue, "/metadata/content_hash")?;
  let before_retry = db.events(sid)?;
  let partial = before_retry
    .iter()
    .find(|e| e.event_type == "BdEmitPartial")
    .context("unconfirmed create must record a partial outcome")?;
  assert_bead_outcome(&before_retry, partial, &[], &[], &[key])?;
  assert!(!before_retry.iter().any(|e| e.event_type == "BdBeadCreated"));
  assert_create_warning(&db, sid, true).await?;
  assert_eq!(db.events(sid)?, before_retry);

  let mut metadata = issue["metadata"].clone();
  metadata["content_hash"] = json!(format!("sha256:{}", "0".repeat(64)));
  let (header, body) = field(issue, "/description")?
    .split_once('\n')
    .context("issued description with a key and task body")?;
  let mut bead: Value = serde_json::from_str(body)?;
  let equivalent = format!("{header}\n\n{bead}");
  bead["title"] = json!("Scenario: Edited directly in Beads");
  let edited = format!("{header}\n\n{bead}");
  for (flag, changed, restore) in [
    (
      "--metadata",
      metadata.to_string().as_str(),
      issue["metadata"].to_string().as_str(),
    ),
    ("--description", edited.as_str(), equivalent.as_str()),
  ] {
    update_tracker_issue(root, bd_id, flag, changed).await?;
    let before = list_tracker(root).await?;
    assert_eq!(before.len(), 1);
    if flag == "--description" {
      assert_eq!(before[0]["description"], edited);
      assert_eq!(before[0]["metadata"], issue["metadata"]);
    }
    let collision = isolated_tracker_json(root, CLI, &emit, 10).await?;
    assert_eq!(collision["error"]["error_code"], "BdKeyCollision");
    assert_create_warning(&db, sid, true).await?;
    assert!(clarity_web::storage::FjallEventStore::open(&store)?
      .read_bd_mapping(sid, key)?
      .is_none());
    assert_eq!(list_tracker(root).await?, before);
    update_tracker_issue(root, bd_id, flag, restore).await?;
  }

  for skipped_receipts in 0..=1 {
    let retry = isolated_tracker_json(root, CLI, &emit, 0).await?;
    assert_eq!(retry["data"]["created"], 0);
    assert_eq!(retry["data"]["skipped"], 1);
    assert_eq!(retry["data"]["skipped_mappings"][0]["bd_id"], bd_id);
    assert_created_history(&db, sid, bd_id, key, hash)?;
    assert_create_warning(&db, sid, false).await?;
    assert_recovered_bead_audit(&db.events(sid)?, skipped_receipts)?;
  }
  let final_issues = list_tracker(root).await?;
  let [final_issue] = final_issues.as_slice() else {
    anyhow::bail!("retry created a duplicate task")
  };
  assert_eq!(final_issue["description"], equivalent);
  for field in ["id", "metadata"] {
    assert_eq!(final_issue[field], issue[field]);
  }
  Ok(())
}

/// §8A.3 / §14A.4 reviewer-repair happy path across process boundaries: a freeform
/// VORP answer fails the VORP gate closed, `spec compile` routes to repair
/// questioning with the bound VORP Justification prompt, a stale answer at the
/// prior head is rejected without consuming a repair slot, the strong VORP repair
/// answer commits with the durable contract fields, and a re-compile drives the
/// effective repair to `SpecComplete` citing the repair answer as gate evidence.
#[tokio::test]
async fn repair_vorp_justification_reaches_spec_complete() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?.to_owned();
  fill_with(&db, &sid, WEAK_VORP).await?;

  // The unscored VORP fails closed: PME fails on the missing scored section and
  // the session is not release-ready.
  let draft_report = db.ok(&["gates", "run", &sid, "--draft"]).await?;
  assert_eq!(draft_report["data"]["release_ready"], false);
  assert_eq!(gate(&draft_report, "pme")?["passed"], false);

  // First compile routes to repair questioning on the failed VORP gate.
  let repair = db.ok(&["spec", "compile", &sid]).await?;
  assert_eq!(repair["state"], "RepairQuestioning");
  let rqr_seq = repair["last_seq"]
    .as_u64()
    .context("repair compile must expose the RepairQuestionsRequested head seq")?;
  // A compile that routes to repair must not charge the repair budget by itself.
  assert_eq!(
    repair["data"]["repair_question_counts"]["answered"],
    json!(0)
  );

  // The repair prompt is the bound VORP Justification question, not a generic
  // gate-repair string.
  let resumed = db.ok(&["interview", "resume", &sid]).await?;
  assert_eq!(resumed["state"], "RepairQuestioning");
  assert_eq!(resumed["last_seq"], json!(rqr_seq));
  let prompt = field(&resumed, "/data/question")?;
  assert!(
    prompt.starts_with("Repair VORP Justification:"),
    "repair prompt must name the VORP Justification question: {prompt}"
  );
  assert!(
    prompt.contains("valuable, obvious, real and possible"),
    "repair prompt must carry the bound VORP question text: {prompt}"
  );

  // Non-interactive draft save generates bead artifacts but must leave the
  // pending question answerable after reopening the database.
  let dir = tmp.path().join("repair draft");
  db.plan(
    &[
      "--resume",
      &sid,
      "--draft-only",
      "--output",
      dir.to_str().context("draft path")?,
    ],
    "",
  )
  .await?;
  let report = saved(&dir, "assessment.json").await?;
  assert_eq!(report["state"], "RepairQuestioning");
  assert_eq!(report["last_seq"], rqr_seq);
  assert_eq!(gate(&report, "pme")?["passed"], false);
  let original_review = db.review(&dir, 4).await?;
  let listed = db.ok(&["sessions", "list"]).await?;
  assert_eq!(listed["data"]["sessions"][0]["session_id"], sid);
  assert_eq!(listed["data"]["sessions"][0]["state"], "RepairQuestioning");

  // A poll or recompile without new evidence must not replace the prompt or
  // consume a slot. A user may have already started writing the answer.
  let recomp = db.ok(&["spec", "compile", &sid]).await?;
  assert_eq!(recomp["state"], "RepairQuestioning");
  assert_eq!(
    recomp["data"]["repair_question_counts"]["answered"],
    json!(0),
    "a compile without an answer must consume no repair slot"
  );
  let resumed2 = db.ok(&["interview", "resume", &sid]).await?;
  let head = resumed2["last_seq"]
    .as_u64()
    .context("resume must expose the current repair head")?;
  assert_eq!(
    head, rqr_seq,
    "re-compile must preserve the pending repair head"
  );
  assert_eq!(resumed2["data"]["question"], resumed["data"]["question"]);

  // A stale answer at the previous normal-question head is rejected without
  // consuming a repair slot.
  let stale = db
    .answer(
      &sid,
      draft_report["last_seq"].as_u64().context("normal head")?,
      VORP_ANSWER,
      3,
    )
    .await?;
  assert_eq!(field(&stale, "/error/error_code")?, "StaleQuestion");
  let after_stale = db.ok(&["interview", "status", &sid]).await?;
  assert_eq!(
    after_stale["data"]["repair_question_counts"]["answered"],
    json!(0)
  );

  // Answer the current repair head with strong VORP evidence. The session stays
  // in repair questioning until a compile routes it onward.
  let answered = db.answer(&sid, head, VORP_ANSWER, 0).await?;
  assert_eq!(answered["state"], "RepairQuestioning");
  let post_answer = db.ok(&["interview", "status", &sid]).await?;
  assert_eq!(
    post_answer["data"]["question_counts"],
    json!({"answered": 17, "total": 17}),
    "the normal question bank count must stay 17 after a repair answer"
  );
  assert_eq!(
    post_answer["data"]["repair_question_counts"],
    json!({"answered": 1, "total": 30})
  );
  assert!(
    post_answer["data"]["question"].is_null(),
    "no further prompt is pending after the repair answer"
  );

  let complete = compile_repair_and_check_projection(&db, &sid, &post_answer).await?;
  assert_vorp_repair_evidence(tmp.path(), &sid, &complete)?;
  verify_repaired_draft(&db, &sid, &dir, &original_review).await
}

async fn verify_repaired_draft(
  db: &Workspace<'_>,
  sid: &str,
  original: &Path,
  original_review: &Value,
) -> Result<()> {
  let repaired = db.0.join("repaired draft");
  let output = repaired.to_str().context("repaired draft path")?;
  db.plan(&["--resume", sid, "--draft-only", "--output", output], "")
    .await?;
  let review = db.review(&repaired, 4).await?;
  assert_eq!(review["session_id"], sid);
  for key in ["bundle_hash", "event_prefix_hash"] {
    assert_ne!(review[key], original_review[key]);
  }
  let status = db.ok(&["interview", "status", sid]).await?;
  let projection = Path::new(field(&status, "/data/projection_status/path")?);
  tokio::fs::remove_file(projection).await?;
  let missing = db.ok(&["interview", "status", sid]).await?;
  assert_eq!(
    missing["data"]["projection_status"]["status"],
    "out_of_sync"
  );
  assert!(
    field(&missing, "/data/projection_status/rebuild_command")?.ends_with("--rebuild-projection")
  );
  assert_eq!(db.review(&repaired, 4).await?, review);
  assert_eq!(
    db.review(original, 5).await?,
    json!({"error":"ArtifactMismatch","release_ready":false})
  );
  Ok(())
}

async fn compile_repair_and_check_projection(
  db: &Workspace<'_>,
  sid: &str,
  post_answer: &Value,
) -> Result<Value> {
  let projection = Path::new(field(post_answer, "/data/projection_status/path")?);
  tokio::fs::remove_file(projection).await?;
  tokio::fs::create_dir(projection).await?;
  let complete = db.ok(&["spec", "compile", sid]).await?;
  assert_eq!(complete["state"], "SpecComplete");
  assert_eq!(
    complete["data"]["projection_status"]["status"],
    "out_of_sync"
  );
  assert!(tokio::fs::metadata(projection).await?.is_dir());
  tokio::fs::remove_dir(projection).await?;
  let rebuilt = db
    .ok(&["interview", "resume", sid, "--rebuild-projection"])
    .await?;
  assert_eq!(rebuilt["state"], "SpecComplete");
  assert_eq!(rebuilt["data"]["projection_status"]["status"], "written");

  let export = db.ok(&["interview", "export", sid]).await?;
  let path = Path::new(field(&export, "/data/export_path")?);
  let lines = tokio::fs::read_to_string(path).await?;
  assert!(
    !lines.contains(WEAK_VORP),
    "sanitized export must not carry the raw weak VORP trigger text"
  );
  assert!(
    !lines.contains("Survey research with 40 developers"),
    "sanitized export must not carry the raw strong VORP repair text"
  );
  assert!(!lines.contains("\"payload\""));
  Ok(complete)
}

fn assert_vorp_repair_evidence(root: &Path, sid: &str, complete: &Value) -> Result<()> {
  let store = clarity_web::storage::fjall_event_store::FjallEventStore::open(root)?;
  let events = store.load_events(sid)?;
  let repair_answer = events
    .iter()
    .find(|e| {
      e.event_type == "UserAnswerRecorded"
        && e.payload.get("question_kind").and_then(Value::as_str) == Some("reviewer-repair")
    })
    .context("committed log must carry the reviewer-repair answer")?;
  assert_eq!(
    repair_answer.payload["question_id"],
    json!("vorp-justification")
  );
  assert_eq!(
    repair_answer.payload["question_kind"],
    json!("reviewer-repair")
  );
  assert_eq!(
    repair_answer.payload["section"],
    json!("VORP Justification")
  );
  let bound_request_id = repair_answer
    .payload
    .get("source_event_id")
    .and_then(Value::as_str)
    .context("repair answer must carry its source repair-request event id")?;
  let rqr = events
    .iter()
    .find(|e| e.event_type == "RepairQuestionsRequested" && e.event_id == bound_request_id)
    .context("repair answer source_event_id must resolve to a committed request")?;
  assert!(
    repair_answer.seq > rqr.seq,
    "the repair answer must commit after the request it answers"
  );

  let vorp_gate = spec_gate(complete, "vorp")?;
  assert_eq!(vorp_gate["passed"], true);
  let ids = evidence(vorp_gate)?;
  assert!(
    ids.contains(&repair_answer.event_id.as_str()),
    "VORP gate evidence must cite the repair answer event: {ids:?}"
  );
  Ok(())
}

/// §6A.2 exit 12 / §14A.4 repair-budget exhaustion across process boundaries:
/// thirty committed reviewer-repair answers deplete the cap, so the next compile
/// transitions to the terminal `InterviewExhausted` state and fails with exit 12
/// whose `last_seq` is the durable terminal event. The exhausted session stays
/// inspectable with no further prompt and the normal bank count unchanged.
#[tokio::test]
async fn repair_budget_exhaustion_is_terminal() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let db = Workspace(tmp.path());
  let start = db
    .ok(&["interview", "start", "--profile", "rust-cli"])
    .await?;
  let sid = field(&start, "/session_id")?.to_owned();
  // Every repair round answers the same freeform VORP, so the gate keeps failing
  // closed and each compile re-routes to repair questioning until the cap hits.
  fill_with(&db, &sid, WEAK_VORP).await?;
  let first = db.ok(&["spec", "compile", &sid]).await?;
  assert_eq!(first["state"], "RepairQuestioning");

  for round in 1..=30 {
    let resumed = db.ok(&["interview", "resume", &sid]).await?;
    assert_eq!(resumed["state"], "RepairQuestioning");
    let head = resumed["last_seq"]
      .as_u64()
      .context("repair round must expose the active RepairQuestionsRequested head")?;
    db.answer(&sid, head, WEAK_VORP, 0).await?;
    if round < 30 {
      let next = db.ok(&["spec", "compile", &sid]).await?;
      assert_eq!(
        next["state"], "RepairQuestioning",
        "round {round} must still route to repair while budget remains"
      );
    }
  }

  // The thirty-first compile finds the budget depleted and reaches the terminal
  // exhausted state, failing closed with exit 12.
  let exhausted = db.run(&["spec", "compile", &sid], "", 12).await?;
  assert_eq!(
    field(&exhausted, "/error/error_code")?,
    "InterviewExhausted"
  );
  // §6A.2 failure envelope carries `last_seq` at the top level (main.rs
  // failure_envelope), not inside the `error` object.
  let exhausted_seq = exhausted["last_seq"]
    .as_u64()
    .context("InterviewExhausted failure must expose the terminal head seq")?;
  assert_eq!(db.run(&["spec", "compile", &sid], "", 12).await?, exhausted);
  let rejected = db.answer(&sid, exhausted_seq, WEAK_VORP, 3).await?;
  assert_eq!(
    field(&rejected, "/error/error_code")?,
    "CommandNotAllowedInState"
  );
  let resumed = db.ok(&["interview", "resume", &sid]).await?;
  assert_eq!(resumed["state"], "InterviewExhausted");
  assert!(resumed["data"]["question"].is_null());
  let export = db.ok(&["interview", "export", &sid]).await?;
  let path = Path::new(field(&export, "/data/export_path")?);
  let evidence = tokio::fs::read_to_string(path).await?;
  assert!(evidence.contains("\"event_type\":\"InterviewExhausted\""));
  assert!(!evidence.contains(WEAK_VORP));

  // The exhausted session stays inspectable: terminal state, no further prompt,
  // normal bank count untouched, repair budget fully charged. Run every CLI read
  // before opening a store handle so the exclusive flock is not held.
  let status = db.ok(&["interview", "status", &sid]).await?;
  assert_eq!(status["state"], "InterviewExhausted");
  assert_eq!(status["last_seq"], json!(exhausted_seq));
  assert!(
    status["data"]["question"].is_null(),
    "an exhausted session must surface no pending prompt"
  );
  assert_eq!(
    status["data"]["question_counts"],
    json!({"answered": 17, "total": 17})
  );
  assert_eq!(
    status["data"]["repair_question_counts"],
    json!({"answered": 30, "total": 30})
  );

  // The failure head is the durable terminal event, not a stale answer.
  let store = clarity_web::storage::fjall_event_store::FjallEventStore::open(tmp.path())?;
  let events = store.load_events(&sid)?;
  let terminal = events
    .iter()
    .find(|e| e.event_type == "InterviewExhausted")
    .context("committed log must carry the terminal InterviewExhausted event")?;
  assert_eq!(terminal.seq, exhausted_seq);
  let repair_answers = events
    .iter()
    .filter(|e| {
      e.event_type == "UserAnswerRecorded"
        && e.payload.get("question_kind").and_then(Value::as_str) == Some("reviewer-repair")
    })
    .count();
  assert_eq!(
    repair_answers, 30,
    "the loop must commit exactly 30 repair answers"
  );
  Ok(())
}

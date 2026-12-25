//! Cross-process acceptance tests for translating requirements into an enhanced task.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

const CLI: &str = env!("CARGO_BIN_EXE_clarity-web");
const SCHEMA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../schemas/enhanced-bead.cue");

async fn run(root: &Path, args: &[&str], input: &str) -> Result<Value> {
  let mut child = Command::new(CLI)
    .env("CLARITY_FJALL_ROOT", root.join("db"))
    .arg("--json")
    .args(args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()?;
  child
    .stdin
    .take()
    .context("missing CLI stdin")?
    .write_all(input.as_bytes())
    .await?;
  let output = timeout(Duration::from_secs(15), child.wait_with_output()).await??;
  assert!(
    output.status.success(),
    "{args:?}: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  Ok(serde_json::from_slice(&output.stdout)?)
}

async fn vet(root: &Path, bead: &Value, definition: &str, valid: bool) -> Result<()> {
  let path = root.join("bead.json");
  tokio::fs::write(&path, serde_json::to_vec(bead)?).await?;
  let output = timeout(
    Duration::from_secs(15),
    Command::new("cue")
      .args(["vet", SCHEMA])
      .arg(path)
      .args(["-d", definition, "-c"])
      .kill_on_drop(true)
      .output(),
  )
  .await??;
  assert_eq!(
    output.status.success(),
    valid,
    "{definition}: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  Ok(())
}

async fn draft(root: &Path) -> Result<Value> {
  let session = run(root, &["interview", "start", "--profile", "rust-cli"], "").await?;
  let sid = session["session_id"]
    .as_str()
    .context("missing session ID")?;
  let mut head = session["last_seq"]
    .as_u64()
    .context("first prompt sequence")?;
  for seq in 1..=17 {
    let answer = match seq {
      5 => "Users are lazy and abandon the CLI after 2 failed runs because there is no clear error message.",
      9 => "The user starts a terminal.",
      13 => "Disk full. Retry after freeing space.",
      15 => "The service shall require authentication for every request.",
      16 => "When saving finishes, but only after sync, the CLI shall report success.",
      17 => {
        "If a version is stale, even during retries, the worker shall not overwrite the answer."
      }
      _ => "Plan a persistent task tracker.",
    };
    let accepted = run(
      root,
      &[
        "interview",
        "answer",
        sid,
        "--expected-seq",
        &head.to_string(),
      ],
      &format!("{answer}\n"),
    )
    .await?;
    head = accepted["last_seq"]
      .as_u64()
      .context("next prompt sequence")?;
  }
  let generated = run(root, &["beads", "generate", sid], "").await?;
  generated
    .pointer("/data/beads/0")
    .cloned()
    .context("missing task")
}

fn set_fixtures(bead: &mut Value, paths: &str, fixture: &str) -> Result<()> {
  let tests = bead
    .pointer_mut(&format!("/acceptance_tests/{paths}"))
    .and_then(Value::as_array_mut)
    .context("missing acceptance tests")?;
  assert!(!tests.is_empty());
  for test in tests {
    test["real_input"] = json!(fixture);
  }
  Ok(())
}

#[tokio::test]
async fn preserve_conditions_and_defer_unknown_fixtures_and_access() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let root = tmp.path();
  let mut bead = draft(root).await?;
  let ears = &bead["ears_requirements"];
  let event = &ears["event_driven"][0];
  let unwanted = &ears["unwanted"][0];
  assert_eq!(
    event["trigger"],
    "WHEN saving finishes, but only after sync"
  );
  assert_eq!(event["actor"], "the CLI");
  assert_eq!(
    unwanted["condition"],
    "IF a version is stale, even during retries"
  );
  assert_eq!(unwanted["actor"], "the worker");
  assert_eq!(ears["ubiquitous_actors"], json!(["The service"]));
  let tests = &bead["acceptance_tests"];
  // The primary scenario and the event requirement are separate tests.
  assert_eq!(
    tests["happy_paths"][0]["when"],
    "The user starts a terminal."
  );
  assert_eq!(tests["happy_paths"][1]["when"], event["trigger"]);
  let error = &tests["error_paths"][0];
  assert_eq!(error["when"], unwanted["condition"]);
  assert_eq!(error.get("real_input"), Some(&Value::Null));
  assert!(error.get("expected_error").is_none());
  // MASTER_DOC §25.7: the edge case is its own test, not a stated requirement.
  assert!(tests["edge_cases"].to_string().contains("Disk full"));
  for paths in ["happy_paths", "error_paths"] {
    assert!(!tests[paths].to_string().contains("Disk full"));
  }
  for section in ["e2e_tests", "ears_requirements", "inversions"] {
    assert!(!bead[section].to_string().contains("Disk full"));
  }
  assert!(bead["research_requirements"]
    .to_string()
    .contains("Disk full"));
  assert_eq!(
    bead.pointer("/contracts/preconditions/auth_required"),
    Some(&Value::Null)
  );
  vet(root, &bead, "#ClarityEnhancedBead", true).await?;
  vet(root, &bead, "#ValidBead", false).await?;
  bead["clarifications"]["clarification_status"] = json!("RESOLVED");
  vet(root, &bead, "#ClarityEnhancedBead", false).await?;
  for paths in ["happy_paths", "error_paths"] {
    set_fixtures(&mut bead, paths, "confirmed fixture")?;
  }
  vet(root, &bead, "#ClarityEnhancedBead", false).await?;
  bead["contracts"]["preconditions"]["auth_required"] = json!(true);
  vet(root, &bead, "#ValidBead", false).await?;
  vet(root, &bead, "#ClarityEnhancedBead", false).await?;
  bead["clarifications"]["open_clarifications"] = json!([]);
  vet(root, &bead, "#ClarityEnhancedBead", true).await?;
  vet(root, &bead, "#ValidBead", true).await
}

#[tokio::test]
async fn each_ears_list_is_required_independently() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let base = draft(tmp.path()).await?;
  for mask in 0..8 {
    let mut bead = base.clone();
    for (bit, key) in [(1, "ubiquitous"), (2, "event_driven"), (4, "unwanted")] {
      if mask & bit != 0 {
        bead["ears_requirements"][key] = json!([]);
      }
    }
    vet(tmp.path(), &bead, "#ClarityEnhancedBead", mask == 0).await?;
  }
  Ok(())
}

#[tokio::test]
async fn resolved_fixtures_are_nonblank() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let mut bead = draft(tmp.path()).await?;
  bead["contracts"]["preconditions"]["auth_required"] = json!(true);
  bead["clarifications"]["clarification_status"] = json!("RESOLVED");
  bead["clarifications"]["open_clarifications"] = json!([]);
  for key in ["happy_paths", "error_paths"] {
    set_fixtures(&mut bead, key, "fixture")?;
  }
  vet(tmp.path(), &bead, "#ValidBead", true).await?;
  for key in ["happy_paths", "error_paths"] {
    for blank in ["", " \t\n", "\u{a0}"] {
      let mut invalid_fixture = bead.clone();
      invalid_fixture["acceptance_tests"][key][0]["real_input"] = json!(blank);
      vet(tmp.path(), &invalid_fixture, "#ValidBead", false).await?;
    }
  }
  Ok(())
}

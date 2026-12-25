//! §6A.1/§6A.3: every `--json` failure is a complete, truthful envelope.
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
  collections::BTreeSet,
  io::Write,
  path::Path,
  process::{Command, Output, Stdio},
};

const CLI: &str = env!("CARGO_BIN_EXE_clarity-web");

fn run(root: &Path, args: &[&str], input: &str) -> Result<Output> {
  let mut child = Command::new(CLI)
    .args(args)
    .env("CLARITY_FJALL_ROOT", root)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;
  child
    .stdin
    .take()
    .context("missing child stdin")?
    .write_all(input.as_bytes())?;
  Ok(child.wait_with_output()?)
}

fn ok(root: &Path, args: &[&str], input: &str) -> Result<Value> {
  let out = run(root, args, input)?;
  assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
  Ok(serde_json::from_slice(&out.stdout)?)
}

fn fail(root: &Path, args: &[&str], code: i32) -> Result<Value> {
  let out = run(root, args, "")?;
  assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
  assert!(out.stdout.is_empty(), "failures belong on stderr: {out:?}");
  serde_json::from_slice(&out.stderr).with_context(|| format!("{args:?}: {out:?}"))
}

fn start(root: &Path) -> Result<(String, u64)> {
  let out = ok(
    root,
    &["--json", "interview", "start", "--profile", "rust-cli"],
    "",
  )?;
  Ok((
    out["session_id"].as_str().context("session id")?.to_owned(),
    out["last_seq"].as_u64().context("sequence")?,
  ))
}

#[test]
fn incomplete_session_failures_report_checkpoint_and_next_command() -> Result<()> {
  let root = tempfile::tempdir()?;
  let (sid, seq) = start(root.path())?;
  for args in [
    &["gates", "run", &sid][..],
    &["gates", "run", &sid, "--draft"],
    &["spec", "compile", &sid],
    &["beads", "generate", &sid],
    &["beads", "emit", &sid, "--privacy-consent"],
  ] {
    let error = fail(root.path(), &[&["--json"], args].concat(), 4)?;
    assert_eq!(error["error"]["error_code"], "GateScoreBelowThreshold");
    assert_eq!(error["state"], "Interviewing", "{args:?}");
    assert_eq!(error["last_seq"], seq, "{args:?}");
    let remediation = error["error"]["remediation"]
      .as_str()
      .context("remediation")?;
    assert!(
      remediation.contains(&format!("clarity interview resume {sid}")),
      "{args:?}: {remediation}"
    );
  }
  Ok(())
}

#[test]
fn aborted_session_failures_report_the_aborted_state() -> Result<()> {
  let root = tempfile::tempdir()?;
  let (sid, _) = start(root.path())?;
  ok(root.path(), &["--json", "interview", "abort", &sid], "")?;
  for args in [
    &["gates", "run", &sid, "--draft"][..],
    &["spec", "compile", &sid],
    &["beads", "generate", &sid],
  ] {
    let error = fail(root.path(), &[&["--json"], args].concat(), 3)?;
    assert_eq!(error["error"]["error_code"], "CommandNotAllowedInState");
    assert_eq!(error["state"], "Aborted", "{args:?}");
    assert!(error["last_seq"].as_u64().is_some_and(|seq| seq > 0));
  }
  Ok(())
}

#[test]
fn gate_evidence_cites_only_committed_events() -> Result<()> {
  let root = tempfile::tempdir()?;
  let (sid, mut seq) = start(root.path())?;
  for answer in ["A CLI project", "Second answer", "Third answer"] {
    let text = format!("{answer}\n");
    let expected = seq.to_string();
    let args = [
      "--json",
      "interview",
      "answer",
      &sid,
      "--expected-seq",
      &expected,
    ];
    seq = ok(root.path(), &args, &text)?["last_seq"]
      .as_u64()
      .context("sequence")?;
  }
  let status = ok(root.path(), &["--json", "interview", "status", &sid], "")?;
  let known: BTreeSet<String> = clarity_web::storage::FjallEventStore::open(root.path())?
    .load_events(&sid)?
    .into_iter()
    .map(|event| event.event_id)
    .collect();
  for gate in status["data"]["gates"].as_array().context("gates")? {
    for id in gate["evidence_event_ids"].as_array().context("evidence")? {
      assert!(
        id.as_str().is_some_and(|id| known.contains(id)),
        "{} cites {id}, which is not a committed event",
        gate["gate_id"]
      );
    }
  }
  let sections = &status["data"]["pme_evidence"]["invalid_sections"];
  assert!(sections.as_array().is_some_and(|names| !names.is_empty()));
  Ok(())
}

#[test]
fn json_usage_errors_use_the_envelope() -> Result<()> {
  let root = tempfile::tempdir()?;
  for args in [
    &["--json", "bogus"][..],
    &["--json", "interview", "start", "--profile", "nope"],
    &["interview", "answer", "--json"],
    &["--json", "sessions", "list", "--limit", "many"],
  ] {
    let error = fail(root.path(), args, 2)?;
    assert_eq!(error["ok"], false, "{args:?}");
    assert_eq!(error["error"]["error_code"], "UsageError", "{args:?}");
    assert!(error["error"]["remediation"].is_string(), "{args:?}");
    assert!(error["session_id"].is_null(), "{args:?}");
  }
  // A literal after `--` is a value, not a request for JSON.
  let plain = run(
    root.path(),
    &["interview", "status", "--", "a", "--json"],
    "",
  )?;
  assert_eq!(plain.status.code(), Some(2));
  assert!(serde_json::from_slice::<Value>(&plain.stderr).is_err());
  Ok(())
}

#[test]
fn help_describes_every_command() -> Result<()> {
  let root = tempfile::tempdir()?;
  for args in [
    &["--help"][..],
    &["interview", "--help"],
    &["gates", "--help"],
    &["spec", "--help"],
    &["beads", "--help"],
    &["sessions", "--help"],
    &["--json", "--help"],
  ] {
    let out = run(root.path(), args, "")?;
    assert_eq!(out.status.code(), Some(0), "{args:?}");
    let text = String::from_utf8(out.stdout)?;
    let commands = text
      .split_once("Commands:\n")
      .and_then(|(_, rest)| rest.split_once("\n\n"))
      .map(|(list, _)| list)
      .context("command list")?;
    for line in commands.lines() {
      assert!(
        line.split_whitespace().count() > 1,
        "{args:?} lists an undescribed command: {line:?}"
      );
    }
  }
  Ok(())
}

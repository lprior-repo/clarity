use super::{private_output, Failure, Runner};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use serde_json::Value;
use std::fmt::Write as _;
use std::{
  fs::{self, File},
  io::Write,
  os::unix::fs::DirBuilderExt,
  path::Path,
};
use tokio::process::Command;

const SCHEMAS: [(&str, &str, &str); 3] = [
  (
    "kirk",
    include_str!("../../../../schemas/kirk.cue"),
    "#KirkContract16",
  ),
  (
    "spec",
    include_str!("../../../../schemas/clarity-spec.cue"),
    "#ClaritySpec",
  ),
  (
    "bead",
    include_str!("../../../../schemas/enhanced-bead.cue"),
    "#ClarityEnhancedBead",
  ),
];

/// Retain the ASCII escaped form of historical drafts to preserve review hashes.
pub fn encode(value: &Value) -> Result<String, Failure> {
  let pretty = serde_json::to_string_pretty(value)?;
  let mut result = String::with_capacity(pretty.len());
  for unit in pretty.encode_utf16() {
    if unit < 127 {
      result.push(char::from(
        u8::try_from(unit).map_err(|_| Failure::Message("Invalid character"))?,
      ));
    } else {
      write!(result, "\\u{unit:04x}").map_err(|_| Failure::Message("Could not encode draft"))?;
    }
  }
  result.push('\n');
  Ok(result)
}

fn write(path: &Path, value: &Value) -> Result<(), Failure> {
  let mut f = private_output::file_options().create_new(true).open(path)?;
  f.write_all(encode(value)?.as_bytes())?;
  Ok(f.sync_all()?)
}

fn publish(
  stage: &Path,
  to: &Path,
  ready: impl FnOnce() -> Result<(), Failure>,
  sync_parent: impl FnOnce(&File) -> std::io::Result<()>,
) -> Result<(), Failure> {
  let parent = to
    .parent()
    .filter(|path| !path.as_os_str().is_empty())
    .unwrap_or_else(|| Path::new("."));
  let directory = File::open(parent)?;
  let name = to
    .file_name()
    .ok_or(Failure::Message("Choose a directory path."))?;
  File::open(stage)?.sync_all()?;
  ready()?;
  renameat_with(CWD, stage, &directory, name, RenameFlags::NOREPLACE).map_err(|error| {
    if error == rustix::io::Errno::EXIST {
      Failure::DraftOutputExists
    } else {
      std::io::Error::from(error).into()
    }
  })?;
  sync_parent(&directory).map_err(|source| Failure::DraftOutcomeUnknown {
    path: to.to_path_buf(),
    source,
  })
}

fn cue_unavailable() -> Failure {
  eprintln!("Cannot run CUE validation. Install CUE on PATH or use the offline kit, then retry.");
  Failure::Child(7)
}

pub fn check_cue(cli: &Runner) -> Result<(), Failure> {
  let result = cli.execute(Command::new("cue").arg("version"), None);
  cli.checkpoint()?;
  match result {
    Ok(result) if result.status.success() => Ok(()),
    _ => Err(cue_unavailable()),
  }
}

fn save_files(
  cli: &Runner,
  dir: &Path,
  artifacts: [&Value; 3],
  report: &Value,
) -> Result<(), Failure> {
  let parent = dir
    .parent()
    .ok_or(Failure::Message("Choose a directory path."))?;
  let tmp = private_output::tempdir_builder().tempdir_in(parent)?;
  let stage = tmp.path().join("bundle");
  fs::DirBuilder::new().mode(0o700).create(&stage)?;
  for ((name, schema, definition), value) in SCHEMAS.into_iter().zip(artifacts) {
    cli.checkpoint()?;
    let path = stage.join(format!("{name}.json"));
    write(&path, value)?;
    let rules = tmp.path().join(format!("{name}.cue"));
    fs::write(&rules, schema)?;
    let result = cli.execute(
      Command::new("cue")
        .arg("vet")
        .arg(rules)
        .arg(path)
        .args(["-d", definition, "-c"]),
      None,
    );
    cli.checkpoint()?;
    match result.ok().and_then(|out| out.status.code()) {
      Some(0) => {}
      Some(_) => {
        eprintln!("CUE validation failed for {name}.");
        return Err(Failure::Child(5));
      }
      None => return Err(cue_unavailable()),
    }
  }
  write(&stage.join("assessment.json"), report)?;
  publish(&stage, dir, || cli.checkpoint(), File::sync_all)?;
  println!(
    "Private draft saved in {}. All three CUE schemas passed. Review pending.",
    dir.display()
  );
  Ok(())
}

pub fn save(cli: &Runner, id: &str, dir: &Path) -> Result<(), Failure> {
  let compiled: Value = cli.json(&["spec", "compile", id], None)?;
  let report: Value = cli.json(&["gates", "run", id, "--draft"], None)?;
  let task: Value = cli.json(&["beads", "generate", id], None)?;
  let invalid = Failure::Message("Missing draft data. Resume to retry.");
  let seq = compiled.get("last_seq").ok_or(invalid)?;
  let kirk = compiled
    .pointer("/data/kirk")
    .ok_or(Failure::Message("Missing KIRK draft"))?;
  let spec = compiled
    .pointer("/data/spec")
    .ok_or(Failure::Message("Missing spec draft"))?;
  let bead = task
    .pointer("/data/beads/0")
    .ok_or(Failure::Message("Missing task draft"))?;
  if report.get("last_seq") != Some(seq)
    || task.get("last_seq") != Some(seq)
    || report.pointer("/data/gates") != spec.get("gate_results")
  {
    return Err(Failure::Message(
      "Session changed during compilation. Resume to retry.",
    ));
  }
  save_files(cli, dir, [kirk, spec, bead], &report)
}

#[test]
fn refusing_an_output_created_during_staging_preserves_its_files() -> Result<(), Failure> {
  let tmp = tempfile::tempdir()?;
  let stage = tmp.path().join("stage");
  let destination = tmp.path().join("output");
  fs::create_dir(&stage)?;
  fs::write(stage.join("spec.json"), "{}")?;
  let result = publish(
    &stage,
    &destination,
    || {
      fs::create_dir(&destination)?;
      fs::write(destination.join("notes.txt"), "Keep this file.")?;
      Ok(())
    },
    File::sync_all,
  );
  assert!(matches!(result, Err(Failure::DraftOutputExists)));
  assert_eq!(
    fs::read_to_string(destination.join("notes.txt"))?,
    "Keep this file."
  );
  assert!(!destination.join("spec.json").try_exists()?);
  assert_eq!(fs::read_to_string(stage.join("spec.json"))?, "{}");
  Ok(())
}

#[test]
fn failed_parent_sync_reports_the_already_visible_draft() -> Result<(), Failure> {
  let tmp = tempfile::tempdir()?;
  let stage = tmp.path().join("stage");
  let destination = tmp.path().join("output");
  fs::create_dir(&stage)?;
  fs::write(stage.join("spec.json"), "{\"requirements\":[]}")?;
  let failure = publish(
    &stage,
    &destination,
    || Ok(()),
    |_| Err(std::io::Error::other("sync failed")),
  );
  assert!(matches!(failure, Err(Failure::DraftOutcomeUnknown { path, .. }) if path == destination));
  assert!(!stage.try_exists()?);
  assert_eq!(
    fs::read_to_string(destination.join("spec.json"))?,
    "{\"requirements\":[]}"
  );
  Ok(())
}

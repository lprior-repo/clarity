//! Exercise the installed launcher with no Python or developer environment on PATH.
#![cfg(unix)]
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
  env, fs,
  io::Write,
  os::unix::fs::symlink,
  path::{Path, PathBuf},
  process::{Command, Output, Stdio},
};

fn copy_schemas(source: &Path, root: &Path) -> Result<()> {
  let manifest_path = "schemas/manifest.json";
  let manifest: Value = serde_json::from_slice(&fs::read(source.join(manifest_path))?)?;
  let entries = manifest["schemas"].as_array().context("schema entries")?;
  fs::create_dir(root.join("schemas"))?;
  fs::copy(source.join(manifest_path), root.join(manifest_path))?;
  for entry in entries {
    let path = entry["path"].as_str().context("schema path")?;
    fs::copy(source.join(path), root.join(path))?;
  }
  Ok(())
}

fn setup(work: &Path) -> Result<PathBuf> {
  let root = work.join("unpacked kit/clarity-local");
  fs::create_dir_all(root.join("bin"))?;
  if let Some(archive) = env::var_os("CLARITY_TEST_ARCHIVE") {
    let tar = flate2::read::GzDecoder::new(fs::File::open(archive)?);
    tar::Archive::new(tar).unpack(work.join("unpacked kit"))?;
    assert!(Command::new("sha256sum")
      .current_dir(&root)
      .args(["-c", "SHA256SUMS"])
      .status()?
      .success());
  } else {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    fs::copy(source.join("scripts/local-launcher"), root.join("clarity"))?;
    copy_schemas(&source, &root)?;
    for exe in [
      env!("CARGO_BIN_EXE_clarity-web"),
      env!("CARGO_BIN_EXE_clarity-review"),
      env!("CARGO_BIN_EXE_clarity-plan"),
    ] {
      let name = Path::new(exe).file_name().context("binary name")?;
      fs::copy(exe, root.join("bin").join(name))?;
    }
    let path = env::var_os("PATH").context("PATH")?;
    let cue = env::split_paths(&path)
      .map(|p| p.join("cue"))
      .find(|p| p.is_file())
      .context("Install CUE for integration tests")?;
    symlink(cue.canonicalize()?, root.join("bin/cue"))?;
  }
  symlink("/usr/bin/dirname", work.join("dirname"))?;
  Ok(root.join("clarity"))
}

struct Kit {
  launcher: PathBuf,
  home: PathBuf,
  work: PathBuf,
}
impl Kit {
  fn invoke(&self, args: &[&str], input: &str, headless: bool) -> Result<Output> {
    let mut cmd = Command::new(&self.launcher);
    cmd
      .current_dir(&self.work)
      .env_clear()
      .env("PATH", &self.work);
    if headless {
      cmd.env(
        "CLARITY_FJALL_ROOT",
        self.home.join(".local/share/clarity/fjall"),
      );
    } else {
      cmd.env("HOME", &self.home);
    }
    let mut child = cmd
      .args(args)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()?;
    child
      .stdin
      .take()
      .context("pipe")?
      .write_all(input.as_bytes())?;
    Ok(child.wait_with_output()?)
  }
  fn run(&self, args: &[&str], input: &str, code: i32, headless: bool) -> Result<String> {
    let output = self.invoke(args, input, headless)?;
    assert_eq!(output.status.code(), Some(code), "{args:?} {output:?}");
    Ok(String::from_utf8(output.stdout)?)
  }
  fn sessions(&self) -> Result<Value> {
    Ok(serde_json::from_str(&self.run(
      &["--json", "sessions", "list"],
      "",
      0,
      false,
    )?)?)
  }
}

#[test]
fn relocated_runtime_preserves_original_after_revision() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let work = tmp.path();
  let kit = Kit {
    launcher: setup(work)?,
    home: work.join("new home"),
    work: work.to_owned(),
  };
  fs::create_dir(&kit.home)?;
  assert_eq!(
    kit.sessions()?.pointer("/data/sessions"),
    Some(&serde_json::json!([]))
  );
  let pause = kit.run(
    &["plan", "--output", "saved plan"],
    "Build a small Rust CLI\n/pause\n",
    0,
    false,
  )?;
  let line = pause
    .lines()
    .next()
    .and_then(|s| s.strip_prefix("Resume with "))
    .context("resume")?;
  let args = shlex::split(line).context("quote")?;
  let sessions = kit.sessions()?;
  let id = sessions
    .pointer("/data/sessions/0/session_id")
    .and_then(Value::as_str)
    .context("saved session")?;
  assert_eq!(
    args,
    [
      kit.launcher.to_str().context("path")?,
      "plan",
      "--resume",
      id,
      "--output",
      work.join("saved plan").to_str().context("path")?
    ]
  );
  // Q2-Q4 generic; Q5 carries a modeled human limitation ("lazy") with high
  // specificity so the §12 straw-man gate passes (avg severity >= 0.3 and a
  // limitation that contradicts the StoicMonk trap); Q6-Q14 generic; Q15-Q17
  // match their EARS / event-driven / unwanted-behavior requirement patterns.
  let mut input = String::new();
  input.push_str(&"A private test answer\n".repeat(3));
  input.push_str("Users are lazy and abandon the CLI after 2 failed runs because there is no clear error message.\n");
  input.push_str(&"A private test answer\n".repeat(9));
  input.push_str("The CLI shall persist each answer.\nWhen interrupted, the CLI shall retain progress.\nIf saving fails, the CLI shall not report success.\n");
  kit.run(
    &args.iter().skip(1).map(String::as_str).collect::<Vec<_>>(),
    &input,
    0,
    false,
  )?;
  let review = ["review", "saved plan"];
  let status = kit.run(&review, "", 4, false)?;
  let original: Value = serde_json::from_str(&status)?;
  assert_eq!(
    original
      .get("reviewers")
      .and_then(Value::as_object)
      .map(serde_json::Map::len),
    Some(6)
  );
  assert_eq!(original.get("release_ready"), Some(&Value::Bool(false)));
  assert!(work.join("saved plan/bead.json").is_file());
  assert!(kit.home.join(".local/share/clarity/fjall").is_dir());
  assert_eq!(status, kit.run(&review, "", 4, true)?);
  let log = kit.run(
    &["plan", "--resume", id, "--revise", "--output", "revised"],
    "15\nThe CLI shall retain every accepted answer after a restart.\n",
    0,
    false,
  )?;
  assert!(log.contains("Write one testable requirement"));
  let revised: Value = serde_json::from_str(&kit.run(&["review", "revised"], "", 4, false)?)?;
  assert_eq!(status, kit.run(&review, "", 4, false)?);
  for key in ["session_id", "bundle_hash", "event_prefix_hash"] {
    assert_ne!(
      original.get(key).context("original")?,
      revised.get(key).context("revision")?
    );
  }
  Ok(())
}

#[test]
fn installed_schema_damage_blocks_artifact_commands() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let work = tmp.path();
  let kit = Kit {
    launcher: setup(work)?,
    home: work.join("new home"),
    work: work.to_owned(),
  };
  fs::create_dir(&kit.home)?;
  let root = kit.launcher.parent().context("kit root")?;
  let schema = root.join("schemas/enhanced-bead.cue");
  fs::OpenOptions::new()
    .append(true)
    .open(&schema)?
    .write_all(b"\n")?;
  let args = ["--json", "beads", "generate", "placeholder-session"];
  let rejects = |code, label: &str| -> Result<()> {
    let output = kit.invoke(&args, "", false)?;
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr)?;
    assert_eq!(error["error"]["error_code"], label);
    assert!(output.stdout.is_empty());
    Ok(())
  };
  rejects(5, "SchemaTrustManifestMismatch")?;
  let manifest = root.join("schemas/manifest.json");
  fs::write(&manifest, r#"{"schemas":[]}"#)?;
  rejects(5, "SchemaTrustManifestMismatch")?;
  fs::remove_file(manifest)?;
  rejects(7, "SchemaTrustManifestUnreadable")
}

#![cfg(unix)]
use anyhow::{Context, Result};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use tar::{Archive, Builder};

const PACKAGE: &str = env!("CARGO_BIN_EXE_package-local");

fn cue_fixture(path: &Path) -> Result<()> {
  let mut tar = Builder::new(GzEncoder::new(fs::File::create(path)?, Compression::fast()));
  for name in ["cue", "LICENSE"] {
    tar.append_path_with_name("/bin/true", name)?;
  }
  tar.into_inner()?.finish()?;
  Ok(())
}

#[test]
fn package_rebuilds_only_committed_sources() -> Result<()> {
  let tmp = tempfile::tempdir()?;
  let dir = tmp.path();
  let source = dir.join("dirty repo");
  let root = Path::new(env!("CARGO_MANIFEST_DIR"))
    .parent()
    .context("root")?;
  assert!(Command::new("git")
    .args(["clone", "-q", "--shared"])
    .arg(root)
    .arg(&source)
    .status()?
    .success());
  let stale = source.join("target/debug/clarity-web");
  fs::create_dir_all(stale.parent().context("target")?)?;
  fs::write(&stale, "stale")?;
  let launcher = source.join("scripts/local-launcher");
  let original = fs::read(&launcher)?;
  fs::write(&launcher, "uncommitted")?;
  let moon = dir.join("moon");
  fs::write(
    &moon,
    r#"#!/bin/sh
set -eu
test "$#" -eq 2
test "$1" = run
test "$2" = clarity-web:build
mkdir -p target/debug
for name in clarity-web clarity-plan clarity-review; do
 git rev-parse HEAD > "target/debug/$name"
 chmod 700 "target/debug/$name"
done
"#,
  )?;
  fs::set_permissions(&moon, fs::Permissions::from_mode(0o700))?;
  let cue = dir.join("cue.tar.gz");
  cue_fixture(&cue)?;
  let archive = dir.join("kit.tar.gz");
  let path = env::var_os("PATH").context("path")?;
  let mut package = Command::new(PACKAGE);
  package
    .current_dir(dir)
    .arg("--source-dir")
    .arg(&source)
    .arg(&archive)
    .arg("--cue-archive")
    .arg(&cue)
    .env(
      "PATH",
      env::join_paths(std::iter::once(dir.to_owned()).chain(env::split_paths(&path)))?,
    );
  let output = package.output()?;
  assert!(output.status.success(), "{output:?}");
  Archive::new(GzDecoder::new(fs::File::open(&archive)?)).unpack(dir)?;
  let kit = dir.join("clarity-local");
  for name in ["clarity-plan", "clarity-review", "clarity-web"] {
    assert_eq!(
      fs::read(kit.join("bin").join(name))?,
      fs::read(kit.join("SOURCE_REVISION"))?
    );
  }
  assert_eq!(fs::read(kit.join("clarity"))?, original);
  assert_eq!(fs::read(&stale)?, b"stale");
  assert!(Command::new("sha256sum")
    .current_dir(&kit)
    .args(["-c", "SHA256SUMS"])
    .status()?
    .success());
  let before = fs::read(&archive)?;
  assert!(!package.output()?.status.success());
  assert_eq!(fs::read(archive)?, before);
  Ok(())
}

#[test]
fn incomplete_cue_archive_never_publishes_a_kit() -> Result<()> {
  let temp = tempfile::tempdir()?;
  let cue = temp.path().join("missing-license.tar.gz");
  let destination = temp.path().join("kit.tar.gz");
  let mut tar = Builder::new(GzEncoder::new(fs::File::create(&cue)?, Compression::fast()));
  tar.append_path_with_name("/bin/true", "cue")?;
  tar.into_inner()?.finish()?;
  let result = Command::new(PACKAGE)
    .current_dir(temp.path())
    .env("CUE_ARCHIVE", cue)
    .arg(&destination)
    .output()?;
  assert!(!result.status.success());
  assert!(String::from_utf8(result.stderr)?.contains("LICENSE"));
  assert!(!destination.try_exists()?);
  Ok(())
}

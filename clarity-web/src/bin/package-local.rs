//! Build the offline Linux kit from an isolated checkout of HEAD.
#![forbid(unsafe_code)]
use anyhow::{ensure, Context, Result};
use clap::Parser;
use flate2::{read::MultiGzDecoder, write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{
  env,
  fs::{self, File},
  io::{self, Read, Write},
  os::unix::fs::PermissionsExt,
  path::{Path, PathBuf},
  process::Command,
};
use tar::{Archive, Builder};

const MAX_CUE_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
// Allow both required files plus the other release files and tar padding.
const MAX_CUE_TAR_BYTES: u64 = 3 * MAX_CUE_ENTRY_BYTES;

const FILES: &[(&str, &str)] = &[
  ("scripts/local-launcher", "clarity"),
  ("target/debug/clarity-web", "bin/clarity-web"),
  ("target/debug/clarity-plan", "bin/clarity-plan"),
  ("target/debug/clarity-review", "bin/clarity-review"),
  ("docs/local-kit.md", "README.md"),
  ("docs/dogfooding.md", "docs/dogfooding.md"),
  ("schemas/kirk.cue", "schemas/kirk.cue"),
  ("schemas/clarity-spec.cue", "schemas/clarity-spec.cue"),
  ("schemas/enhanced-bead.cue", "schemas/enhanced-bead.cue"),
  ("schemas/reviewer-report.cue", "schemas/reviewer-report.cue"),
  ("schemas/questions.cue", "schemas/questions.cue"),
  (
    "schemas/custom-questions.cue",
    "schemas/custom-questions.cue",
  ),
  ("schemas/events.cue", "schemas/events.cue"),
  ("schemas/manifest.json", "schemas/manifest.json"),
];

#[derive(Parser)]
#[command(about = "Build and package the committed Clarity CLI from the current Git checkout")]
struct Args {
  output: PathBuf,
  /// Checkout to build, independent of the output and archive paths.
  #[arg(long, default_value = ".")]
  source_dir: PathBuf,
  /// Official CUE Linux amd64 tar.gz including LICENSE. Defaults to `CUE_ARCHIVE`.
  #[arg(long)]
  cue_archive: Option<PathBuf>,
}

fn run(command: &mut Command) -> Result<()> {
  let status = command
    .status()
    .with_context(|| format!("running {command:?}"))?;
  ensure!(status.success(), "{command:?} exited with {status}");
  Ok(())
}

fn git_read(dir: &Path, args: &[&str]) -> Result<String> {
  let out = Command::new("git").current_dir(dir).args(args).output()?;
  ensure!(
    out.status.success(),
    "git {args:?} failed. Run from the Clarity checkout."
  );
  Ok(String::from_utf8(out.stdout)?)
}

fn build_snapshot(dir: &Path, source: &Path) -> Result<String> {
  let root = git_read(dir, &["rev-parse", "--show-toplevel"])?;
  let revision = git_read(dir, &["rev-parse", "HEAD"])?;
  run(
    Command::new("git")
      .args([
        "clone",
        "--quiet",
        "--shared",
        "--no-checkout",
        root.trim_end(),
      ])
      .arg(source),
  )?;
  run(Command::new("git").current_dir(source).args([
    "checkout",
    "--quiet",
    "--detach",
    revision.trim(),
  ]))?;
  run(
    Command::new("moon")
      .current_dir(source)
      .env("CARGO_TARGET_DIR", source.join("target"))
      .args(["run", "--base", "HEAD", "clarity-web:build"]),
  )?;
  run(
    Command::new("git")
      .current_dir(source)
      .args(["diff", "--exit-code", "--quiet", "HEAD"]),
  )?;
  Ok(revision)
}

fn extract_cue(archive: &File, root: &Path) -> Result<()> {
  let mut entries = Archive::new(MultiGzDecoder::new(archive).take(MAX_CUE_TAR_BYTES + 1));
  for item in entries.entries()? {
    let mut entry = item?;
    let (path, mode) = match entry.path()?.to_str() {
      Some("cue") => ("bin/cue", 0o700),
      Some("LICENSE") => ("CUE-LICENSE", 0o600),
      _ => continue,
    };
    let size = entry.size();
    ensure!(
      entry.header().entry_type().is_file() && (1..=MAX_CUE_ENTRY_BYTES).contains(&size),
      "Invalid CUE archive entry {path}"
    );
    let file = root.join(path);
    let mut out = File::create_new(&file).with_context(|| format!("creating {path}"))?;
    ensure!(io::copy(&mut entry, &mut out)? == size, "Truncated {path}");
    out.set_permissions(fs::Permissions::from_mode(mode))?;
  }
  // Tar stops at its end marker; read through gzip EOF to check the trailers.
  let mut stream = entries.into_inner();
  io::copy(&mut stream, &mut io::sink()).context("checking CUE archive gzip stream")?;
  ensure!(
    stream.limit() > 0,
    "CUE archive exceeds {MAX_CUE_TAR_BYTES} uncompressed bytes"
  );
  ensure!(
    root.join("bin/cue").is_file() && root.join("CUE-LICENSE").is_file(),
    "CUE archive requires cue and LICENSE"
  );
  Ok(())
}

fn stage_files(source: &Path, root: &Path, revision: &str) -> Result<()> {
  for &(input, dest) in FILES {
    let target = root.join(dest);
    fs::create_dir_all(target.parent().context("missing parent")?)?;
    fs::copy(source.join(input), &target).with_context(|| format!("staging {input}"))?;
    let executable = dest == "clarity" || dest.starts_with("bin/");
    fs::set_permissions(
      target,
      fs::Permissions::from_mode(if executable { 0o700 } else { 0o600 }),
    )?;
  }
  fs::write(root.join("SOURCE_REVISION"), revision)?;
  let mut sums = File::create_new(root.join("SHA256SUMS"))?;
  for path in
    FILES
      .iter()
      .map(|&(_, dest)| dest)
      .chain(["SOURCE_REVISION", "bin/cue", "CUE-LICENSE"])
  {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(root.join(path))?, &mut hash)?;
    writeln!(sums, "{:x}  {path}", hash.finalize())?;
  }
  Ok(())
}

fn main() -> Result<()> {
  rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o077));
  let args = Args::parse();
  let cue = args
    .cue_archive
    .or_else(|| env::var_os("CUE_ARCHIVE").map(PathBuf::from))
    .context("Supply --cue-archive or set CUE_ARCHIVE")?;
  let archive = File::open(cue).context("opening CUE archive")?;
  let output = std::path::absolute(args.output)?;
  ensure!(
    !output.try_exists()?,
    "Choose a new filename to preserve the existing kit"
  );
  let temp = tempfile::tempdir_in(output.parent().context("output directory")?)?;
  let source = temp.path().join("source");
  let root = temp.path().join("clarity-local");
  fs::create_dir_all(root.join("bin"))?;
  extract_cue(&archive, &root)?;
  let revision = build_snapshot(&args.source_dir, &source)?;
  stage_files(&source, &root, &revision)?;
  let built = temp.path().join("kit.tar.gz");
  let mut package = Builder::new(GzEncoder::new(
    File::create_new(&built)?,
    Compression::fast(),
  ));
  package.append_dir_all("clarity-local", &root)?;
  package.into_inner()?.finish()?.sync_all()?;
  fs::hard_link(built, &output)?;
  println!("{}", output.display());
  Ok(())
}

//! §22A.6 filesystem shell for the safe path newtypes.
//!
//! This module observes the filesystem (canonicalization, metadata, parent
//! permissions) and hands the facts to the pure judgments in
//! [`crate::domain::paths`]. Domain code never reads the filesystem.

use crate::domain::error::ClarityError;
use crate::domain::paths::{EntryKind, ExportFacts, RootFacts, SafeExportPath, SafeProjectPath};
use std::fs::Metadata;
use std::path::{Path, PathBuf};

/// Canonicalize `raw` and verify it names an existing directory.
///
/// # Errors
/// [`ClarityError::UnsafePathRejected`] when the path cannot be canonicalized
/// or stat'ed, contains `..` traversal, or is not a directory.
pub fn project_root(raw: impl AsRef<Path>) -> Result<SafeProjectPath, ClarityError> {
  let raw = raw.as_ref();
  let canonical = std::fs::canonicalize(raw)
    .map_err(|error| unsafe_path(raw, format!("cannot canonicalize: {error}")))?;
  let metadata = std::fs::metadata(&canonical).map_err(|error| {
    unsafe_path(
      &canonical,
      format!("cannot stat canonicalized root: {error}"),
    )
  })?;
  SafeProjectPath::from_facts(RootFacts {
    raw,
    canonical: &canonical,
    kind: entry_kind(&metadata),
  })
}

/// Verify `raw` as an export target under `root` per §22A.6.
///
/// `raw` may name a not-yet-existing file; its parent must exist and
/// canonicalize. An existing target is resolved through symlinks.
///
/// # Errors
/// [`ClarityError::UnsafePathRejected`] on canonicalization failure, a missing
/// parent, or any violation judged by [`SafeExportPath::from_facts`].
pub fn export_path(
  root: &SafeProjectPath,
  raw: impl AsRef<Path>,
) -> Result<SafeExportPath, ClarityError> {
  let raw = raw.as_ref();
  let canonical = canonical_export_target(raw)?;
  let parent = canonical
    .parent()
    .ok_or_else(|| unsafe_path(&canonical, "path has no parent directory"))?;
  let target_kind = std::fs::metadata(&canonical).ok().as_ref().map(entry_kind);
  let parent_metadata = std::fs::metadata(parent).ok();
  SafeExportPath::from_facts(
    root,
    ExportFacts {
      raw,
      canonical: &canonical,
      parent,
      target_kind,
      parent_kind: parent_metadata.as_ref().map(entry_kind),
      parent_world_writable: parent_metadata.as_ref().is_some_and(is_world_writable),
    },
  )
}

/// Resolve the canonical location of an export target: the resolved file when
/// it exists, otherwise the canonical parent joined with the file name.
fn canonical_export_target(raw: &Path) -> Result<PathBuf, ClarityError> {
  if raw.exists() {
    return std::fs::canonicalize(raw)
      .map_err(|error| unsafe_path(raw, format!("cannot canonicalize: {error}")));
  }
  let parent = raw
    .parent()
    .filter(|parent| !parent.as_os_str().is_empty())
    .ok_or_else(|| unsafe_path(raw, "path has no parent directory"))?;
  let canonical_parent = std::fs::canonicalize(parent).map_err(|error| {
    unsafe_path(
      raw,
      format!("parent directory does not exist or cannot be canonicalized: {error}"),
    )
  })?;
  let file_name = raw
    .file_name()
    .ok_or_else(|| unsafe_path(raw, "path has no file name"))?;
  Ok(canonical_parent.join(file_name))
}

fn entry_kind(metadata: &Metadata) -> EntryKind {
  if metadata.is_dir() {
    EntryKind::Directory
  } else if metadata.is_file() {
    EntryKind::RegularFile
  } else {
    EntryKind::Other
  }
}

#[cfg(unix)]
fn is_world_writable(metadata: &Metadata) -> bool {
  use std::os::unix::fs::PermissionsExt;
  metadata.permissions().mode() & 0o002 != 0
}

#[cfg(not(unix))]
fn is_world_writable(_metadata: &Metadata) -> bool {
  false
}

fn unsafe_path(path: &Path, reason: impl Into<String>) -> ClarityError {
  ClarityError::UnsafePathRejected {
    path: path.display().to_string(),
    reason: reason.into(),
  }
}

#[cfg(test)]
mod tests {
  #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

  use super::*;
  use std::os::unix::fs::PermissionsExt;

  fn temp_root() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
  }

  #[test]
  fn project_root_accepts_existing_directory() {
    let dir = temp_root();
    let safe = project_root(dir.path()).expect("existing directory");
    assert_eq!(
      safe.as_path(),
      dir.path().canonicalize().expect("canonical")
    );
  }

  #[test]
  fn project_root_rejects_missing_directory() {
    let dir = temp_root();
    let missing = dir.path().join("missing-root");
    let error = project_root(&missing).expect_err("missing");
    assert!(matches!(error, ClarityError::UnsafePathRejected { .. }));
  }

  #[test]
  fn project_root_rejects_file_target() {
    let dir = temp_root();
    let file = dir.path().join("not-a-root.jsonl");
    std::fs::write(&file, b"{}").expect("write");
    assert!(project_root(&file).is_err());
  }

  #[test]
  fn project_root_rejects_dotdot_traversal() {
    let dir = temp_root();
    let traversal = dir.path().join("sub").join("..");
    assert!(project_root(&traversal).is_err());
  }

  #[test]
  fn export_accepts_new_file_under_root() {
    let dir = temp_root();
    let root = project_root(dir.path()).expect("root");
    let target = dir.path().join("export.jsonl");
    let safe = export_path(&root, &target).expect("new file under root");
    assert_eq!(
      safe.as_path(),
      dir
        .path()
        .canonicalize()
        .expect("canonical")
        .join("export.jsonl")
    );
  }

  #[test]
  fn export_accepts_existing_regular_file_under_root() {
    let dir = temp_root();
    let root = project_root(dir.path()).expect("root");
    let target = dir.path().join("export.jsonl");
    std::fs::write(&target, b"[]").expect("write");
    assert!(export_path(&root, &target).is_ok());
  }

  #[test]
  fn export_rejects_path_outside_root() {
    let inside = temp_root();
    let outside = temp_root();
    let root = project_root(inside.path()).expect("root");
    let target = outside.path().join("escape.jsonl");
    assert!(export_path(&root, &target).is_err());
  }

  #[test]
  fn export_rejects_symlink_escape() {
    let dir = temp_root();
    let outside = temp_root();
    std::fs::create_dir_all(dir.path().join("link")).expect("mkdir");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link").join("out"))
      .expect("symlink");
    let root = project_root(dir.path()).expect("root");
    let target = dir.path().join("link").join("out").join("payload.jsonl");
    let error = export_path(&root, &target).expect_err("symlink escape");
    assert!(matches!(error, ClarityError::UnsafePathRejected { .. }));
  }

  #[test]
  fn export_rejects_fifo_target() {
    let dir = temp_root();
    let root = project_root(dir.path()).expect("root");
    let fifo = dir.path().join("special.fifo");
    std::process::Command::new("mkfifo")
      .arg(&fifo)
      .status()
      .expect("mkfifo binary");
    assert!(export_path(&root, &fifo).is_err());
  }

  #[test]
  fn export_rejects_directory_target() {
    let dir = temp_root();
    let root = project_root(dir.path()).expect("root");
    let subdir = dir.path().join("subdir");
    std::fs::create_dir(&subdir).expect("mkdir");
    assert!(export_path(&root, &subdir).is_err());
  }

  #[test]
  fn export_rejects_missing_parent() {
    let dir = temp_root();
    let root = project_root(dir.path()).expect("root");
    let target = dir.path().join("no-such-dir").join("payload.jsonl");
    assert!(export_path(&root, &target).is_err());
  }

  #[test]
  fn export_rejects_world_writable_parent() {
    let dir = temp_root();
    let root = project_root(dir.path()).expect("root");
    let world_writable = dir.path().join("ww");
    std::fs::create_dir(&world_writable).expect("mkdir");
    std::fs::set_permissions(&world_writable, std::fs::Permissions::from_mode(0o777))
      .expect("chmod");
    let target = world_writable.join("payload.jsonl");
    assert!(export_path(&root, &target).is_err());
  }

  #[test]
  fn export_rejects_dotdot_traversal() {
    let dir = temp_root();
    let root = project_root(dir.path()).expect("root");
    let target = dir.path().join("..").join("escape.jsonl");
    assert!(export_path(&root, &target).is_err());
  }

  #[test]
  fn export_canonicalizes_through_symlinked_parent_inside_root() {
    let dir = temp_root();
    std::fs::create_dir_all(dir.path().join("real")).expect("mkdir");
    std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("alias")).expect("symlink");
    let root = project_root(dir.path()).expect("root");
    let target = dir.path().join("alias").join("payload.jsonl");
    let safe = export_path(&root, &target).expect("symlinked parent");
    assert_eq!(
      safe.as_path(),
      dir.path().join("real").join("payload.jsonl")
    );
  }
}

//! §22A.6 Safe path newtypes: canonicalized, containment-verified roots
//! and export targets.
//!
//! Violations fail closed as [`ClarityError::UnsafePathRejected`]
//! (exit code 9, §6A.2 security/privacy failure family).

use super::error::ClarityError;
use std::fmt;
use std::path::{Component, Path};

/// A canonicalized, verified project-root directory.
///
/// Construction resolves symlinks, rejects `..` traversal, and verifies the
/// target exists and is a real directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeProjectPath(String);

impl SafeProjectPath {
  /// Canonicalize `raw` and verify it names an existing directory.
  ///
  /// # Errors
  /// [`ClarityError::UnsafePathRejected`] when the path contains `..`
  /// traversal, cannot be canonicalized, or is not a directory.
  pub fn new(raw: impl AsRef<Path>) -> Result<Self, ClarityError> {
    let raw = raw.as_ref();
    reject_traversal(raw)?;
    let canonical =
      std::fs::canonicalize(raw).map_err(|error| ClarityError::UnsafePathRejected {
        path: raw.display().to_string(),
        reason: format!("cannot canonicalize: {error}"),
      })?;
    let metadata =
      std::fs::metadata(&canonical).map_err(|error| ClarityError::UnsafePathRejected {
        path: canonical.display().to_string(),
        reason: format!("cannot stat canonicalized root: {error}"),
      })?;
    if !metadata.is_dir() {
      return Err(ClarityError::UnsafePathRejected {
        path: canonical.display().to_string(),
        reason: "project root is not a directory".to_string(),
      });
    }
    Ok(Self(canonical.to_string_lossy().into_owned()))
  }

  /// The canonicalized path string.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }

  /// The canonicalized path as a `Path`.
  #[must_use]
  pub fn as_path(&self) -> &Path {
    Path::new(&self.0)
  }
}

impl fmt::Display for SafeProjectPath {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(f)
  }
}

impl AsRef<str> for SafeProjectPath {
  fn as_ref(&self) -> &str {
    &self.0
  }
}

impl AsRef<Path> for SafeProjectPath {
  fn as_ref(&self) -> &Path {
    Path::new(&self.0)
  }
}

/// A canonicalized export target under a [`SafeProjectPath`] root.
///
/// Construction enforces §22A.6: no `..` or symlink escape, regular-file
/// only, existing non-world-writable parent.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeExportPath(String);

impl SafeExportPath {
  /// Verify `candidate` against `root` per §22A.6.
  ///
  /// The candidate may name a not-yet-existing file; its parent must exist and
  /// canonicalize inside `root`. An existing candidate must be a regular file.
  ///
  /// # Errors
  /// [`ClarityError::UnsafePathRejected`] on traversal, canonicalization
  /// failure, non-regular-file targets, containment escape, missing parent,
  /// or world-writable parent (POSIX `0o002` bit).
  pub fn new(root: &SafeProjectPath, candidate: impl AsRef<Path>) -> Result<Self, ClarityError> {
    let candidate = candidate.as_ref();
    reject_traversal(candidate)?;
    let canonical = if candidate.exists() {
      std::fs::canonicalize(candidate)
        .map_err(|error| rejected(candidate, format!("cannot canonicalize: {error}")))?
    } else {
      let parent = candidate
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| rejected(candidate, "path has no parent directory"))?;
      let canonical_parent = std::fs::canonicalize(parent).map_err(|error| {
        rejected(
          candidate,
          format!("parent directory does not exist or cannot be canonicalized: {error}"),
        )
      })?;
      let file_name = candidate
        .file_name()
        .ok_or_else(|| rejected(candidate, "path has no file name"))?;
      canonical_parent.join(file_name)
    };
    // §22A.6 item 4: export targets must be regular files. A not-yet-existing
    // target has no metadata; it becomes a regular file on write.
    if let Ok(metadata) = std::fs::metadata(&canonical) {
      if !metadata.is_file() {
        return Err(rejected(
          &canonical,
          "export target is not a regular file (directory, FIFO, socket, or device)",
        ));
      }
    }
    // §22A.6 item 1: canonical root containment (also defeats symlink escape).
    if !canonical.starts_with(root.as_path()) {
      return Err(rejected(
        &canonical,
        "export path escapes the canonical project root",
      ));
    }
    // §22A.6 item 5: parent exists, is a directory, and is not world-writable.
    let parent = canonical
      .parent()
      .ok_or_else(|| rejected(&canonical, "path has no parent directory"))?;
    let parent_metadata = std::fs::metadata(parent)
      .map_err(|error| rejected(parent, format!("export parent cannot be stat'ed: {error}")))?;
    if !parent_metadata.is_dir() {
      return Err(rejected(parent, "export parent is not a directory"));
    }
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      if parent_metadata.permissions().mode() & 0o002 != 0 {
        return Err(rejected(
          parent,
          "export parent directory is world-writable",
        ));
      }
    }
    Ok(Self(canonical.to_string_lossy().into_owned()))
  }

  /// The canonicalized path string.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }

  /// The canonicalized path as a `Path`.
  #[must_use]
  pub fn as_path(&self) -> &Path {
    Path::new(&self.0)
  }
}

impl fmt::Display for SafeExportPath {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(f)
  }
}

impl AsRef<str> for SafeExportPath {
  fn as_ref(&self) -> &str {
    &self.0
  }
}

impl AsRef<Path> for SafeExportPath {
  fn as_ref(&self) -> &Path {
    Path::new(&self.0)
  }
}

/// Reject any `..` component before touching the filesystem.
fn reject_traversal(path: &Path) -> Result<(), ClarityError> {
  if path
    .components()
    .any(|component| matches!(component, Component::ParentDir))
  {
    return Err(rejected(path, "path contains '..' traversal"));
  }
  Ok(())
}

fn rejected(path: &Path, reason: impl Into<String>) -> ClarityError {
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
    let safe = SafeProjectPath::new(dir.path()).expect("existing directory");
    assert_eq!(
      safe.as_path(),
      dir.path().canonicalize().expect("canonical")
    );
  }

  #[test]
  fn project_root_rejects_missing_directory() {
    let dir = temp_root();
    let missing = dir.path().join("missing-root");
    let error = SafeProjectPath::new(&missing).expect_err("missing");
    assert!(matches!(error, ClarityError::UnsafePathRejected { .. }));
  }

  #[test]
  fn project_root_rejects_file_target() {
    let dir = temp_root();
    let file = dir.path().join("not-a-root.jsonl");
    std::fs::write(&file, b"{}").expect("write");
    assert!(SafeProjectPath::new(&file).is_err());
  }

  #[test]
  fn project_root_rejects_dotdot_traversal() {
    let dir = temp_root();
    let traversal = dir.path().join("sub").join("..");
    assert!(SafeProjectPath::new(&traversal).is_err());
  }

  #[test]
  fn export_accepts_new_file_under_root() {
    let dir = temp_root();
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let target = dir.path().join("export.jsonl");
    let safe = SafeExportPath::new(&root, &target).expect("new file under root");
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
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let target = dir.path().join("export.jsonl");
    std::fs::write(&target, b"[]").expect("write");
    assert!(SafeExportPath::new(&root, &target).is_ok());
  }

  #[test]
  fn export_rejects_path_outside_root() {
    let inside = temp_root();
    let outside = temp_root();
    let root = SafeProjectPath::new(inside.path()).expect("root");
    let target = outside.path().join("escape.jsonl");
    assert!(SafeExportPath::new(&root, &target).is_err());
  }

  #[test]
  fn export_rejects_symlink_escape() {
    let dir = temp_root();
    let outside = temp_root();
    std::fs::create_dir_all(dir.path().join("link")).expect("mkdir");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link").join("out"))
      .expect("symlink");
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let target = dir.path().join("link").join("out").join("payload.jsonl");
    let error = SafeExportPath::new(&root, &target).expect_err("symlink escape");
    assert!(matches!(error, ClarityError::UnsafePathRejected { .. }));
  }

  #[test]
  fn export_rejects_fifo_target() {
    let dir = temp_root();
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let fifo = dir.path().join("special.fifo");
    std::process::Command::new("mkfifo")
      .arg(&fifo)
      .status()
      .expect("mkfifo binary");
    assert!(SafeExportPath::new(&root, &fifo).is_err());
  }

  #[test]
  fn export_rejects_directory_target() {
    let dir = temp_root();
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let subdir = dir.path().join("subdir");
    std::fs::create_dir(&subdir).expect("mkdir");
    assert!(SafeExportPath::new(&root, &subdir).is_err());
  }

  #[test]
  fn export_rejects_missing_parent() {
    let dir = temp_root();
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let target = dir.path().join("no-such-dir").join("payload.jsonl");
    assert!(SafeExportPath::new(&root, &target).is_err());
  }

  #[test]
  fn export_rejects_world_writable_parent() {
    let dir = temp_root();
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let world_writable = dir.path().join("ww");
    std::fs::create_dir(&world_writable).expect("mkdir");
    std::fs::set_permissions(&world_writable, std::fs::Permissions::from_mode(0o777))
      .expect("chmod");
    let target = world_writable.join("payload.jsonl");
    assert!(SafeExportPath::new(&root, &target).is_err());
  }

  #[test]
  fn export_rejects_dotdot_traversal() {
    let dir = temp_root();
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let target = dir.path().join("..").join("escape.jsonl");
    assert!(SafeExportPath::new(&root, &target).is_err());
  }

  #[test]
  fn export_canonicalizes_through_symlinked_parent_inside_root() {
    let dir = temp_root();
    std::fs::create_dir_all(dir.path().join("real")).expect("mkdir");
    std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("alias")).expect("symlink");
    let root = SafeProjectPath::new(dir.path()).expect("root");
    let target = dir.path().join("alias").join("payload.jsonl");
    let safe = SafeExportPath::new(&root, &target).expect("symlinked parent");
    assert_eq!(
      safe.as_path(),
      dir.path().join("real").join("payload.jsonl")
    );
  }
}

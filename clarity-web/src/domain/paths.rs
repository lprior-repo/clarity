//! §22A.6 Safe path newtypes: canonicalized, containment-verified roots
//! and export targets.
//!
//! This module is pure. It judges facts about paths that the imperative shell
//! ([`crate::storage::safe_paths`]) observes on the filesystem; it never touches
//! the filesystem itself.
//!
//! Violations fail closed as [`ClarityError::UnsafePathRejected`]
//! (exit code 9, §6A.2 security/privacy failure family).

use super::error::ClarityError;
use std::fmt;
use std::path::{Component, Path};

/// Kind of a filesystem entry, as observed by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
  Directory,
  RegularFile,
  /// FIFO, socket, device, or any other non-regular, non-directory entry.
  Other,
}

/// Observed facts about a project-root candidate.
#[derive(Debug, Clone, Copy)]
pub struct RootFacts<'a> {
  /// The path exactly as the caller supplied it (checked for `..` traversal).
  pub raw: &'a Path,
  /// The symlink-resolved path.
  pub canonical: &'a Path,
  /// Kind of the canonical entry.
  pub kind: EntryKind,
}

/// Observed facts about an export-target candidate.
#[derive(Debug, Clone, Copy)]
pub struct ExportFacts<'a> {
  /// The path exactly as the caller supplied it (checked for `..` traversal).
  pub raw: &'a Path,
  /// Canonical target: the resolved existing file, or the canonical parent
  /// joined with the file name of a not-yet-existing file.
  pub canonical: &'a Path,
  /// Canonical parent directory of `canonical`.
  pub parent: &'a Path,
  /// Kind of the target when it already exists; `None` for a file to be created.
  pub target_kind: Option<EntryKind>,
  /// Kind of the parent; `None` when the parent cannot be stat'ed.
  pub parent_kind: Option<EntryKind>,
  /// Whether the parent grants write permission to others (POSIX `0o002`).
  pub parent_world_writable: bool,
}

/// A canonicalized, verified project-root directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafeProjectPath(String);

impl SafeProjectPath {
  /// Validate observed root facts.
  ///
  /// # Errors
  /// [`ClarityError::UnsafePathRejected`] when the raw path contains `..`
  /// traversal or the canonical entry is not a directory.
  pub fn from_facts(facts: RootFacts<'_>) -> Result<Self, ClarityError> {
    reject_traversal(facts.raw)?;
    if facts.kind != EntryKind::Directory {
      return Err(rejected(facts.canonical, "project root is not a directory"));
    }
    Ok(Self(facts.canonical.to_string_lossy().into_owned()))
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
  /// Validate observed export-target facts against `root` per §22A.6.
  ///
  /// # Errors
  /// [`ClarityError::UnsafePathRejected`] on traversal, non-regular-file
  /// targets, containment escape, a parent that is missing or not a directory,
  /// or a world-writable parent (POSIX `0o002` bit).
  pub fn from_facts(root: &SafeProjectPath, facts: ExportFacts<'_>) -> Result<Self, ClarityError> {
    reject_traversal(facts.raw)?;
    // §22A.6 item 4: export targets must be regular files. A not-yet-existing
    // target has no kind; it becomes a regular file on write.
    if facts
      .target_kind
      .is_some_and(|kind| kind != EntryKind::RegularFile)
    {
      return Err(rejected(
        facts.canonical,
        "export target is not a regular file (directory, FIFO, socket, or device)",
      ));
    }
    // §22A.6 item 1: canonical root containment (also defeats symlink escape).
    if !facts.canonical.starts_with(root.as_path()) {
      return Err(rejected(
        facts.canonical,
        "export path escapes the canonical project root",
      ));
    }
    // §22A.6 item 5: parent exists, is a directory, and is not world-writable.
    match facts.parent_kind {
      Some(EntryKind::Directory) => {}
      Some(_) => return Err(rejected(facts.parent, "export parent is not a directory")),
      None => return Err(rejected(facts.parent, "export parent cannot be stat'ed")),
    }
    if facts.parent_world_writable {
      return Err(rejected(
        facts.parent,
        "export parent directory is world-writable",
      ));
    }
    Ok(Self(facts.canonical.to_string_lossy().into_owned()))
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

/// Reject any `..` component in the caller-supplied path.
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

  const ROOT: &str = "/srv/clarity";

  fn root() -> SafeProjectPath {
    SafeProjectPath::from_facts(RootFacts {
      raw: Path::new(ROOT),
      canonical: Path::new(ROOT),
      kind: EntryKind::Directory,
    })
    .expect("directory root")
  }

  /// A new regular file directly under [`ROOT`], with a healthy parent.
  fn base_export<'a>(canonical: &'a Path, parent: &'a Path) -> ExportFacts<'a> {
    ExportFacts {
      raw: canonical,
      canonical,
      parent,
      target_kind: None,
      parent_kind: Some(EntryKind::Directory),
      parent_world_writable: false,
    }
  }

  #[test]
  fn root_accepts_directory_facts() {
    assert_eq!(root().as_str(), ROOT);
  }

  #[test]
  fn root_rejects_non_directory_facts() {
    let error = SafeProjectPath::from_facts(RootFacts {
      raw: Path::new(ROOT),
      canonical: Path::new(ROOT),
      kind: EntryKind::RegularFile,
    })
    .expect_err("file is not a root");
    assert!(matches!(error, ClarityError::UnsafePathRejected { .. }));
  }

  #[test]
  fn root_rejects_dotdot_traversal_in_raw_path() {
    let error = SafeProjectPath::from_facts(RootFacts {
      raw: Path::new("/srv/clarity/sub/.."),
      canonical: Path::new(ROOT),
      kind: EntryKind::Directory,
    })
    .expect_err("traversal");
    assert!(matches!(error, ClarityError::UnsafePathRejected { .. }));
  }

  #[test]
  fn export_accepts_new_regular_file_under_root() {
    let canonical = Path::new("/srv/clarity/export.jsonl");
    let parent = Path::new(ROOT);
    assert!(SafeExportPath::from_facts(&root(), base_export(canonical, parent)).is_ok());
  }

  #[test]
  fn export_rejects_dotdot_traversal_in_raw_path() {
    let canonical = Path::new("/srv/clarity/export.jsonl");
    let parent = Path::new(ROOT);
    let facts = ExportFacts {
      raw: Path::new("/srv/clarity/../escape.jsonl"),
      ..base_export(canonical, parent)
    };
    assert!(SafeExportPath::from_facts(&root(), facts).is_err());
  }

  #[test]
  fn export_rejects_non_regular_target() {
    let canonical = Path::new("/srv/clarity/export.jsonl");
    let parent = Path::new(ROOT);
    for kind in [EntryKind::Directory, EntryKind::Other] {
      let facts = ExportFacts {
        target_kind: Some(kind),
        ..base_export(canonical, parent)
      };
      assert!(
        SafeExportPath::from_facts(&root(), facts).is_err(),
        "{kind:?}"
      );
    }
  }

  #[test]
  fn export_rejects_path_outside_root() {
    let canonical = Path::new("/tmp/escape.jsonl");
    let parent = Path::new("/tmp");
    assert!(SafeExportPath::from_facts(&root(), base_export(canonical, parent)).is_err());
  }

  #[test]
  fn export_rejects_parent_that_cannot_be_stat_ed() {
    let canonical = Path::new("/srv/clarity/missing/export.jsonl");
    let parent = Path::new("/srv/clarity/missing");
    let facts = ExportFacts {
      parent_kind: None,
      ..base_export(canonical, parent)
    };
    assert!(SafeExportPath::from_facts(&root(), facts).is_err());
  }

  #[test]
  fn export_rejects_parent_that_is_not_a_directory() {
    let canonical = Path::new("/srv/clarity/file/export.jsonl");
    let parent = Path::new("/srv/clarity/file");
    let facts = ExportFacts {
      parent_kind: Some(EntryKind::RegularFile),
      ..base_export(canonical, parent)
    };
    assert!(SafeExportPath::from_facts(&root(), facts).is_err());
  }

  #[test]
  fn export_rejects_world_writable_parent() {
    let canonical = Path::new("/srv/clarity/ww/export.jsonl");
    let parent = Path::new("/srv/clarity/ww");
    let facts = ExportFacts {
      parent_world_writable: true,
      ..base_export(canonical, parent)
    };
    assert!(SafeExportPath::from_facts(&root(), facts).is_err());
  }
}

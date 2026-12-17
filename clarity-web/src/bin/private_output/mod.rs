//! Request private modes at creation, even under a parent's default ACL.

use std::{
  fs::{OpenOptions, Permissions},
  os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

pub(super) fn tempdir_builder() -> tempfile::Builder<'static, 'static> {
  let mut builder = tempfile::Builder::new();
  builder.permissions(Permissions::from_mode(0o700));
  builder
}

pub(super) fn file_options() -> OpenOptions {
  let mut options = OpenOptions::new();
  options.write(true).mode(0o600);
  options
}

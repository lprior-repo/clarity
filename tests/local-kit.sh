#!/bin/sh
# Build the pinned offline archive, then run the Rust relocation test against it.
set -eu
umask 077
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
work=$(mktemp -d)
moon run clarity-web:build --updateCache
scripts/package-local "$work/kit.tar.gz"
CLARITY_TEST_ARCHIVE="$work/kit.tar.gz" moon run clarity-web:test --updateCache -- --test local_kit
echo "Verified archive: $work/kit.tar.gz"

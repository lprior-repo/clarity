#!/bin/sh
# Run after committing source changes. CUE and its license must match the bundled version.
set -eu
umask 077
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
"$root/scripts/package-local" "$work/kit.tar.gz"
mkdir "$work/new home" "$work/unpacked kit"
tar -xzf "$work/kit.tar.gz" -C "$work/unpacked kit"
cd "$work/unpacked kit/clarity-local"
sha256sum -c SHA256SUMS
kit="$PWD/clarity"
cd "$work"
unset CLARITY_BIN CLARITY_FJALL_ROOT XDG_DATA_HOME
export HOME="$work/new home"
export PATH=/usr/bin:/bin
"$kit" --json sessions list | python3 -c 'import json,sys;assert json.load(sys.stdin)["data"]["sessions"] == []'
printf 'Build a small Rust CLI\n/pause\n' | "$kit" plan --output "$work/saved plan" >pause.log
python3 - <<'CHECK'
from pathlib import Path
import shlex
resume = shlex.split(Path("pause.log").read_text().splitlines()[0].removeprefix("Resume with "))
assert resume[-2:] == ["--output", str(Path.cwd() / "saved plan")]
CHECK
sid=$("$kit" --json sessions list | python3 -c 'import json,sys;print(json.load(sys.stdin)["data"]["sessions"][0]["session_id"])')
python3 - <<'PY' | "$kit" plan --resume "$sid" --output "$work/saved plan" >resume.log
print("A private test answer\n" * 13, end="")
print("The CLI shall persist each answer.")
print("When interrupted, the CLI shall retain progress.")
print("If saving fails, the CLI shall not report success.")
PY
"$kit" review "$work/saved plan" >review.json || test "$?" -eq 4
python3 - <<'PY'
import json
with open('review.json') as f:
    data = json.load(f)
assert len(data['reviewers']) == 6 and data['release_ready'] is False
PY
test -f "$work/saved plan/bead.json"
test -d "$HOME/.local/share/clarity/fjall"
# Headless jobs may have an explicit database root and no login home.
env -i PATH=/usr/bin:/bin CLARITY_FJALL_ROOT="$HOME/.local/share/clarity/fjall" \
  "$kit" review "$work/saved plan" >headless.json || test "$?" -eq 4
cmp review.json headless.json
printf '15\nThe CLI shall retain every accepted answer after a restart.\n' | \
  "$kit" plan --resume "$sid" --revise --output "$work/revised" >revision.log
grep -q 'Write one testable requirement' revision.log
"$kit" review "$work/revised" >revised.json || test "$?" -eq 4
"$kit" review "$work/saved plan" >original.json || test "$?" -eq 4
cmp review.json original.json
python3 - <<'PY'
import json
from pathlib import Path
old = json.loads(Path("original.json").read_text())
new = json.loads(Path("revised.json").read_text())
assert old["session_id"] != new["session_id"]
assert old["bundle_hash"] != new["bundle_hash"]
assert old["event_prefix_hash"] != new["event_prefix_hash"]
PY
echo "Relocated kit passed in $work"
echo "Verified archive: $work/kit.tar.gz"

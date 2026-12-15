"""Check plan interruption semantics and source provenance of packaged kits."""
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class Workflow(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)
        self.output = self.work / "someone's draft"
        self.env = dict(os.environ, CLARITY_FJALL_ROOT=str(self.work / "db"),
                        CLARITY_BIN=str(ROOT / "target/debug/clarity-web"))
        self.env.pop("CLARITY_PLAN_LAUNCHER", None)

    def plan(self, text, *args):
        return subprocess.run([ROOT / "scripts/clarity-plan", *args, "--output", self.output],
                              input=text, text=True, capture_output=True, env=self.env, timeout=20)

    def test_pause_preserves_output(self):
        result = self.plan("Draft proposal\n/pause\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        resume = shlex.split(result.stdout.splitlines()[0].removeprefix("Resume with "))
        self.assertEqual(resume[-2:], ["--output", str(self.output)])
        self.assertEqual(Path(resume[0]).resolve(), ROOT / "scripts/clarity-plan")
        self.assertFalse(self.output.exists())

    def test_eof_is_incomplete(self):
        result = self.plan("Truncated input\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--resume", result.stdout)
        self.assertFalse(self.output.exists())

    def test_uncertain_commit_reports_session_and_recovery(self):
        cli = self.work / "cli"
        cli.write_text("""#!/bin/sh
echo '{"session_id":"new-revision","error":{"message":"Sync failed","error_code":"CommitOutcomeUnknown","remediation":"Inspect the session head before retrying."}}' >&2
exit 7
""")
        cli.chmod(0o700)
        self.env["CLARITY_BIN"] = str(cli)
        result = self.plan("")
        self.assertEqual(result.returncode, 7)
        self.assertIn("new-revision", result.stderr)
        self.assertIn("Inspect the session head before retrying.", result.stderr)

    def test_package_rebuilds_pinned_checkout(self):
        checkout = self.work / "source"
        subprocess.run(["git", "clone", "-q", "--local", "--shared", ROOT, checkout], check=True)
        shutil.copyfile(ROOT / "scripts/package-local", checkout / "scripts/package-local")
        stale = checkout / "target/debug/clarity-web"
        stale.parent.mkdir(parents=True)
        stale.write_text("outdated")
        script = checkout / "scripts/clarity-plan"
        clean = script.read_bytes()
        script.write_text("uncommitted")
        moon = self.work / "moon"
        moon.write_text("""#!/bin/sh
set -eu
test "$1" = run
test "$2" = clarity-web:build
mkdir -p target/debug
git rev-parse HEAD > target/debug/clarity-web
chmod +x target/debug/clarity-web
""")
        moon.chmod(0o700)
        archive = self.work / "kit.tar.gz"
        env = dict(self.env, PATH=str(self.work) + os.pathsep + os.environ["PATH"])
        cue = self.work / "cue.tar.gz"
        with tarfile.open(cue, "w:gz") as files:
            files.add(moon, arcname="cue")
            files.add(moon, arcname="LICENSE")
        subprocess.run([checkout / "scripts/package-local", archive, "--cue-archive", cue],
                       check=True, env=env, timeout=30)
        with tarfile.open(archive) as kit:
            self.assertEqual(kit.extractfile("clarity-local/bin/clarity-web").read(),
                             kit.extractfile("clarity-local/SOURCE_REVISION").read())
            self.assertEqual(kit.extractfile("clarity-local/scripts/clarity-plan").read(), clean)
        self.assertEqual(stale.read_text(), "outdated")


if __name__ == "__main__":
    unittest.main()

"""Check that the generated task preserves the approved requirement semantics."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "target/debug/clarity-web"


def run(*args, answer=""):
    result = subprocess.run([CLI, "--json", *args], input=answer, capture_output=True,
                            text=True, timeout=15)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def vet(bead, definition="#ClarityEnhancedBead"):
    path = Path(tmp) / "bead.json"
    path.write_text(json.dumps(bead))
    result = subprocess.run(["cue", "vet", ROOT / "schemas/enhanced-bead.cue", path,
                             "-d", definition, "-c"], capture_output=True, timeout=15)
    return result.returncode == 0


with tempfile.TemporaryDirectory() as tmp:
    os.environ["CLARITY_FJALL_ROOT"] = str(Path(tmp) / "db")
    sid = run("interview", "start", "--profile", "rust-cli")["session_id"]
    answers = ["Plan a persistent task tracker."] * 14
    answers[8] = "The user starts a terminal."
    answers[12] = "Disk full. Retry after freeing space."
    answers += [
        "The service shall require authentication for every request.",
        "When saving finishes, but only after sync, the CLI shall report success.",
        "If a version is stale, even during retries, the worker shall not overwrite the answer.",
    ]
    for seq, answer in enumerate(answers, 1):
        run("interview", "answer", sid, "--expected-seq", str(seq), answer=answer)
    bead = run("beads", "generate", sid)["data"]["beads"][0]
    ears = bead["ears_requirements"]
    event = ears["event_driven"][0]
    unwanted = ears["unwanted"][0]
    assert event["trigger"] == "WHEN saving finishes, but only after sync"
    assert event["actor"] == "the CLI"
    assert unwanted["condition"] == "IF a version is stale, even during retries"
    assert unwanted["actor"] == "the worker"
    assert ears["ubiquitous_actors"] == ["The service"]
    tests = bead["acceptance_tests"]
    assert tests["happy_paths"][0]["when"] == event["trigger"]
    error = tests["error_paths"][0]
    assert error["when"] == unwanted["condition"]
    assert error["real_input"] is None
    assert "expected_error" not in error
    for section in ("acceptance_tests", "e2e_tests", "ears_requirements", "inversions"):
        assert "Disk full" not in json.dumps(bead[section])
    assert "Disk full" in json.dumps(bead["research_requirements"])
    assert bead["contracts"]["preconditions"]["auth_required"] is None
    assert vet(bead)
    assert not vet(bead, "#ValidBead")
    bead["clarifications"]["clarification_status"] = "RESOLVED"
    assert not vet(bead)
    for paths in tests.values():
        paths[0]["real_input"] = "confirmed fixture"
    assert not vet(bead)
    bead["contracts"]["preconditions"]["auth_required"] = True
    assert vet(bead)
    assert vet(bead, "#ValidBead")

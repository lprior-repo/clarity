"""Black box acceptance test. Run after moon run clarity-web:build."""
import hashlib
import json
from pathlib import Path
import os
import subprocess
import tempfile

binary = Path(__file__).resolve().parents[1] / "target/debug/clarity-web"


def run(*args, answer="", code=0):
    result = subprocess.run([binary, "--json", *args], input=answer, text=True,
                            capture_output=True, timeout=15, check=False)
    assert result.returncode == code, (args, result.stderr, result.stdout)
    return json.loads(result.stderr if code else result.stdout)


with tempfile.TemporaryDirectory() as root:
    os.environ["CLARITY_FJALL_ROOT"] = root
    start = run("interview", "start", "--profile", "rust-cli")
    sid = start["session_id"]
    assert start["data"]["question"]
    assert run("sessions", "list")["data"]["sessions"][0]["session_id"] == sid
    run("interview", "abort", "absent", code=7)
    run("interview", "answer", sid, answer="   ", code=2)
    run("gates", "run", sid, code=4)
    run("spec", "compile", sid, code=4)
    run("beads", "generate", sid, code=4)
    requirements = ["The CLI shall save the plan.",
                    "When resumed, the CLI shall display the next question.",
                    "If saving fails, the CLI shall not report success."]
    risks = " | ".join([
        "technical: Two terminals could save 2 conflicting answers because the database lock expires before commit.",
        "adoption: Developers might ignore warnings because the CLI only shows them after the session ends.",
        "resources: Replaying 10000 answers on every write could exceed the memory budget for small machines.",
    ])
    value = " | ".join([
        "Prevent 2 simultaneous submissions from saving answers under the wrong question.",
        "The developer immediately sees a clear message identifying the stale question.",
        "A local interview using 2 concurrent terminals reproduced the issue reliably.",
        "The team can build this using the existing database sequence checks.",
    ])
    for i in range(17):
        before = run("interview", "resume", sid)
        if i == 14:
            gates = {g["gate_id"]: g for g in before["data"]["gates"]}
            assert gates["hole-punching"]["passed"] and not gates["ears"]["passed"]
        if i == 1:
            conflict = run("interview", "answer", sid, "--expected-seq", "1", answer="stale", code=3)
            assert conflict["error"]["error_code"] == "StaleQuestion"
            assert run("interview", "status", sid)["last_seq"] == 2
        assert before["last_seq"] == i + 1 and before["data"]["question"]
        answer = f"Private example {i} for planning" if i < 14 else requirements[i - 14]
        if i == 2:
            answer = risks
            run("interview", "answer", sid, answer="technical: one | invalid: two | adoption: three", code=2)
        if i == 6:
            answer = value
            run("interview", "answer", sid, answer="a | b | c", code=2)
        if i >= 14:
            run("interview", "answer", sid, answer="Vague", code=2)
        run("interview", "answer", sid, answer=answer)
    run("interview", "answer", sid, answer="extra", code=3)
    run("gates", "run", sid, code=4)
    report = run("gates", "run", sid, "--draft")["data"]
    assert report["release_ready"] is False
    checked = {g["gate_id"]: g for g in report["gates"]}
    assert checked["antithesis"]["passed"] and checked["vorp"]["passed"]
    assert report["assessment"]["vorp"]["score"] >= 0.75
    assert len(report["assessment"]["risks"]) == 3
    assert "conflicting answers" not in str(report)
    for gate in ("hole-punching", "ears"):
        assert checked[gate]["passed"]
        assert len(set(checked[gate]["evidence_event_ids"])) == 3
    assert run("interview", "status", sid)["data"]["gates"] == report["gates"]
    draft = run("spec", "compile", sid)
    assert draft["state"] != "SpecComplete"
    assert len(draft["data"]["kirk"]["sections"]) == 16
    assert [r["text"] for r in draft["data"]["spec"]["requirements"]] == requirements
    assert draft["data"]["spec"]["gate_results"] == report["gates"]
    assert draft["data"]["kirk"]["sections"][-1]["metadata"]["gate_results"] == report["gates"]
    assert draft == run("spec", "compile", sid)
    generated = run("beads", "generate", sid)
    assert generated == run("beads", "generate", sid)
    data = generated["data"]
    assert data["draft"] and data["count"] == 1 and generated["state"] != "SpecComplete"
    bead = data["beads"][0]
    assert [bead["id"]] == data["bead_artifact_ids"]
    schema = binary.parents[2] / "schemas/enhanced-bead.cue"
    assert data["schema_hash"] == "sha256:" + hashlib.sha256(schema.read_bytes()).hexdigest()
    canonical = json.dumps({"bead": bead, "schema_hash": data["schema_hash"]},
                           separators=(",", ":"), sort_keys=True, ensure_ascii=False)
    assert data["content_hash"] == "sha256:" + hashlib.sha256(canonical.encode()).hexdigest()
    human = subprocess.run([binary, "beads", "generate", sid], capture_output=True,
                           text=True, check=True, timeout=15)
    assert all(r in human.stdout for r in requirements)
    assert bead["clarifications"]["clarification_status"] == "HAS_OPEN_QUESTIONS"
    assert bead["bead_evidence"][0]["evidence_event_ids"] == checked["interview-coverage"]["evidence_event_ids"]
    assert bead["ears_requirements"]["unwanted"][0]["shall_not"] == "THE SYSTEM SHALL NOT report success."
    assert bead["e2e_tests"]["pipeline_test"]["execute"]["command"] == "moon run :test"
    run("beads", "emit", sid, code=9)
    export = run("interview", "export", sid)["data"]
    assert Path(export["export_path"]).parent == Path(root)
    lines = Path(export["export_path"]).read_text().splitlines()
    assert len(lines) == 18 and "Private example" not in str(lines)
    run("interview", "export", sid, "--raw", code=9)
    run("interview", "abort", sid)
    run("interview", "abort", sid, code=3)
    run("interview", "resume", sid, code=3)
    run("spec", "compile", sid, code=3)
    run("beads", "generate", sid, code=3)
    assert run("interview", "status", sid)["state"] == "Aborted"

    runner = binary.parents[2] / "scripts" / "clarity-plan"
    env = dict(os.environ, CLARITY_BIN=str(binary))
    pause = subprocess.run([runner], env=env, text=True, input="A CLI project\n",
                           capture_output=True, timeout=15, check=True)
    active = run("sessions", "list")["data"]["sessions"][0]["session_id"]
    assert active in pause.stdout and run("interview", "status", active)["last_seq"] == 2
    finished = subprocess.run([runner, "--resume", active], env=env, text=True,
                              input="Example answer\n" * 13 + "\n".join(requirements) + "\n",
                              capture_output=True, timeout=30, check=True)
    assert "The CLI shall save the plan." in finished.stdout
    unscored = run("interview", "status", active)["data"]["assessment"]
    assert unscored["risks"] is None and unscored["vorp"] is None
    destination = Path(root) / "private-plan"
    result = subprocess.run([runner, "--resume", active, "--output", destination], env=env,
                            capture_output=True, text=True, timeout=30, check=True)
    assert len(json.loads((destination / "kirk.json").read_text())["sections"]) == 16
    assert len(json.loads((destination / "spec.json").read_text())["requirements"]) == 3
    saved_bead = json.loads((destination / "bead.json").read_text())
    assert saved_bead == run("beads", "generate", active)["data"]["beads"][0]
    assert saved_bead["id"] != bead["id"]
    saved = json.loads((destination / "assessment.json").read_text())
    assert saved["session_id"] == active and saved["data"]["assessment"] == unscored
    assert "The CLI shall" not in result.stdout
    duplicate = subprocess.run([runner, "--resume", active, "--output", destination], env=env,
                               capture_output=True, text=True, timeout=30, check=False)
    assert duplicate.returncode != 0

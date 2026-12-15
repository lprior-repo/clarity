"""Black box acceptance test. Run after moon run clarity-web:build."""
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
    requirements = ["The CLI shall save the plan.",
                    "When resumed, the CLI shall display the next question.",
                    "If saving fails, the CLI shall not report success."]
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
        if i >= 14:
            run("interview", "answer", sid, answer="Vague", code=2)
        run("interview", "answer", sid, answer=answer)
    run("interview", "answer", sid, answer="extra", code=3)
    run("gates", "run", sid, code=4)
    report = run("gates", "run", sid, "--draft")["data"]
    assert report["release_ready"] is False
    checked = {g["gate_id"]: g for g in report["gates"]}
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
    export = run("interview", "export", sid)["data"]
    assert Path(export["export_path"]).parent == Path(root)
    lines = Path(export["export_path"]).read_text().splitlines()
    assert len(lines) == 18 and "Private example" not in str(lines)
    run("interview", "export", sid, "--raw", code=9)
    run("interview", "abort", sid)
    run("interview", "abort", sid, code=3)
    run("interview", "resume", sid, code=3)
    run("spec", "compile", sid, code=3)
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
    destination = Path(root) / "private-plan"
    result = subprocess.run([runner, "--resume", active, "--output", destination], env=env,
                            capture_output=True, text=True, timeout=30, check=True)
    assert len(json.loads((destination / "kirk.json").read_text())["sections"]) == 16
    assert len(json.loads((destination / "spec.json").read_text())["requirements"]) == 3
    assert "The CLI shall" not in result.stdout
    duplicate = subprocess.run([runner, "--resume", active, "--output", destination], env=env,
                               capture_output=True, text=True, timeout=30, check=False)
    assert duplicate.returncode != 0

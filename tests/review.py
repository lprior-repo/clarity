"""Exercise saved bundle and report verification without a provider."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
scripts = ROOT / "scripts"


def review(*args, code=4):
    result = subprocess.run([scripts / "clarity-review", bundle, *args],
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == code, (result.stdout, result.stderr)
    return json.loads(result.stdout)


with tempfile.TemporaryDirectory() as tmp:
    os.environ["CLARITY_FJALL_ROOT"] = str(Path(tmp) / "db")
    bundle = Path(tmp) / "bundle"
    answers = ["Private local example"] * 14 + [
        "The CLI shall preserve local drafts.",
        "When resumed, the CLI shall show progress.",
        "If saving fails, the CLI shall not report success."]
    subprocess.run([scripts / "clarity-plan", "--output", bundle], check=True,
                   input="\n".join(answers) + "\n", text=True, capture_output=True, timeout=30)
    initial = review()
    assert len(initial["reviewers"]) == 6 and not initial["release_ready"]
    assert "Private local example" not in str(initial)
    assert initial == review()
    spec = bundle / "spec.json"
    original = spec.read_bytes()
    spec.write_bytes(original.replace(b"preserve", b"replace"))
    assert review(code=5)["error"] == "ArtifactMismatch"
    spec.write_bytes(original)
    req_id = json.loads(original)["requirements"][0]["evidence_event_ids"][0]
    slot = initial["reviewers"]["wardley"]
    report = dict(reviewer="wardley", verdict="Pass", confidence=0.9, warnings=[],
                  blocking_findings=[], required_questions=[], required_gate_rechecks=[],
                  reviewed_event_prefix_hash=initial["event_prefix_hash"],
                  pass_claims=[dict(gate_id=category, claim="Reviewed the evidence for this category.",
                                    evidence_event_ids=[ids[0]])
                               for category, ids in slot["evidence"].items() if ids])
    assert len(report["pass_claims"]) == 4
    source = Path(tmp) / "review.json"

    def submit(data):
        source.write_text(json.dumps(dict(bundle_hash=initial["bundle_hash"], report=data)))
        return review("--report", source)["reviewers"]["wardley"]["status"]

    assert submit(report) == "evidence_checked"

    def reject_incomplete(data):
        source.write_text(json.dumps(dict(bundle_hash=initial["bundle_hash"], report=data)))
        assert review("--report", source, code=5)["error"] == "InvalidReport"

    for key in ("warnings", "blocking_findings", "pass_claims", "required_questions",
                "required_gate_rechecks"):
        reject_incomplete({k: v for k, v in report.items() if k != key})
    reject_incomplete(dict(report, warnings=[dict(warning_id="warning", claim="No evidence")]))
    source.write_text(json.dumps(dict(bundle_hash="sha256:" + "0"*64, report=report)))
    assert review("--report", source)["reviewers"]["wardley"]["status"] == "stale"
    finding = dict(finding_id="missing-alternative", claim="Alternative needs confirmation.",
                   gate_ids=["build-buy"], evidence_event_ids=slot["evidence"]["build-buy"])
    failed = dict(report, verdict="Fail", pass_claims=[], blocking_findings=[finding])
    for key in ("gate_ids", "evidence_event_ids"):
        partial = {k: v for k, v in finding.items() if k != key}
        reject_incomplete(dict(failed, blocking_findings=[partial]))
    assert submit(failed) == "invalid_failure"
    evidence = slot["evidence"]
    ids = [evidence["user-value"][0], evidence["commodity-boundaries"][-1]]
    multi = dict(finding, gate_ids=["user-value", "commodity-boundaries"],
                 evidence_event_ids=ids, required_questions=["Which boundaries apply?"])
    assert submit(dict(failed, blocking_findings=[multi])) == "repair_requested"
    for bad_ids in (ids[:1], ids + [req_id], ids + ids):
        invalid = dict(multi, evidence_event_ids=bad_ids)
        assert submit(dict(failed, blocking_findings=[invalid])) == "invalid_evidence"
    terminal = dict(multi, unrecoverable=True, required_questions=[])
    assert submit(dict(failed, confidence=0.74, blocking_findings=[terminal])) == "unrecoverable"
    assert review("--report", source)["reviewers"]["wardley"]["confidence"] == 0.74
    assert review("--report", source)["reviewers"]["wardley"]["low_confidence"] is True
    unsupported = dict(terminal, evidence_event_ids=[req_id])
    assert submit(dict(failed, confidence=0.74, blocking_findings=[unsupported])) == "invalid_evidence"
    assert submit(dict(failed, required_questions=["What alternative was considered?"])) == "repair_requested"
    assert submit(dict(failed, blocking_findings=[dict(finding, unrecoverable=True)])) == "unrecoverable"
    assert submit(dict(report, confidence=0.74)) == "low_confidence"
    assert submit(dict(report, reviewed_event_prefix_hash="sha256:"+"0"*64)) == "stale"
    assert submit(dict(report, pass_claims=report["pass_claims"][:-1])) == "missing_categories"
    assert submit(dict(report, required_questions=["Which alternative?"])) == "repair_requested"
    report["pass_claims"][0]["evidence_event_ids"] = [req_id]
    assert submit(report) == "invalid_evidence"
    assert review("--report", source, "--report", source, code=5)["error"] == "DuplicateReviewer"
    source.write_text('{"report":')
    assert review("--report", source, code=5)["error"] == "InvalidReport"
    pack = Path(tmp) / "reviewers"
    assert review("--prepare", pack) == initial
    assert len(list(pack.glob("*.json"))) == 6
    for role, fields in initial["reviewers"].items():
        packet = (pack / f"{role}.json").read_text()
        assert "Private local example" not in packet
        rubric = json.loads(packet)
        assert rubric["reviewer"] == role
        assert rubric["eligible_event_ids"] == fields["evidence"]
        assert rubric["bundle_hash"] == initial["bundle_hash"]
        assert "verdict" not in rubric and "report_hash" not in rubric
    assert review("--prepare", pack, code=5)["error"] == "OutputExists"
    assert initial["reviewers"]["sre"]["unavailable"]
    assert initial["reviewers"]["security"]["unavailable"]

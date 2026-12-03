"""Revert only the note and worker implementations; keep the current guard APIs and tests."""

import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


BASE = "6ecb00eba17b78504db510d0e5692d6a5de807f3"
PATHS = ["crates/ai/src/rebuild/notes.rs", "crates/ai/src/rebuild/mod.rs"]
TESTS = [
    ("rebuild::tests::note_receipt::a_stale_acknowledgement_cannot_restore_an_older_language_request", "a retired or replaced receipt cannot apply its old language request"),
    ("rebuild::tests::note_receipt::a_stale_acknowledgement_preserves_a_new_delivery_of_the_same_note", "the earlier delivery cannot retire its successor's receipt"),
    ("rebuild::notes::recovery_batch_tests::a_failed_carried_batch_preserves_both_original_waiting_copies", "failed recovery must retain the original pending copy"),
    ("rebuild::notes::recovery_batch_tests::ordinary_recovery_preserves_different_waiting_copies_before_any_cleanup", "restart must retain conflicting delivery metadata for reconciliation"),
    ("rebuild::notes::claim_tests::hook_preflight_validates_answers_before_claiming_any_note", "invalid answers must be rejected before hook delivery"),
]


def require(value, message):
    if not value:
        raise RuntimeError(message)


def test_hashes():
    paths = subprocess.check_output(["git", "ls-files", "*.rs"], text=True).splitlines()
    result = {}
    for name in paths:
        path = Path(name)
        if "test" in path.name or "tests" in path.parts:
            result[name] = hashlib.sha256(path.read_bytes()).hexdigest()
    notes = Path(PATHS[0]).read_bytes()
    marker = b"#[cfg(test)]\nmod tests"
    require(notes.count(marker) == 1, "expected one existing inline note test module")
    result["notes.rs:inline-tests"] = hashlib.sha256(notes[notes.index(marker):]).hexdigest()
    return result


def run_test(name, expected, negative):
    command = ["cargo", "test", "--locked", "-p", "craft-anything-ai", "--lib", name, "--", "--exact", "--nocapture"]
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", timeout=1800)
    print(result.stdout, flush=True)
    if negative:
        runtime = result.returncode == 101 and "test result: FAILED. 0 passed; 1 failed; 0 ignored;" in result.stdout
        runtime = runtime and name + " ... FAILED" in result.stdout
        panics = re.findall(r"thread [^\n]*panicked at [^\n]*\n([^\n]*)", result.stdout)
        matching = bool(panics) and expected in panics[0]
        report = {"test": name, "returncode": result.returncode, "single_runtime_failure": runtime, "first_panic": panics[0] if panics else None, "expected_first_panic": matching}
        report["passed"] = runtime and matching
    else:
        passed = result.returncode == 0 and "test result: ok. 1 passed; 0 failed; 0 ignored;" in result.stdout and name + " ... ok" in result.stdout
        report = {"test": name, "returncode": result.returncode, "passed": passed}
    print("NEGATIVE_CONTROL_INVOCATION" if negative else "RESTORED_POSITIVE_INVOCATION", json.dumps(report), flush=True)
    return report


def main():
    require(sys.argv[1:] == ["ai"], "expected ai control group")
    originals = {name: Path(name).read_bytes() for name in PATHS}
    unchanged_tests = test_hashes()
    reports = []
    restored = []
    try:
        for name in PATHS:
            previous = subprocess.check_output(["git", "show", BASE + ":" + name])
            if name.endswith("/notes.rs"):
                marker = b"#[cfg(test)]\nmod tests"
                require(previous.count(marker) == 1, "baseline inline note test module missing")
                previous = previous[:previous.index(marker)] + originals[name][originals[name].index(marker):]
            Path(name).write_bytes(previous)
        require(test_hashes() == unchanged_tests, "production reversion changed regression bytes")
        print("NEGATIVE_CONTROL_BASE", BASE, json.dumps(PATHS), "only these two production files reverted; current guard APIs and regression bytes retained", flush=True)
        subprocess.run(["git", "diff", "--no-ext-diff", "--stat"], check=True)
        for name, expected in TESTS:
            reports.append(run_test(name, expected, True))
    finally:
        for name, data in originals.items():
            Path(name).write_bytes(data)
        require(all(Path(name).read_bytes() == data for name, data in originals.items()), "source not restored byte for byte")
        require(test_hashes() == unchanged_tests, "test bytes changed after restoration")
        subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
        print("NEGATIVE_CONTROL_RESTORATION", "source restored byte for byte", flush=True)
    for name, expected in TESTS:
        restored.append(run_test(name, expected, False))
    passed = len(reports) == len(TESTS) and all(r["passed"] for r in reports + restored)
    print("NEGATIVE_CONTROL_COMPLETE", json.dumps({"baseline": BASE, "reverted_production_paths": PATHS, "negative": reports, "restored_positive": restored, "passed": passed}), flush=True)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())

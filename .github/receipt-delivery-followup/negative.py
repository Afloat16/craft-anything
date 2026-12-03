"""Revert only the two engine production prefixes; retain all current regression bytes."""

import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


BASE = "877b89c2325525db5c6536459fefbe76e77959fb"
PATHS = ["crates/engine/src/questions.rs", "crates/engine/src/workspace.rs"]
MARKER = b"#[cfg(test)]\nmod tests"
TESTS = [
    ("questions::tests::adding_a_question_preserves_history_when_the_file_cannot_be_read", "adding a question must fail when the existing questions cannot be read"),
    ("questions::tests::marking_questions_reports_read_failure_and_preserves_history", "marking a question must fail when the existing questions cannot be read"),
    ("workspace::tests::a_failed_person_edit_keeps_memory_and_external_manifest_changes", "a failed edit must not publish unsaved values in memory"),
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
    for name in PATHS:
        contents = Path(name).read_bytes()
        require(contents.count(MARKER) == 1, name + ": expected one existing inline test module")
        result[name + ":inline-tests"] = hashlib.sha256(contents[contents.index(MARKER):]).hexdigest()
    return result


def clean_diff():
    subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
    subprocess.run(["git", "diff", "--cached", "--exit-code", "--no-ext-diff"], check=True)


def run_test(name, expected, negative):
    command = ["cargo", "test", "--locked", "-p", "craft-anything-engine", "--lib", name, "--", "--exact", "--nocapture"]
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", timeout=1800)
    print(result.stdout, flush=True)
    summaries = re.findall(r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", result.stdout, re.MULTILINE)
    outcomes = re.findall(r"^test (\S+) \.\.\. (ok|FAILED)$", result.stdout, re.MULTILINE)
    if negative:
        runtime = result.returncode == 101 and summaries == [("FAILED", "0", "1", "0")] and outcomes == [(name, "FAILED")]
        panics = re.findall(r"thread [^\n]*panicked at [^\n]*\n([^\n]*)", result.stdout)
        matching = bool(panics) and expected in panics[0]
        report = {"test": name, "returncode": result.returncode, "single_runtime_failure": runtime, "first_panic": panics[0] if panics else None, "expected_first_panic": matching}
        report["passed"] = runtime and matching
    else:
        passed = result.returncode == 0 and summaries == [("ok", "1", "0", "0")] and outcomes == [(name, "ok")]
        report = {"test": name, "returncode": result.returncode, "passed": passed}
    print("NEGATIVE_CONTROL_INVOCATION" if negative else "RESTORED_POSITIVE_INVOCATION", json.dumps(report), flush=True)
    return report


def main():
    require(sys.argv[1:] == ["engine"], "expected engine control group")
    require(sys.platform.startswith("linux"), "these scoped negative controls run on Linux")
    clean_diff()
    originals = {name: Path(name).read_bytes() for name in PATHS}
    unchanged_tests = test_hashes()
    reports = []
    restored = []
    negative_error = None
    try:
        for name in PATHS:
            previous = subprocess.check_output(["git", "show", BASE + ":" + name])
            require(previous.count(MARKER) == 1, name + ": baseline inline test module missing")
            current = originals[name]
            require(current.count(MARKER) == 1, name + ": current inline test module missing")
            replacement = previous[:previous.index(MARKER)] + current[current.index(MARKER):]
            Path(name).write_bytes(replacement)
        require(test_hashes() == unchanged_tests, "production reversion changed regression bytes")
        print("NEGATIVE_CONTROL_BASE", BASE, json.dumps(PATHS), "only these production prefixes reverted; every current inline test byte retained", flush=True)
        subprocess.run(["git", "diff", "--no-ext-diff", "--stat"], check=True)
        for name, expected in TESTS:
            reports.append(run_test(name, expected, True))
        require(test_hashes() == unchanged_tests, "regression bytes changed during negative controls")
    except Exception as error:
        negative_error = type(error).__name__ + ": " + str(error)
        print("NEGATIVE_CONTROL_ERROR", negative_error, flush=True)
    finally:
        for name, data in originals.items():
            Path(name).write_bytes(data)
        require(all(Path(name).read_bytes() == data for name, data in originals.items()), "source not restored byte for byte")
        require(test_hashes() == unchanged_tests, "test bytes changed after restoration")
        clean_diff()
        print("NEGATIVE_CONTROL_RESTORATION", "source restored byte for byte; test hashes unchanged; tracked and index diffs clean", flush=True)
    for name, expected in TESTS:
        restored.append(run_test(name, expected, False))
    require(all(Path(name).read_bytes() == data for name, data in originals.items()), "source changed during restored positive tests")
    require(test_hashes() == unchanged_tests, "test bytes changed during restored positive tests")
    clean_diff()
    passed = negative_error is None and len(reports) == len(TESTS) and len(restored) == len(TESTS) and all(r["passed"] for r in reports + restored)
    summary = {"baseline": BASE, "reverted_production_paths": PATHS, "negative": reports, "restored_positive": restored, "test_hashes_unchanged": True, "source_restored_byte_for_byte": True, "git_diff_clean": True, "passed": passed}
    if negative_error is not None:
        summary["error"] = negative_error
    print("NEGATIVE_CONTROL_COMPLETE", json.dumps(summary), flush=True)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())

"""Restore the previous begin path while preserving every regression byte."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


FEATURE_BASE = "3f38400a9dcb3074b2d555017e5a8b08a2347ea6"
NOTES = Path("crates/ai/src/rebuild/notes.rs")
TEST = "rebuild::notes::tests::starting_a_prepared_note_claims_its_matching_pending_copy"
EXPECTED_PANIC = "submission must consume its matching durable pending copy"
LABEL = "pending-copy-at-submit"


def require(value, message):
    if not value:
        raise RuntimeError(message)


def function_span(text, name):
    token = "fn " + name + "("
    require(text.count(token) == 1, "function must be unique: " + name)
    start = text.rfind("\n", 0, text.index(token)) + 1
    end = text.index("\n}", start) + 2
    return start, end


def tests_hash(text):
    marker = "#[cfg(test)]\nmod tests"
    require(marker in text, "missing inline test module")
    return hashlib.sha256(text[text.index(marker):].encode()).hexdigest()


require(len(sys.argv) == 2 and sys.argv[1] == "ai", "expected ai control group")
original = NOTES.read_bytes()
source = original.decode("utf-8")
test_hash = tests_hash(source)
start, end = function_span(source, "begin_prompt_with")
function = source[start:end]
old = "        if !take_for_prompt_locked(dir, &identity, origin)? {\n"
require(function.count(old) == 1, "negative anchor must be unique inside begin_prompt_with")
previous = function.replace(old,
    "        check_unsubmitted(dir, &identity, origin)?;\n"
    "        if regular_note_file(&read(dir, note.id))? {\n", 1)
patched = source[:start] + previous + source[end:]
baseline = subprocess.check_output(["git", "show", FEATURE_BASE + ":" + str(NOTES)], text=True, encoding="utf-8")
base_start, base_end = function_span(baseline, "begin_prompt_with")
require(previous == baseline[base_start:base_end], "negative begin path differs from the actual prior source")
require(tests_hash(patched) == test_hash, "regression bytes changed")
print("NEGATIVE_CONTROL_FEATURE_BASE", FEATURE_BASE, "tests-sha256", test_hash, flush=True)
report = {"label": LABEL, "package": "ai", "all_runtime_failures": False, "tests": []}
try:
    NOTES.write_text(patched, encoding="utf-8")
    print("NEGATIVE_CONTROL_DIFF_BEGIN", LABEL, flush=True)
    subprocess.run(["git", "diff", "--no-ext-diff", "--", str(NOTES)], check=True)
    print("NEGATIVE_CONTROL_DIFF_END", LABEL, flush=True)
    command = ["cargo", "test", "--locked", "-p", "craft-anything-ai", "--lib", TEST, "--", "--exact", "--nocapture"]
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
    print(result.stdout, flush=True)
    runtime_failure = result.returncode == 101 and re.search(r"test result: FAILED\. 0 passed; 1 failed; 0 ignored;", result.stdout) is not None
    runtime_failure = runtime_failure and (TEST + " ... FAILED") in result.stdout
    expected_panic = EXPECTED_PANIC in result.stdout
    observed = {"test": TEST, "single_runtime_failure": runtime_failure, "expected_panic_observed": expected_panic, "returncode": result.returncode}
    report["tests"].append(observed)
    report["all_runtime_failures"] = runtime_failure and expected_panic
    if not report["all_runtime_failures"]:
        report["error"] = "Expected one executed regression to fail on the unconsumed pending copy, not compilation, zero tests, or another assertion."
    print("NEGATIVE_CONTROL_INVOCATION", LABEL, json.dumps(observed), flush=True)
except Exception as error:
    report["error"] = str(error)
finally:
    NOTES.write_bytes(original)
    require(NOTES.read_bytes() == original and tests_hash(NOTES.read_text(encoding="utf-8")) == test_hash, "source and regression bytes were not restored")
    subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
    print("NEGATIVE_CONTROL_RESTORATION", LABEL, "source restored byte for byte", flush=True)
    print("NEGATIVE_CONTROL_RESULT", json.dumps(report), flush=True)

print("NEGATIVE_CONTROL_COMPLETE", json.dumps([report]), flush=True)
sys.exit(0 if len(report["tests"]) == 1 and report["all_runtime_failures"] and "error" not in report else 1)

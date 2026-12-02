"""Disable one corrected ownership boundary at a time; preserve all regression bytes."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


BASELINE = "6b1aac8a552b3918cc10acbf6c825c64b3ab63d2"
NOTES = Path("crates/ai/src/rebuild/notes.rs")
RUNS = Path("crates/ai/src/rebuild/runs.rs")
QUEUE = Path("crates/ai/src/rebuild/queued_request.rs")
OWNERSHIP_TESTS = Path("crates/ai/src/rebuild/notes_ownership_tests.rs")
LIFECYCLE_TESTS = Path("crates/ai/src/rebuild/lifecycle_followup_tests.rs")


def require(value, message):
    if not value:
        raise RuntimeError(message)


def function_span(text, name):
    token = "fn " + name + "("
    require(text.count(token) == 1, "function must be unique: " + name)
    start = text.rfind("\n", 0, text.index(token)) + 1
    end = text.index("\n}", start) + 2
    return start, end


def replace_function(text, name, replacement):
    start, end = function_span(text, name)
    return text[:start] + replacement + text[end:]


def replace_once(text, old, new):
    require(text.count(old) == 1, "negative anchor must be unique: " + old)
    return text.replace(old, new, 1)


def tests_hashes():
    hashes = {}
    for path in (NOTES, RUNS, QUEUE):
        text = path.read_text(encoding="utf-8")
        marker = "#[cfg(test)]\nmod tests"
        require(marker in text, "missing inline test module: " + str(path))
        hashes[str(path)] = hashlib.sha256(text[text.index(marker):].encode()).hexdigest()
    for path in (OWNERSHIP_TESTS, LIFECYCLE_TESTS):
        hashes[str(path)] = hashlib.sha256(path.read_bytes()).hexdigest()
    return hashes


def plan(source):
    # The old unlocked function is embedded from the precise preceding feature head.
    baseline_function = 'pub fn take_back(dir: &Path, id: u64) -> Result<bool, craft_anything_evidence::ToolError> {\n    if sending(dir, id).try_exists().map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))? {\n        return Err(craft_anything_evidence::ToolError::new(\n            craft_anything_evidence::ErrorCode::FileChanged,\n            "This note may already have reached the builder and cannot be taken back until its submission is checked.",\n        ));\n    }\n    let mut removed = false;\n    for path in [pending(dir, id), prompt(dir, id)] {\n        match std::fs::remove_file(&path) {\n            Ok(()) => removed = true,\n            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}\n            Err(error) => return Err(craft_anything_evidence::ToolError::io(path.display(), error)),\n        }\n    }\n    Ok(removed)\n}'
    without_lock = replace_function(source[NOTES], "take_back", baseline_function)
    without_withdrawal_guard = replace_function(
        source[NOTES], "check_not_withdrawn",
        "fn check_not_withdrawn(_dir: &Path, _identity: &Carried, _origin: Option<&Carried>) -> Result<(), ToolError> {\n    Ok(())\n}",
    )
    start, end = function_span(source[NOTES], "return_note_locked")
    returned = source[NOTES][start:end]
    without_slot_check = source[NOTES][:start] + replace_once(returned, "    check_slots(dir, &identity, Some(original))?;\n", "") + source[NOTES][end:]
    without_original = replace_once(source[NOTES], '"original": origins.original', '"original": serde_json::Value::Null')
    without_expected = replace_once(source[RUNS], "queued_request::save_continued(&ws, &opts, expected)?;", "let _ = expected;\n            queued_request::save(&ws, &opts)?;")
    return [
        ("unlocked-withdrawal", NOTES, without_lock, "rebuild::notes::tests::a_withdrawal_cannot_remove_a_note_during_another_workers_submission"),
        ("cached-withdrawn-copy", NOTES, without_withdrawal_guard, "rebuild::notes::ownership_tests::a_withdrawn_prepared_note_cannot_be_recreated_from_a_cached_copy"),
        ("foreign-return-slot", NOTES, without_slot_check, "rebuild::notes::ownership_tests::a_confirmed_return_preserves_every_foreign_slot_and_can_retry_after_it_is_released"),
        ("legacy-origin-restart", NOTES, without_original, "rebuild::notes::ownership_tests::a_legacy_identity_survives_restarting_before_withdrawal"),
        ("stale-continue", RUNS, without_expected, "rebuild::runs::tests::a_stale_continue_keeps_the_newer_backup_and_stays_out_of_the_queue"),
        ("empty-stale-continue", RUNS, without_expected, "rebuild::runs::tests::an_empty_continue_cannot_queue_over_a_newly_saved_request"),
    ]


original = {path: path.read_bytes() for path in (NOTES, RUNS, QUEUE)}
source = {path: content.decode("utf-8") for path, content in original.items()}
test_hashes = tests_hashes()
print("NEGATIVE_CONTROL_BASELINE", BASELINE, "tests-sha256", json.dumps(test_hashes), flush=True)
reports = []
for label, path, patched, test in plan(source):
    report = {"label": label, "test": test, "single_runtime_failure": False}
    try:
        path.write_text(patched, encoding="utf-8")
        require(tests_hashes() == test_hashes, label + ": regression bytes changed")
        print("NEGATIVE_CONTROL_DIFF_BEGIN", label, flush=True)
        subprocess.run(["git", "diff", "--no-ext-diff", "--", str(path)], check=True)
        print("NEGATIVE_CONTROL_DIFF_END", label, flush=True)
        command = ["cargo", "test", "--locked", "-p", "craft-anything-ai", "--lib", test, "--", "--exact", "--nocapture"]
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
        print(result.stdout, flush=True)
        failed = result.returncode == 101 and re.search(r"test result: FAILED\. 0 passed; 1 failed; 0 ignored;", result.stdout) is not None
        failed = failed and (test + " ... FAILED") in result.stdout
        report.update(returncode=result.returncode, single_runtime_failure=failed)
        require(failed, label + ": expected one executed regression to fail at runtime, not a compile failure or zero tests")
    except Exception as error:
        report["error"] = str(error)
    finally:
        for changed_path, content in original.items():
            changed_path.write_bytes(content)
        require(tests_hashes() == test_hashes, label + ": regression bytes were not restored")
        subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
        print("NEGATIVE_CONTROL_RESTORATION", label, "source restored byte for byte", flush=True)
        reports.append(report)
        print("NEGATIVE_CONTROL_RESULT", json.dumps(report), flush=True)

print("NEGATIVE_CONTROL_COMPLETE", json.dumps(reports), flush=True)
sys.exit(0 if all(report["single_runtime_failure"] and "error" not in report for report in reports) else 1)

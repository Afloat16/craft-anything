"""Disable one corrected ownership boundary at a time; preserve all regression bytes."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


FEATURE_BASE = "1708698fd43c1d339e838224ca781891e29114c3"
NOTES = Path("crates/ai/src/rebuild/notes.rs")
RUNS = Path("crates/ai/src/rebuild/runs.rs")
QUEUE = Path("crates/ai/src/rebuild/queued_request.rs")
OWNERSHIP_TESTS = Path("crates/ai/src/rebuild/notes_ownership_tests.rs")
LIFECYCLE_TESTS = Path("crates/ai/src/rebuild/lifecycle_followup_tests.rs")
SIZE_TESTS = Path("crates/ai/src/rebuild/note_size_tests.rs")
CLI_MAIN = Path("apps/craft-anything-cli/src/main.rs")
CLI_TESTS = Path("apps/craft-anything-cli/tests/cli.rs")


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
    for path in (OWNERSHIP_TESTS, LIFECYCLE_TESTS, SIZE_TESTS, CLI_TESTS):
        hashes[str(path)] = hashlib.sha256(path.read_bytes()).hexdigest()
    return hashes


def plan(source):
    # Scoped mutations of the exact positive source; these are not unchanged-base runs.
    without_withdrawal_guard = replace_function(
        source[NOTES], "check_not_withdrawn",
        "fn check_not_withdrawn(_dir: &Path, _identity: &Carried, _origin: Option<&Carried>) -> Result<(), ToolError> {\n    Ok(())\n}",
    )
    without_original = replace_once(source[NOTES], '"original": origins.original', '"original": serde_json::Value::Null')
    without_empty_check = replace_once(source[QUEUE], "} else if matches!(mode, SaveMode::Replace) {", "} else {")
    without_immediate_check = replace_once(source[RUNS], "queued_request::start_continued(&ws, saved.as_ref(),", "queued_request::start(&ws, saved.as_ref(),")
    with_old_payload_limit = replace_function(
        source[NOTES], "read_note_payload",
        "fn read_note_payload(path: &Path) -> Result<Vec<u8>, ToolError> {\n    craft_anything_platform::fs::read_file_capped(path, 16 * 1024 * 1024)\n}",
    )
    start, end = function_span(source[NOTES], "take_for_prompt_locked")
    unchecked_claim = replace_once(source[NOTES][start:end], "    check_unsubmitted(dir, identity, origin)?;\n", "    let _ = origin;\n")
    without_claim_identity = source[NOTES][:start] + unchecked_claim + source[NOTES][end:]
    start, end = function_span(source[NOTES], "hand_over_note_from")
    unchecked_handover = replace_once(
        source[NOTES][start:end], "        check_unsubmitted(dir, &identity, origin)?;\n",
        "        check_not_withdrawn(dir, &identity, origin)?;\n"
        "        check_slot_owner(dir, &identity, origin)?;\n"
        "        if regular_note_file(&sending(dir, identity.id))? {\n"
        "            return Err(ToolError::new(ErrorCode::FileChanged, \"The note already has an unfinished submission.\"));\n"
        "        }\n",
    )
    without_handover_acceptance = source[NOTES][:start] + unchecked_handover + source[NOTES][end:]
    require(source[CLI_MAIN].count("notes::claim_checked(dir)") == 2, "expected both command-hook claim paths")
    without_hook_error = source[CLI_MAIN].replace("notes::claim_checked(dir)", "Ok::<_, craft_anything_evidence::ToolError>(notes::claim(dir))")
    return [
        ("cached-withdrawn-copy", NOTES, without_withdrawal_guard, [
            "rebuild::notes::ownership_tests::a_withdrawn_prepared_note_cannot_be_recreated_from_a_cached_copy",
        ], "ai", ["--lib"]),
        ("legacy-origin-restart", NOTES, without_original, [
            "rebuild::notes::ownership_tests::a_legacy_identity_survives_restarting_before_withdrawal",
        ], "ai", ["--lib"]),
        ("empty-stale-continue", QUEUE, without_empty_check, [
            "rebuild::runs::tests::continuing_rejects_a_request_changed_between_restore_and_queue",
        ], "ai", ["--lib"]),
        ("immediate-stale-continue", RUNS, without_immediate_check, [
            "rebuild::runs::tests::an_immediate_continue_rejects_a_changed_snapshot_before_starting",
        ], "ai", ["--lib"]),
        ("large-note-payload", NOTES, with_old_payload_limit, [
            "rebuild::tests::note_size::accepted_large_notes_can_be_withdrawn_including_json_escape_expansion",
            "rebuild::tests::note_size::a_return_that_grows_past_the_old_read_limit_can_finish_cleanup_and_be_withdrawn",
        ], "ai", ["--lib"]),
        ("untyped-prompt-claim", NOTES, without_claim_identity, [
            "rebuild::tests::lifecycle_followup::a_rejected_note_save_cannot_claim_another_workers_waiting_payload",
            "rebuild::notes::ownership_tests::restaging_a_recovered_memory_only_note_preserves_a_new_foreign_payload",
        ], "ai", ["--lib"]),
        ("restaging-accepted-note", NOTES, without_handover_acceptance, [
            "rebuild::notes::ownership_tests::an_accepted_original_cannot_be_published_again_by_an_ordinary_restore",
        ], "ai", ["--lib"]),
        ("hidden-hook-error", CLI_MAIN, without_hook_error, [
            "builder_notes_reports_a_busy_submission_lock_and_can_retry",
        ], "cli", ["--test", "cli"]),
    ]


require(len(sys.argv) == 2 and sys.argv[1] in ("ai", "cli"), "expected ai or cli control group")
group = sys.argv[1]
original = {path: path.read_bytes() for path in (NOTES, RUNS, QUEUE, CLI_MAIN)}
source = {path: content.decode("utf-8") for path, content in original.items()}
test_hashes = tests_hashes()
print("NEGATIVE_CONTROL_FEATURE_BASE", FEATURE_BASE, "tests-sha256", json.dumps(test_hashes), flush=True)
reports = []
for label, path, patched, tests, package, targets in plan(source):
    if package != group:
        continue
    report = {"label": label, "package": package, "all_runtime_failures": False, "tests": []}
    try:
        path.write_text(patched, encoding="utf-8")
        require(tests_hashes() == test_hashes, label + ": regression bytes changed")
        print("NEGATIVE_CONTROL_DIFF_BEGIN", label, flush=True)
        subprocess.run(["git", "diff", "--no-ext-diff", "--", str(path)], check=True)
        print("NEGATIVE_CONTROL_DIFF_END", label, flush=True)
        # Two regressions for one mutation reuse the compiled variant; collect both even
        # if one does not produce the expected failure, without changing any assertion.
        for test in tests:
            observed = {"test": test, "single_runtime_failure": False}
            try:
                command = ["cargo", "test", "--locked", "-p", "craft-anything-" + package, *targets, test, "--", "--exact", "--nocapture"]
                result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
                print(result.stdout, flush=True)
                failed = result.returncode == 101 and re.search(r"test result: FAILED\. 0 passed; 1 failed; 0 ignored;", result.stdout) is not None
                failed = failed and (test + " ... FAILED") in result.stdout
                observed.update(returncode=result.returncode, single_runtime_failure=failed)
                if not failed:
                    observed["error"] = "Expected one executed regression to fail at runtime, not a compile failure or zero tests."
            except Exception as error:
                observed["error"] = str(error)
            report["tests"].append(observed)
            print("NEGATIVE_CONTROL_INVOCATION", label, json.dumps(observed), flush=True)
        report["all_runtime_failures"] = len(report["tests"]) == len(tests) and all(item["single_runtime_failure"] for item in report["tests"])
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
expected_scopes, expected_tests = (7, 9) if group == "ai" else (1, 1)
scope_count = len(reports)
test_count = sum(len(report["tests"]) for report in reports)
sys.exit(0 if scope_count == expected_scopes and test_count == expected_tests
         and all(report["all_runtime_failures"] and "error" not in report for report in reports) else 1)

"""Bound the revised native inbox, app-file preservation and lock regressions."""

import shutil
import subprocess
import re


cargo = shutil.which("cargo")
if cargo is None:
    raise SystemExit("cargo is not on PATH after the shared setup")

commands = [
    [cargo, "test", "--locked", "-p", "craft-anything-engine", "--lib", "inbox::"],
    [
        cargo, "test", "--locked", "-p", "craft-anything-engine", "--lib",
        "workspace::tests::a_project_is_renamed_duplicated_and_deleted_without_touching_the_persons_files",
        "--", "--exact",
    ],
    [
        cargo, "test", "--locked", "-p", "craft-anything-platform", "--lib",
        "fs::tests::lock_files_are_regular_private_and_do_not_create_parent_directories",
        "--", "--exact",
    ],
]

required_inbox_tests = [
    "a_reserved_request_stays_listed_during_reentrant_feed_persistence",
    "an_unreadable_request_is_not_proof_that_a_saved_reply_was_withdrawn",
    "a_windows_exclusive_data_lock_does_not_mean_the_waiting_request_was_withdrawn",
    "old_and_recreated_sidecar_handles_cannot_revive_a_terminal_request",
    "publication_pairs_a_changed_retry_with_its_current_submission",
    "a_transient_wait_read_error_recovers_before_delivering_once",
    "an_unreadable_wait_retires_its_question_without_changing_evidence",
    "a_failed_confirmation_sync_keeps_publication_evidence_for_retry",
    "a_failed_request_withdrawal_returns_no_answer_and_keeps_publication_for_retry",
    "a_request_tombstoned_before_withdrawal_error_still_hands_out_its_answer_once",
    "persistent_access_errors_stop_before_the_question_timeout",
    "invalid_receipts_fail_without_polling_a_real_wait",
    "a_replaced_answer_cannot_borrow_a_different_submissions_receipt",
    "a_transient_confirmation_sync_error_recovers_in_the_same_wait",
    "persistent_confirmation_errors_stop_without_handing_out_an_answer",
    "finalization_retries_recheck_the_published_answer",
]

for index, command in enumerate(commands):
    print("Running bounded native check:", " ".join(command), flush=True)
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        output, _ = process.communicate(timeout=180)
    except subprocess.TimeoutExpired:
        print("Native check exceeded 180 seconds; stopping only its process tree.", flush=True)
        subprocess.run(["taskkill.exe", "/PID", str(process.pid), "/T", "/F"], check=False)
        try:
            output, _ = process.communicate(timeout=15)
            print(output, flush=True)
        except subprocess.TimeoutExpired:
            pass
        raise SystemExit(124)
    print(output, end="", flush=True)
    if process.returncode != 0:
        raise SystemExit(process.returncode)
    if index == 0:
        uncolored = re.sub(r"\x1b\[[0-9;]*m", "", output)
        for name in required_inbox_tests:
            marker = f"test inbox::delivery_tests::{name} ... ok"
            assert marker in uncolored, f"the native regression must execute successfully: {name}"
        print(f"All {len(required_inbox_tests)} requested native inbox regressions executed successfully.", flush=True)

print("All three focused native Windows checks completed within their runtime limits.", flush=True)

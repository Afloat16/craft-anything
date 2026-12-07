"""Validate one immutable source checkout; this harness is not part of that tree."""

import json
import os
import platform
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


TOOLCHAIN = "1.100.1"
FONTS_PIN = "b076417b5880bd4154bd22f00695b1d28c6bea83"
GATE_PIN = "b2726eb1defb6eccdfad920cc6988e1e3ec1c3c9"
ENGINE = "craft-anything-engine"
AI = "craft-anything-ai"
CLI = "craft-anything-cli"
UI = "craft-anything-ui-egui"
TEST_SUMMARY = re.compile(r"test result: ok\. ([1-9]\d*) passed;")
REQUIRED_REGRESSIONS = [
    "rebuild::runs::tests::older_retired_runs_release_their_state_after_their_events_and_notes_are_consumed",
    "rebuild::tools::tests::a_broken_default_identity_does_not_block_a_different_explicit_check",
    "rebuild::tests::note_receipt::a_stale_acknowledgement_cannot_restore_an_older_language_request",
    "rebuild::tests::note_receipt::a_stale_acknowledgement_preserves_a_new_delivery_of_the_same_note",
    "rebuild::notes::recovery_batch_tests::a_failed_carried_batch_preserves_both_original_waiting_copies",
    "rebuild::notes::recovery_batch_tests::ordinary_recovery_preserves_different_waiting_copies_before_any_cleanup",
    "rebuild::notes::claim_tests::hook_preflight_validates_answers_before_claiming_any_note",
    "rebuild::notes::ownership_tests::a_withdrawn_prepared_note_cannot_be_recreated_from_a_cached_copy",
    "rebuild::notes::ownership_tests::a_fresh_memory_only_note_can_be_submitted_or_withdrawn",
    "rebuild::notes::ownership_tests::a_withdrawal_does_not_block_a_different_note_reusing_the_numeric_id",
    "rebuild::notes::ownership_tests::acceptance_and_withdrawal_remain_distinct_across_a_confirmed_return",
    "rebuild::notes::ownership_tests::invalid_withdrawal_evidence_preserves_the_waiting_payload",
    "rebuild::notes::ownership_tests::a_confirmed_return_preserves_every_foreign_slot_and_can_retry_after_it_is_released",
    "rebuild::notes::ownership_tests::a_legacy_identity_survives_restarting_before_withdrawal",
    "rebuild::notes::ownership_tests::a_completed_legacy_marker_allows_a_new_timestamp_without_losing_old_acceptance",
    "rebuild::notes::tests::a_confirmed_return_preserves_another_notes_reused_slot",
    "rebuild::notes::tests::starting_a_prepared_note_claims_its_matching_pending_copy",
    "rebuild::notes::tests::withdrawal_cannot_succeed_during_another_workers_prompt_claim",
    "rebuild::notes::tests::a_hook_receipt_still_prevents_withdrawal_after_its_read_marker_is_retired",
    "rebuild::notes::tests::a_note_writer_cannot_enter_a_checked_return_slot",
    "rebuild::runs::tests::continuing_rejects_a_request_changed_between_restore_and_queue",
    "rebuild::tests::lifecycle_followup::a_restarted_return_keeps_the_original_undated_identity_until_acceptance",
    "rebuild::tests::lifecycle_followup::a_second_saved_request_cannot_replay_a_workers_accepted_carried_note",
    "rebuild::tests::lifecycle_followup::a_failed_return_cleanup_cannot_retire_another_workers_new_acceptance",
    "rebuild::tests::lifecycle_followup::a_rejected_note_save_cannot_claim_another_workers_waiting_payload",
    "rebuild::notes::ownership_tests::an_accepted_original_cannot_be_published_again_by_an_ordinary_restore",
    "rebuild::notes::ownership_tests::restaging_a_recovered_memory_only_note_preserves_a_new_foreign_payload",
    "rebuild::runs::tests::an_immediate_continue_rejects_a_changed_snapshot_before_starting",
    "rebuild::runs::tests::an_unchanged_immediate_continue_can_start_with_or_without_retained_notes",
    "rebuild::runs::tests::an_immediate_explicit_request_can_start_after_the_backup_changes",
    "rebuild::tests::note_size::accepted_large_notes_can_be_withdrawn_including_json_escape_expansion",
    "rebuild::tests::note_size::a_large_unversioned_note_can_be_recovered_and_withdrawn",
    "rebuild::tests::note_size::a_return_that_grows_past_the_old_read_limit_can_finish_cleanup_and_be_withdrawn",
    "rebuild::tests::note_receipt::a_foreign_read_receipt_does_not_deliver_a_retained_note",
    "rebuild::tests::note_receipt::a_stale_acknowledgement_preserves_a_reused_ids_read_receipt",
    "rebuild::notes::claim_tests::a_missing_hook_directory_is_empty_but_a_directory_error_is_reported",
    "rebuild::notes::claim_tests::hook_preflight_reports_bad_candidates_without_claiming_earlier_notes",
    "rebuild::notes::claim_tests::a_later_claim_rename_failure_delivers_prior_text_and_retries_only_remaining_notes",
    "rebuild::notes::claim_tests::the_hook_leaves_matching_pending_and_prepared_copies_for_prompt_submission",
    "rebuild::notes::recovery_batch_tests::a_terminal_carried_batch_preserves_pending_notes_and_confirmed_returns",
    "rebuild::notes::recovery_batch_tests::a_failed_carried_move_restores_pending_notes_and_reports_every_unrestored_owner",
    "rebuild::notes::recovery_batch_tests::recovery_finishes_an_interrupted_withdrawal_and_keeps_other_notes_deliverable",
    "rebuild::notes::tests::a_handover_preserves_the_prepared_delivery_when_its_text_changes",
    "rebuild::notes::tests::legacy_read_markers_reserve_their_ids_without_inventing_acknowledgements",
    "rebuild::notes::tests::an_accepted_sending_record_recovers_without_replaying_its_note",
    "rebuild::notes::tests::acceptance_recovery_keeps_the_sending_payload_until_the_original_proof_is_readable",
    "rebuild::tests::note_receipt::a_superseded_hook_receipt_cannot_apply_settings_or_resume_stopped_analysis",
    "rebuild::tests::note_receipt::a_later_receipt_failure_does_not_drop_an_already_acknowledged_requests_effects",
    "rebuild::runs::tests::an_explicit_request_can_start_after_another_window_consumes_its_old_backup",
    "rebuild::runs::tests::a_consumed_queue_entry_cannot_overwrite_the_winning_runs_status",
    "rebuild::runs::tests::a_stale_replacement_cannot_retire_a_restored_run_or_queue_entry",
    "rebuild::tools::tests::a_questions_cost_waits_for_a_copy_without_charging_a_replacement",
    "rebuild::tools::tests::a_check_reports_replacement_during_its_wait_without_removing_the_new_marker",
    "rebuild::runs::tests::a_retired_runs_late_events_keep_their_context_after_the_same_owner_restarts"
]

REQUIRED_UNIX_AI_REGRESSIONS = [
    "rebuild::queued_request::tests::linked_start_receipts_block_replay_and_replacement"
]

REQUIRED_ENGINE_REGRESSIONS = [
    "workspace::lifecycle::tests::reserved_settings_and_answers_require_the_original_workspace_and_write_guard",
    "questions::tests::marking_questions_reports_read_failure_and_preserves_history",
    "workspace::tests::a_failed_person_edit_keeps_memory_and_external_manifest_changes",
    "workspace::tests::an_activation_failure_keeps_the_project_inspectable_and_explains_recovery",
    "tools::interaction_tools::tests::both_modes_refuse_a_stale_bound_inbox_but_keep_standalone_web_access",
    "tools::asset_tools::tests::a_successful_generation_reports_an_unrecorded_charge_and_keeps_the_asset"
]

REQUIRED_UNIX_ENGINE_REGRESSIONS = [
    "questions::tests::adding_a_question_preserves_history_when_the_file_cannot_be_read",
    "questions::tests::a_pipe_history_cannot_hold_a_project_reservation",
    "inbox::tests::a_project_inbox_does_not_read_requests_through_a_replaced_directory"
]

REQUIRED_UI_REGRESSIONS = [
    "project::tests::continuing_a_replacement_keeps_retired_events_and_notes_with_their_owner",
    "project::tests::a_retired_runs_late_completion_cannot_finish_a_new_run_of_the_same_owner",
    "project::tests::a_retired_completion_cannot_clear_a_replacements_question_badge",
    "project::tests::a_pending_pause_follows_its_instance_across_aliases_but_not_replacements",
    "project::tests::raw_output_keeps_both_generations_separate_when_they_share_a_path",
    "project::tests::reclaiming_a_displaced_run_releases_its_usage_but_keeps_the_latest_snapshot",
    "project::tests::an_idle_projects_usage_retries_after_its_first_manifest_read_fails",
    "project::tests::a_failed_queued_request_keeps_its_display_after_its_old_run_is_reclaimed",
    "project::tests::an_immediate_handoff_acknowledges_the_exact_retained_source_run",
    "project::tests::failed_message_text_survives_restart_beside_newer_drafts_and_recovers_in_order",
    "project::tests::an_activity_popout_keeps_the_retained_run_shown_inline",
    "raw_view::tests::builds_running_at_once_each_get_their_own_stream"
]

REQUIRED_UI_SMOKE_REGRESSIONS = [
    "a_project_that_needs_you_says_so_in_the_sidebar"
]

REQUIRED_CLI_REGRESSIONS = [
    "builder_notes_reports_a_busy_submission_lock_and_can_retry",
    "builder_notes_reports_preflight_errors_without_delivering_or_marking_any_note_read"
]


def capture(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd, text=True, encoding="utf-8").strip()


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def git(*args, cwd=None):
    return capture("git", *args, cwd=cwd)


def source_guard(source, tree, phase, full=True):
    require(git("rev-parse", "HEAD") == source, phase + ": unexpected HEAD")
    require(git("rev-parse", "HEAD^{tree}") == tree, phase + ": unexpected source tree")
    require(git("write-tree") == tree, phase + ": index differs from source tree")
    subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
    subprocess.run(["git", "diff", "--cached", "--exit-code", "--no-ext-diff"], check=True)
    if full:
        untracked = git("ls-files", "--others", "--exclude-standard")
        require(not untracked, phase + ": nonignored untracked source files: " + untracked)
    print("SOURCE_CHECK", phase, source, tree, "clean" if full else "tracked clean", flush=True)


def prepare_fonts(root, runner_temp):
    # gate-setup checks out the public pinned asset repository inside the source
    # root. Verify that checkout, then move it out before the source secret scan.
    fonts = root / "craft-fonts"
    require(fonts.is_dir() and not fonts.is_symlink(), "pinned craft-fonts checkout missing")
    require(Path(git("rev-parse", "--show-toplevel", cwd=fonts)).resolve() == fonts.resolve(), "craft-fonts is not its own checkout")
    require(git("rev-parse", "HEAD", cwd=fonts) == FONTS_PIN, "unexpected craft-fonts commit")
    require(not git("status", "--porcelain", "--untracked-files=all", cwd=fonts), "craft-fonts checkout is not clean")
    require(os.environ.get("CRAFT_FONTS_REQUIRED") == "1", "required-font build guard is absent")
    selected = Path(os.environ["CRAFT_FONTS_DIR"]).resolve()
    suffix = selected.relative_to(fonts.resolve())
    destination = Path(tempfile.mkdtemp(prefix="lifecycle-fonts-", dir=runner_temp)) / "craft-fonts"
    shutil.move(str(fonts), str(destination))
    os.environ["CRAFT_FONTS_DIR"] = str(destination / suffix)
    require(git("rev-parse", "HEAD", cwd=destination) == FONTS_PIN, "moved craft-fonts commit changed")
    with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
        environment.write("CRAFT_FONTS_DIR=" + os.environ["CRAFT_FONTS_DIR"] + "\n")
    print("PINNED_FONTS", FONTS_PIN, "verified and moved to RUNNER_TEMP", flush=True)


def command_plan(mode):
    return [
        ("format", ["cargo", "xtask", "fmt", "--check"], False),
        ("cli-build", ["cargo", "build", "--locked", "-p", "craft-anything-cli"], False),
        ("engine-full-crate", ["cargo", "test", "--locked", "--no-fail-fast", "-p", ENGINE], True),
        ("ai-full-crate", ["cargo", "test", "--locked", "--no-fail-fast", "-p", AI], True),
        ("cli-full-crate", ["cargo", "test", "--locked", "--no-fail-fast", "-p", CLI], True),
        ("ui-full-lib", ["cargo", "test", "--locked", "-p", UI, "--lib"], True),
        ("ui-sidebar-smoke", ["cargo", "test", "--locked", "-p", UI, "--test", "smoke", "a_project_that_needs_you_says_so_in_the_sidebar", "--", "--exact"], True),
        ("engine-ai-cli-ui-clippy", ["cargo", "clippy", "--locked", "-p", ENGINE, "-p", AI, "-p", CLI, "-p", UI, "--all-targets", "--", "-D", "warnings"], False),
        ("status", ["cargo", "xtask", "status"], False),
        ("layers", ["cargo", "xtask", "layers"], False),
        ("locks", ["cargo", "xtask", "locks"], False),
        ("i18n-coverage", ["cargo", "xtask", "i18n-coverage"], False),
        ("secrets", ["cargo", "xtask", "secrets"], False),
        ("tools", ["cargo", "xtask", "tools", "--check"], False),
        ("schemas", ["cargo", "xtask", "schemas", "--check"], False),
    ]


def run_command(label, args, needs_tests, logs, source, tree, mode):
    source_guard(source, tree, "before-" + label)
    print("RUN", label, " ".join(args), flush=True)
    started = time.monotonic()
    passing_summaries = []
    passed_tests = set()
    with (logs / (label + ".log")).open("w", encoding="utf-8") as log:
        process = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace", bufsize=1)
        require(process.stdout is not None, label + ": missing output pipe")
        for line in process.stdout:
            log.write(line)
            log.flush()
            # Keep complete failed-command evidence in the native Actions log as
            # well as RUNNER_TEMP. Shared gate uploads artifacts only on success.
            print(line, end="", flush=True)
            if TEST_SUMMARY.search(line):
                passing_summaries.append(line.strip())
            if match := re.fullmatch(r"test (\S+) \.\.\. ok", line.strip()):
                passed_tests.add(match.group(1))
        returncode = process.wait()
    source_guard(source, tree, "after-" + label)
    passed = returncode == 0 and (not needs_tests or bool(passing_summaries))
    required = {
        "engine-full-crate": REQUIRED_ENGINE_REGRESSIONS,
        "ai-full-crate": REQUIRED_REGRESSIONS,
        "cli-full-crate": REQUIRED_CLI_REGRESSIONS,
        "ui-full-lib": REQUIRED_UI_REGRESSIONS,
        "ui-sidebar-smoke": REQUIRED_UI_SMOKE_REGRESSIONS,
    }.get(label, [])
    if mode in ("linux", "macos"):
        if label == "engine-full-crate":
            required = required + REQUIRED_UNIX_ENGINE_REGRESSIONS
        elif label == "ai-full-crate":
            required = required + REQUIRED_UNIX_AI_REGRESSIONS
    missing = sorted(set(required) - passed_tests)
    passed = passed and not missing
    result = {
        "label": label,
        "command": args,
        "returncode": returncode,
        "passed": passed,
        "elapsed_seconds": round(time.monotonic() - started, 2),
        "passing_test_summaries": passing_summaries,
        "required_regressions_passed": sorted(set(required) & passed_tests),
        "required_regressions_missing": missing,
    }
    if needs_tests and not passing_summaries:
        result["test_evidence_error"] = "No nonzero passing Rust test summary was observed."
    print("COMMAND_RESULT", json.dumps(result), flush=True)
    return result


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    require(len(sys.argv) == 2 and sys.argv[1] in ("linux", "windows", "macos"), "expected linux, windows or macos mode")
    mode = sys.argv[1]
    require(os.environ.get("RUNNER_OS") == {"linux": "Linux", "windows": "Windows", "macos": "macOS"}[mode], "runner OS does not match requested mode")
    source = os.environ["LIFECYCLE_SOURCE_SHA"]
    tree = os.environ["LIFECYCLE_SOURCE_TREE"]
    require(re.fullmatch(r"[0-9a-f]{40}", source) is not None, "SOURCE_SHA must be a complete commit SHA, not a placeholder")
    require(re.fullmatch(r"[0-9a-f]{40}", tree) is not None, "SOURCE_TREE must be a complete tree SHA, not a placeholder")
    root = Path.cwd().resolve()
    runner_temp = Path(os.environ["RUNNER_TEMP"]).resolve()
    logs = Path(os.environ["LIFECYCLE_LOG_DIR"]).resolve()
    harness = Path(__file__).resolve()
    require(harness.is_relative_to(runner_temp) and not harness.is_relative_to(root), "harness must be outside source, in RUNNER_TEMP")
    require(logs.is_relative_to(runner_temp) and not logs.is_relative_to(root), "logs must be outside source, in RUNNER_TEMP")
    logs.mkdir(parents=True, exist_ok=True)
    report = {"mode": mode, "runner_os": os.environ.get("RUNNER_OS"), "architecture": platform.machine(), "source": source, "tree": tree, "gate_definition": GATE_PIN, "fonts": FONTS_PIN, "commands": [], "status": "FAIL"}
    final_guard = False
    try:
        source_guard(source, tree, "checkout", full=False)
        prepare_fonts(root, runner_temp)
        source_guard(source, tree, "bootstrap-complete")
        rustc = capture("rustc", "--version", "--verbose")
        cargo = capture("cargo", "--version")
        require(rustc.splitlines()[0].startswith("rustc " + TOOLCHAIN + " "), "unexpected Rust toolchain: " + rustc.splitlines()[0])
        report["rustc"] = rustc
        report["cargo"] = cargo
        print("TOOLCHAIN", rustc, cargo, sep="\n", flush=True)
        for label, args, needs_tests in command_plan(mode):
            # A test failure is retained while independent remaining checks run.
            # Any source/index mutation stops the run immediately in the guard.
            report["commands"].append(run_command(label, args, needs_tests, logs, source, tree, mode))
        # Production-only negative controls run separately against this same
        # source tree; this positive run does not claim their outcome.
        report["negative_controls"] = "run separately"
        if all(result["passed"] for result in report["commands"]):
            report["status"] = "PASS"
    except Exception as error:
        report["error"] = str(error)
        print("VALIDATION_ERROR", type(error).__name__, str(error), flush=True)
    finally:
        try:
            source_guard(source, tree, "final")
            final_guard = True
        except Exception as error:
            report["status"] = "FAIL"
            report["final_guard_error"] = str(error)
            print("FINAL_SOURCE_ERROR", str(error), flush=True)
        report["final_source_guard_passed"] = final_guard
        (logs / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print("VALIDATION_SUMMARY", json.dumps(report), flush=True)
        if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
            with Path(summary_path).open("a", encoding="utf-8") as summary:
                summary.write(f"## Current-source {mode} validation: {report['status']}\n\n")
                summary.write(f"Source: `{source}`  \nTree: `{tree}`  \nRust: `{TOOLCHAIN}`\n\n")
                summary.write("| Check | Result |\n| --- | --- |\n")
                for result in report["commands"]:
                    summary.write(f"| {result['label']} | {'PASS' if result['passed'] else 'FAIL'} |\n")
                summary.write(f"\nFinal source/tree/index/clean guard: {'PASS' if final_guard else 'FAIL'}.\n")
                if "error" in report:
                    summary.write("\nThe plan did not finish; see VALIDATION_ERROR in the Actions log.\n")
    if report["status"] == "PASS" and final_guard:
        print("VALIDATION_COMPLETE", mode, source, tree, flush=True)
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())


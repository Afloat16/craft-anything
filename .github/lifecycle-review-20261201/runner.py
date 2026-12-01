import base64
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


source = os.environ["LIFECYCLE_SOURCE_SHA"]
original_tree = os.environ["LIFECYCLE_SOURCE_TREE"]
mode = sys.argv[1]
logs = Path(os.environ["LIFECYCLE_LOG_DIR"])
logs.mkdir(parents=True, exist_ok=True)


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


assert mode in ("linux", "windows")
assert git("rev-parse", "HEAD") == source
assert git("rev-parse", "HEAD^{tree}") == original_tree
assert not logs.resolve().is_relative_to(Path.cwd().resolve())

# The official bootstrap provides this pinned font checkout. Keep it and all
# validation files outside the source checkout so the unchanged secret scanner
# sees only the source under review.
fonts = Path("craft-fonts")
assert fonts.is_dir() and not fonts.is_symlink()
fonts_pin = "b076417b5880bd4154bd22f00695b1d28c6bea83"
assert git("-C", str(fonts), "rev-parse", "HEAD") == fonts_pin
relative_fonts = Path(os.environ["CRAFT_FONTS_DIR"]).resolve().relative_to(fonts.resolve())
fonts_destination = Path(os.environ["RUNNER_TEMP"]) / "lifecycle-review-craft-fonts"
assert not fonts_destination.exists()
shutil.move(str(fonts), str(fonts_destination))
os.environ["CRAFT_FONTS_DIR"] = str(fonts_destination / relative_fonts)
with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
    environment.write("CRAFT_FONTS_DIR=" + os.environ["CRAFT_FONTS_DIR"] + "\n")
print("BOOTSTRAP_FONTS_MOVED", fonts_pin, "outside source checkout", flush=True)


def run(label, args, failures=(), tests=False, failed_test=None):
    print("RUN", label, " ".join(args), flush=True)
    result = subprocess.run(
        args, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=3600
    )
    (logs / (label + ".log")).write_text(result.stdout, encoding="utf-8")
    for line in result.stdout.splitlines():
        if re.search(
            r"^test result:|^running \d+ tests?|^error:|^error\[|panicked at|^test .* FAILED|: ok$",
            line,
        ):
            print(line, flush=True)
    if failures:
        if not (
            result.returncode == 101
            and "running 1 test" in result.stdout
            and f"test {failed_test} ... FAILED" in result.stdout
            and "test result: FAILED. 0 passed; 1 failed;" in result.stdout
            and "error[E" not in result.stdout
            and all(failure in result.stdout for failure in failures)
        ):
            print(result.stdout[-18000:], flush=True)
            raise RuntimeError(label + " did not reach all expected runtime assertions")
    elif result.returncode:
        print(result.stdout[-18000:], flush=True)
        raise RuntimeError(label + " failed with " + str(result.returncode))
    elif tests and not re.search(r"test result: ok\. [1-9]\d* passed;", result.stdout):
        raise RuntimeError(label + " completed no passing tests")
    if tests and label.endswith("-restored") and "test result: ok. 1 passed; 0 failed;" not in result.stdout:
        raise RuntimeError(label + " did not run exactly the restored regression")
    print("RESULT", label, result.returncode, flush=True)


run("format", ["cargo", "xtask", "fmt"])
patch = subprocess.check_output(["git", "diff", "--binary"])
(logs / "format.patch").write_bytes(patch)
encoded_patch = base64.b64encode(patch).decode()
print("FORMAT_PATCH_B64_LENGTH=" + str(len(encoded_patch)), flush=True)
for offset in range(0, len(encoded_patch), 12000):
    print("FORMAT_PATCH_B64_CHUNK=" + str(offset) + ":" + encoded_patch[offset:offset + 12000], flush=True)
subprocess.run(["git", "add", "-u"], check=True)
formatted_tree = git("write-tree")
print("VALIDATED_SOURCE", source, "ORIGINAL_TREE", original_tree, "FORMATTED_TREE", formatted_tree, flush=True)
if patch:
    print("FORMAT_REQUIRES_SOURCE_UPDATE; no build or source tests have run", flush=True)
    raise SystemExit(2)
assert formatted_tree == original_tree


def clean():
    subprocess.run(["git", "diff", "--exit-code"], check=True)
    assert git("write-tree") == formatted_tree
    assert git("rev-parse", "HEAD") == source
    assert git("rev-parse", "HEAD^{tree}") == original_tree
    untracked = git("ls-files", "--others", "--exclude-standard")
    assert not untracked, "Unexpected nonignored source checkout files: " + untracked
    print("SOURCE_CHECK", source, formatted_tree, "clean; nonignored untracked files=0", flush=True)


def test_command(package, name):
    return ["cargo", "test", "-p", package, "--lib", name]


def one(text, old, new):
    assert text.count(old) == 1, repr(old)
    return text.replace(old, new)


def control(label, path, transform, package, name, assertions):
    file = Path(path)
    before = file.read_text()
    changed = transform(before)
    assert changed != before, label + " must change production code"
    file.write_text(changed)
    try:
        run(label + "-control", test_command(package, name) + ["--", "--exact"], failures=assertions, failed_test=name)
    finally:
        file.write_text(before)
    clean()
    run(label + "-restored", test_command(package, name) + ["--", "--exact"], tests=True)
    clean()


ai = "craft-anything-ai"
ui = "craft-anything-ui-egui"
engine = "craft-anything-engine"
clean()
run("cli-build", ["cargo", "build", "-p", "craft-anything-cli"])
clean()
for label, package, name in [
    ("engine-feed", engine, "feed::tests"),
    ("ai-lifecycle", ai, "rebuild::tests::lifecycle_followup"),
    ("ai-notes", ai, "rebuild::notes::tests"),
    ("ai-feed", ai, "rebuild::feed::tests"),
    ("ai-runs", ai, "rebuild::runs::tests"),
    ("ui-project", ui, "project::tests"),
]:
    run(label, test_command(package, name), tests=True)
    clean()

if mode == "linux":
    run("full-crates", ["cargo", "test", "--no-fail-fast", "-p", engine, "-p", ai, "-p", ui], tests=True)
    clean()
    review_controls = [
        {
            "label": "empty-turn-done-stop-return",
            "path": "crates/ai/src/rebuild/mod.rs",
            "old": "                    if !agent.last_turn_empty() && !agent.session_lost() {\n                        self.finish_taken_prompts()?;\n                    }\n                    if let Err(error) = self.stop.check() {\n                        // TurnDone has confirmed this empty turn. Stopping before the post-turn\n                        // scan must return its notes just as stopping during that scan does.\n                        return Err(if agent.last_turn_empty() { self.give_back_taken(ws, error) } else { error });\n                    }\n                    // An agent-level error",
            "new": "                    if !agent.last_turn_empty() && !agent.session_lost() {\n                        self.finish_taken_prompts()?;\n                    }\n                    self.stop.check()?;\n                    // An agent-level error",
            "package": "craft-anything-ai",
            "test": "rebuild::tests::lifecycle_followup::cancellation_with_an_empty_turn_done_preserves_the_delivery_across_restart",
            "assertions": [
                "an empty TurnDone followed by Stop must return the original accepted note",
                "left: []"
            ]
        },
        {
            "label": "sending-before-acceptance",
            "path": "crates/ai/src/rebuild/notes.rs",
            "old": "    std::fs::rename(&path, sending(dir, id)).map_err(|error| ToolError::io(path.display(), error))",
            "new": "    Ok(())",
            "package": "craft-anything-ai",
            "test": "rebuild::tests::lifecycle_followup::local_acceptance_and_durable_receipts_share_the_copy_reservation",
            "assertions": [
                "the first copy after acceptance cannot recover an accepted prompt before its outcome is known"
            ]
        },
        {
            "label": "carried-claim-keeps-durable-copy",
            "path": "crates/ai/src/rebuild/notes.rs",
            "old": "            recovered.carried.push(note);",
            "new": "            std::fs::remove_file(prompt(dir, id)).map_err(|error| ToolError::io(prompt(dir, id).display(), error))?;\n            recovered.carried.push(note);",
            "package": "craft-anything-ai",
            "test": "rebuild::tests::lifecycle_followup::carried_notes_survive_preflight_and_refusal_until_the_initial_prompt_is_accepted",
            "assertions": [
                "displaying the initial request does not accept or consume it"
            ]
        },
        {
            "label": "accepted-batch-survives-receipt-error",
            "path": "crates/ai/src/rebuild/mod.rs",
            "old": "        let published = if accepted { self.sent_notes(ws) } else { Ok(()) };",
            "new": "        let published = if accepted && result.is_ok() { self.sent_notes(ws) } else { Ok(()) };",
            "package": "craft-anything-ai",
            "test": "rebuild::tests::lifecycle_followup::local_acceptance_and_durable_receipts_share_the_copy_reservation",
            "assertions": [
                "called `Result::unwrap()` on an `Err` value",
                "The builder may already have received the saved note in",
                "It was not sent again."
            ]
        },
        {
            "label": "returned-note-survives-restart",
            "path": "crates/ai/src/rebuild/mod.rs",
            "old": "                if let Err(error) = notes::return_taken(&dir, note) {",
            "new": "                if let Err(error) = notes::finish_prompt(&dir, note.id) {",
            "package": "craft-anything-ai",
            "test": "rebuild::tests::lifecycle_followup::cancellation_during_a_post_turn_scan_returns_the_accepted_notes_and_their_answers",
            "assertions": [
                "closing Craft cannot discard the returned accepted-empty request"
            ]
        },
        {
            "label": "all-sends-use-captured-identity",
            "path": "crates/ai/src/rebuild/mod.rs",
            "old": "        let result = self.inbox.with_reservation(|inbox| {",
            "new": "        let result = Inbox::new(ws.inbox_dir()).with_reservation(|inbox| {",
            "package": "craft-anything-ai",
            "test": "rebuild::tests::lifecycle_followup::no_note_submissions_validate_the_original_project_through_send_and_retry",
            "assertions": [
                "assertion `left == right` failed",
                "left: FileChanged",
                "right: TimedOut"
            ]
        },
        {
            "label": "alias_lookup",
            "path": "crates/ai/src/rebuild/runs.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::reopening_an_alias_finds_the_same_live_or_queued_run",
            "old": "        self.runs.iter().find_map(|(root, run)| run.project_identity().is_ok_and(|owner| owner == project).then_some(root.as_path()))",
            "new": "        self.runs.get_key_value(project.root()).and_then(|(root, run)| run.project_identity().is_ok_and(|owner| owner == project).then_some(root.as_path()))",
            "assertions": [
                "app.pausing.contains(&alias.root)"
            ],
            "expected": "Runtime assertion app.pausing.contains(&alias.root) fails: Pause cannot find a live run registered through the noncanonical alias."
        },
        {
            "label": "queued_restore_order",
            "path": "crates/ai/src/rebuild/runs.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::continue_keeps_another_windows_saved_request_when_adopting_retained_notes",
            "old": "        let saved = queued_request::restore(&ws, &mut opts)?;\n        prepare(&mut opts);",
            "new": "        prepare(&mut opts);\n        let saved = queued_request::restore(&ws, &mut opts)?;",
            "assertions": [
                "opened=true, automatic=false, queued=false, new_message=false",
                "Retained note\\n\\nOther queued request"
            ],
            "expected": "runtime accepted.message assertion: actual Retained note, expected Retained note\\n\\nOther queued request"
        },
        {
            "label": "retained_request_time",
            "path": "crates/ui-egui/src/project.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::retained_note_retries_keep_a_later_ghidra_stop_until_a_new_request",
            "old": "                let asked = pending.iter().map(|note| note.added).max().unwrap_or(std::time::UNIX_EPOCH);\n                opts.asked = if opts.message.is_some() { opts.asked.max(asked) } else { asked };\n",
            "new": "",
            "assertions": [
                "automatic handoff and Continue use the latest actual note time"
            ],
            "expected": "Runtime equality assertion 'automatic handoff and Continue use the latest actual note time' fails: the request keeps a new default timestamp instead of the actual retained note timestamp."
        },
        {
            "label": "workspace_draft_owner",
            "path": "crates/ui-egui/src/project.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::make_keeps_the_previous_projects_active_draft_and_attachments",
            "old": "        let same = self.workspace.as_ref().is_some_and(|old| same_project(old, &ws));",
            "new": "        let same = self.workspace.is_some();",
            "assertions": [
                "Make must not assign Alpha's active draft to Beta"
            ],
            "expected": "runtime assertion: Make must not assign Alpha's active draft to Beta"
        },
        {
            "label": "completed_run_instance",
            "path": "crates/ui-egui/src/project.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::a_delayed_finished_event_does_not_handoff_a_successors_notes",
            "old": "            if !self.runs.get(&root).is_some_and(|run| Some(run.started()) == started) {",
            "new": "            if started.is_none() {",
            "assertions": [
                "the old completion cannot try to restart its live successor"
            ],
            "expected": "runtime assertion: the old completion cannot try to restart its live successor"
        },
        {
            "label": "queued_display_projection",
            "path": "crates/ui-egui/src/project.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::retrying_displayed_carried_notes_only_adds_the_new_request",
            "old": "                let result = rebuild::preview_queued_user(&ws, &opts);",
            "new": "                let mut unfiltered = opts;\n                unfiltered.carried_notes.clear();\n                let result = rebuild::preview_queued_user(&ws, &unfiltered);",
            "assertions": [
                "the queued preview filters by delivery identity"
            ],
            "expected": "Runtime equality assertion 'the queued preview filters by delivery identity' fails for queued=true,new_message=false: 3 equal-word rows instead of the 2 distinct existing deliveries. Prompt-content, attachment, local-error and new-request assertions remain unchanged."
        },
        {
            "label": "background_registered_root",
            "path": "crates/ui-egui/src/project.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::a_rejected_note_handoff_keeps_memory_only_notes_for_retry",
            "old": "            } else if let Some(mut ws) = pending_workspace {\n                // Another project's notes start its next run in the background.\n                // The captured owner returns a canonical path, but RunSet is keyed by the\n                // original spelling. Starting still checks this path against that owner.\n                ws.root = root;",
            "new": "            } else if let Some(ws) = pending_workspace {\n                // Another project's notes start its next run in the background.",
            "assertions": [
                "a rejected handoff cannot start under another spelling of the same path"
            ],
            "expected": "Runtime active-count assertion 'a rejected handoff cannot start under another spelling of the same path' fails for opened=false,queued=false,missing_builder=false (hidden canonical run active=1, expected 0)."
        },
        {
            "label": "ui-handoff-rejection",
            "path": "crates/ui-egui/src/project.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::a_rejected_note_handoff_keeps_memory_only_notes_for_retry",
            "old": "            left = run.try_pending_notes()?;",
            "new": "            left = run.try_take_notes()?;",
            "assertions": [
                "the exact ids, order, timestamps and pictures survive; a hook-delivered note is excluded"
            ],
            "expected": "Runtime retained-note equality assertion fails after the starter rejects the fully composed message. The drained finished run has no notes, while active/waiting remain zero."
        },
        {
            "label": "ui-refused-row",
            "path": "crates/ui-egui/src/project.rs",
            "package": "craft-anything-ui-egui",
            "test": "project::tests::retrying_a_refused_message_replaces_only_its_optimistic_feed_row",
            "old": "                    if self.state.feed.get(row) == Some(&item) {\n                        self.state.feed.remove(row);\n                    }",
            "new": "                    if self.state.feed.get(row) == Some(&item) {\n                        let _ = self.state.feed.get(row);\n                    }",
            "assertions": [
                "the rejected optimistic row is withdrawn, but the equal historical request stays"
            ],
            "expected": "Runtime rejected-row count assertion fails (2 rows rather than the one equal historical request)."
        },
        {
            "label": "engine-cleared-note",
            "path": "crates/engine/src/feed.rs",
            "old": "merge_note_deliveries(&mut items, &mut note_deliveries, &saved.items, &saved.note_deliveries)?;",
            "new": "merge_note_deliveries(&mut items, &mut note_deliveries, &[], &[])?;",
            "package": "craft-anything-engine",
            "test": "feed::tests::cleared_note_rows_keep_tombstones_against_stale_writers_and_recovery",
            "assertions": [
                "neither a known row nor an unseen tombstone can revive a cleared delivery"
            ]
        },
        {
            "label": "terminal-hook-acknowledgement",
            "path": "crates/ai/src/rebuild/mod.rs",
            "old": "        while !self.pending_read.is_empty() {",
            "new": "        while false && !self.pending_read.is_empty() {",
            "package": "craft-anything-ai",
            "test": "rebuild::tests::lifecycle_followup::a_ready_run_finishes_the_last_busy_hook_acknowledgement_and_can_still_stop",
            "assertions": [
                "the final no-prompt acknowledgement must meet the copy reservation: Timeout"
            ]
        }
    ]
    for change in review_controls:
        control(change["label"], change["path"], lambda content, change=change: one(content, change["old"], change["new"]),
                change["package"], change["test"], change["assertions"])
else:
    for name in [
        "a_turn_ended_by_a_stopped_check_still_refreshes_the_investigation",
        "a_stopped_check_does_not_wait_for_a_busy_session",
        "checked_cli_submission",
    ]:
        run(name, test_command(ai, name), tests=True)
        clean()
    run(
        "picture-send-smoke",
        ["cargo", "test", "-p", ui, "--test", "smoke", "the_prompt_box_sends_on_enter_with_its_pictures", "--", "--exact"],
        tests=True,
    )
    clean()

run("clippy", ["cargo", "clippy", "-p", engine, "-p", ai, "-p", ui, "--all-targets", "--", "-D", "warnings"])
clean()
if mode == "linux":
    for gate in ["layers", "locks", "secrets"]:
        run(gate, ["cargo", "xtask", gate])
        clean()
print("VALIDATION_COMPLETE", mode, source, formatted_tree, flush=True)

import base64
import os
from pathlib import Path
import re
import subprocess
import sys

logs = Path(os.environ["LIFECYCLE_LOG_DIR"])
logs.mkdir(parents=True, exist_ok=True)
source = os.environ["LIFECYCLE_SOURCE_SHA"]
original_tree = os.environ["LIFECYCLE_SOURCE_TREE"]
mode = sys.argv[1]
def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()
assert git("rev-parse", "HEAD") == source
assert git("rev-parse", "HEAD^{tree}") == original_tree

def run(label, args, failure=None, tests=False):
    print("RUN", label, " ".join(args), flush=True)
    p = subprocess.run(args, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=2700)
    (logs / (label + ".log")).write_text(p.stdout, encoding="utf-8")
    for line in p.stdout.splitlines():
        if re.search(r"^test result:|^running \d+ tests?|^error:|^error\[|panicked at|^test .* FAILED|^error:", line):
            print(line, flush=True)
    if failure is None:
        if p.returncode:
            print(p.stdout[-18000:], flush=True)
            raise RuntimeError(label + " failed with " + str(p.returncode))
        if tests and not re.search(r"running [1-9]\d* tests?", p.stdout):
            raise RuntimeError(label + " ran no tests")
    elif not (p.returncode and "test result: FAILED" in p.stdout and failure in p.stdout and "error[E" not in p.stdout):
        print(p.stdout[-18000:], flush=True)
        raise RuntimeError(label + " did not reach its expected runtime assertion")
    print("RESULT", label, p.returncode, flush=True)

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

def clean():
    subprocess.run(["git", "diff", "--exit-code"], check=True)
    assert git("write-tree") == formatted_tree
    assert git("rev-parse", "HEAD") == source
    print("SOURCE_CHECK", source, formatted_tree, "clean", flush=True)

def test_command(package, name):
    return ["cargo", "test", "-p", package, "--lib", name]
engine = "craft-anything-engine"
ai = "craft-anything-ai"
ui = "craft-anything-ui-egui"
run("cli-build", ["cargo", "build", "-p", "craft-anything-cli"])
clean()
if mode == "linux":
    run("full-crates", ["cargo", "test", "--no-fail-fast", "-p", engine, "-p", ai, "-p", ui], tests=True)
    clean()
else:
    engine_tests = [
        "a_published_reply_wins_interruption_while_a_copy_holds_the_project",
        "an_exclusive_copy_lock_does_not_hide_wait_cancellation_or_the_real_deadline",
        "a_copy_lock_timeout_keeps_the_question_waiter_active",
        "retiring_a_legacy_descendant_prevents_its_first_initializer_from_resuming",
        "legacy_descendant_discovery_preserves_payload_and_coordinates_the_first_reservation",
        "nested_picture_writes_and_parent_deletion_reserve_each_other",
    ]
    for name in engine_tests:
        run(name, test_command(engine, name), tests=True)
        clean()
    run("ai-lifecycle", test_command(ai, "rebuild::tests::lifecycle_followup"), tests=True)
    clean()
    for name in [
        "a_turn_ended_by_a_stopped_check_still_refreshes_the_investigation",
        "a_stopped_check_does_not_wait_for_a_busy_session",
    ]:
        run(name, test_command(ai, name), tests=True)
        clean()
    run("cli-acceptance", test_command(ai, "checked_cli_submission"), tests=True)
    clean()
    run("ai-runs", test_command(ai, "rebuild::runs::tests"), tests=True)
    clean()
    run("ui-project", test_command(ui, "project::tests"), tests=True)
    clean()
    run("picture-send-smoke", ["cargo", "test", "-p", ui, "--test", "smoke", "the_prompt_box_sends_on_enter_with_its_pictures", "--", "--exact"], tests=True)
    clean()

if mode == "linux":
    def control(label, path, transform, package, name, assertion):
        file = Path(path)
        before = file.read_text()
        changed = transform(before)
        assert changed != before, label + " must change production code"
        file.write_text(changed)
        try:
            run(label + "-control", test_command(package, name), failure=assertion)
        finally:
            file.write_text(before)
        clean()
        run(label + "-restored", test_command(package, name), tests=True)
        clean()

    def one(text, old, new):
        assert text.count(old) == 1, repr(old)
        return text.replace(old, new)

    control("cli-preflight", "crates/ai/src/cli_agents/mod.rs",
        lambda text: one(text, "if !report_refusal && acceptance.recv().is_err() {", "if false && !report_refusal && acceptance.recv().is_err() {"),
        ai, "checked_cli_submissions_wait_for_local_validation_and_process_creation", "starting a worker is not acceptance by the native agent")

    def old_order(text):
        start = text.index("        if !notes.is_empty() && !self.pending_read.is_empty() {")
        end = text.index("        if let Some((kind, _)) = &self.self_check {", start)
        return text[:start] + text[end:]
    control("settings-order", "crates/ai/src/rebuild/mod.rs", old_order,
        ai, "older_hook_settings_finish_before_a_newer_prompt_including_busy_acknowledgement", "worker.pending_read.is_empty()")

    control("fresh-refusal", "crates/ai/src/rebuild/mod.rs",
        lambda text: one(text, "if restarting_lost && !self.accepted_in_turn {", "if restarting_lost && self.accepted_in_turn {"),
        ai, "a_refused_fresh_session_returns_the_lost_sessions_notes_once", "assertion")

    def old_scan(text):
        start = text.index("            let before = match scan(ws, &self.stop) {")
        end = text.index("            // The empty turn never reached", start)
        text = text[:start] + "            let before = scan(ws, &self.stop).ok();\n" + text[end:]
        return one(text, "        self.accepted_in_turn = false;\n        self.stop.check()?;\n        if retry {", "        self.accepted_in_turn = false;\n        if retry {")
    control("scan-cancellation", "crates/ai/src/rebuild/mod.rs", old_scan,
        ai, "cancellation_during_a_pre_submit_scan_preserves_the_unreceived_notes", "the cancelled scan cannot start another turn")

    def old_handoff(text):
        start = text.index("            let left = match self.runs.get(&root).map(RebuildRun::try_take_notes).transpose() {")
        end = text.index("            let join =", start)
        return text[:start] + "            let left = self.runs.get(&root).map(RebuildRun::take_notes).unwrap_or_default();\n" + text[end:]
    control("handoff-error", "crates/ui-egui/src/project.rs", old_handoff,
        ui, "a_finished_runs_notes_cannot_start_in_an_opened_replacement", "app.state.toasts.iter()")

    control("published-answer", "crates/engine/src/inbox.rs",
        lambda text: one(text, "                        if published {", "                        if published && false {"),
        engine, "a_published_reply_wins_interruption_while_a_copy_holds_the_project", "Cancelled")

    control("legacy-retirement", "crates/engine/src/workspace/lifecycle.rs",
        lambda text: one(text, "std::fs::remove_file(&manifest).map_err(|error| ToolError::io(manifest.display(), error))?;", "let _ = &manifest;"),
        engine, "retiring_a_legacy_descendant_prevents_its_first_initializer_from_resuming", "reserve_self(false, None, false).is_err()")


    def old_run_owner(text):
        start = text.index("fn run_belongs_to(")
        end = text.index("\n}", start) + len("\n}")
        return text[:start] + "fn run_belongs_to(run: &RebuildRun, ws: &Workspace) -> bool { let _ = (run, ws); true }" + text[end:]
    control("live-run-owner", "crates/ui-egui/src/project.rs", old_run_owner,
        ui, "a_replacement_never_displays_or_controls_the_previous_projects_live_run", "the replacement cannot address the retained old run")

    control("failed-start-retention", "crates/ui-egui/src/project.rs",
        lambda text: one(text, "if !self.resume(Some(message), Some(shown), files) {\n                    self.keep_failed_message(&ws, text, attachments);\n                }",
            "let _ = self.resume(Some(message), Some(shown), files);"),
        ui, "a_failed_start_after_delivery_validation_retains_the_original_request_and_attachments", "Please keep this request")

    def old_queue_owner(text):
        start = text.index("    pub fn queue_position(&self) -> Option<usize> {")
        end = text.index("\n    }", start) + len("\n    }")
        return text[:start] + "    pub fn queue_position(&self) -> Option<usize> { self.workspace.as_ref().and_then(|ws| self.runs.position(&ws.root)) }" + text[end:]
    control("queued-project-owner", "crates/ui-egui/src/project.rs", old_queue_owner,
        ui, "a_replacement_does_not_display_or_cancel_an_older_queued_request", "assertion")

run("clippy", ["cargo", "clippy", "-p", engine, "-p", ai, "-p", ui, "--all-targets", "--", "-D", "warnings"])
clean()
if mode == "linux":
    for gate in ["layers", "locks", "secrets"]:
        run(gate, ["cargo", "xtask", gate])
        clean()
print("VALIDATION_COMPLETE", mode, source, formatted_tree, flush=True)


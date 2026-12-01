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


def run(label, args, failures=(), tests=False):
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
            result.returncode
            and "test result: FAILED" in result.stdout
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
        run(label + "-control", test_command(package, name) + ["--", "--exact"], failures=assertions)
    finally:
        file.write_text(before)
    clean()
    run(label + "-restored", test_command(package, name) + ["--", "--exact"], tests=True)
    clean()


ai = "craft-anything-ai"
ui = "craft-anything-ui-egui"
clean()
run("cli-build", ["cargo", "build", "-p", "craft-anything-cli"])
clean()
for label, package, name in [
    ("ai-lifecycle", ai, "rebuild::tests::lifecycle_followup"),
    ("ai-notes", ai, "rebuild::notes::tests"),
    ("ai-runs", ai, "rebuild::runs::tests"),
    ("ui-project", ui, "project::tests"),
]:
    run(label, test_command(package, name), tests=True)
    clean()

if mode == "linux":
    run("full-crates", ["cargo", "test", "--no-fail-fast", "-p", ai, "-p", ui], tests=True)
    clean()
    review_controls = [{'label': 'terminal-hook-ack',
      'path': 'crates/ai/src/rebuild/mod.rs',
      'old': 'while !self.pending_read.is_empty() {',
      'new': 'while false && !self.pending_read.is_empty() {',
      'package': 'craft-anything-ai',
      'test': 'rebuild::tests::lifecycle_followup::a_ready_run_finishes_the_last_busy_hook_acknowledgement_and_can_still_stop',
      'assertions': ['success cannot drop the last deferred acknowledgement']},
     {'label': 'durable-prompt',
      'path': 'crates/ai/src/rebuild/notes.rs',
      'old': 'match std::fs::rename(pending(dir, id), prompt(dir, id)) {',
      'new': 'match std::fs::remove_file(pending(dir, id)) {',
      'package': 'craft-anything-ai',
      'test': 'rebuild::tests::lifecycle_followup::a_newer_prepared_note_survives_a_restart_after_an_older_hook_ack_times_out',
      'assertions': ['closing the app must not lose an originally durable unaccepted request']},
     {'label': 'accepted-receipt',
      'path': 'crates/ai/src/rebuild/mod.rs',
      'old': 'if let Err(error) = notes::accept_prompt(&notes::notes_dir(inbox), note.id) {',
      'new': 'if false && let Err(error) = notes::accept_prompt(&notes::notes_dir(inbox), note.id) {',
      'package': 'craft-anything-ai',
      'test': 'rebuild::tests::lifecycle_followup::local_acceptance_and_durable_receipts_share_the_copy_reservation',
      'assertions': ['the first copy after acceptance cannot recover an accepted prompt']},
     {'label': 'post-turn-cancel',
      'path': 'crates/ai/src/rebuild/mod.rs',
      'old': 'let after = match scan(ws, &self.stop) {\n'
             '                Ok(fingerprint) => Some(fingerprint),\n'
             '                Err(error) if error.code == ErrorCode::Cancelled => return Err(self.give_back_taken(ws, '
             'error)),\n'
             '                Err(_) => None,\n'
             '            };',
      'new': 'let after = match scan(ws, &self.stop) {\n'
             '                Ok(fingerprint) => Some(fingerprint),\n'
             '                Err(error) if error.code == ErrorCode::Cancelled => None,\n'
             '                Err(_) => None,\n'
             '            };',
      'package': 'craft-anything-ai',
      'test': 'rebuild::tests::lifecycle_followup::cancellation_during_a_post_turn_scan_returns_the_accepted_notes_and_their_answers',
      'assertions': ['a cancelled scan cannot masquerade as changed files']},
     {'label': 'ui-handoff-rejection',
      'path': 'crates/ui-egui/src/project.rs',
      'package': 'craft-anything-ui-egui',
      'test': 'project::tests::a_rejected_note_handoff_keeps_memory_only_notes_for_retry',
      'old': 'self.runs.get(&root).map(RebuildRun::try_pending_notes).transpose()',
      'new': 'self.runs.get(&root).map(RebuildRun::try_take_notes).transpose()',
      'assertions': ['the exact ids, order, timestamps and pictures survive; a hook-delivered note is excluded']},
     {'label': 'ui-refused-row',
      'path': 'crates/ui-egui/src/project.rs',
      'package': 'craft-anything-ui-egui',
      'test': 'project::tests::retrying_a_refused_message_replaces_only_its_optimistic_feed_row',
      'old': 'self.state.feed.remove(row);',
      'new': 'let _ = self.state.feed.get(row);',
      'assertions': ['the rejected optimistic row is withdrawn, but the equal historical request stays']}]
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

run("clippy", ["cargo", "clippy", "-p", ai, "-p", ui, "--all-targets", "--", "-D", "warnings"])
clean()
if mode == "linux":
    for gate in ["layers", "locks", "secrets"]:
        run(gate, ["cargo", "xtask", gate])
        clean()
print("VALIDATION_COMPLETE", mode, source, formatted_tree, flush=True)

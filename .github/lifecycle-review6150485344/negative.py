"""Scoped negative controls against the candidate's unchanged regression tests."""
import json
from pathlib import Path
import re
import subprocess
import sys

BASELINE_SAVE = "pub(super) fn save(ws: &Workspace, opts: &RunOptions) -> Result<(), ToolError> {\n    let Some(saved) = QueuedRequest::from_options(opts) else { return Ok(()) };\n    check_parts(&saved)?;\n    let bytes = serde_json::to_vec(&saved).map_err(|e| ToolError::internal(e.to_string()))?;\n    if bytes.len() as u64 > MAX_BYTES {\n        return Err(ToolError::new(ErrorCode::OverLimit, \"The queued request is too large to keep.\")\n            .with_remediation(\"Shorten the request or attach its material as files.\"));\n    }\n    with_request_lock(ws, || {\n        // A newer or broken record may have appeared since the caller read it.\n        validate(ws)?;\n        if has_started(ws, &saved)? {\n            return Err(already_started());\n        }\n        write_atomic(&ws.root.join(FILE), &bytes)\n    })\n}\n"
AI = "craft-anything-ai"
UI = "craft-anything-ui-egui"
paths = [
    "crates/ai/src/rebuild/mod.rs",
    "crates/ai/src/rebuild/notes.rs",
    "crates/ai/src/rebuild/runs.rs",
    "crates/ai/src/rebuild/queued_request.rs",
    "crates/ui-egui/src/project.rs",
]

def replace_once(text, before, after):
    assert text.count(before) == 1, "negative-control anchor is not unique: " + before
    return text.replace(before, after, 1)

original = {path: Path(path).read_bytes() for path in paths}
report = []
try:
    path = paths[0]
    text = original[path].decode()
    text = replace_once(
        text, 'Err(error) => failures.push(format!("Note {id}: {}", error.message)),',
        'Err(error) => { failures.push(format!("Note {id}: {}", error.message)); return Err(error); },')
    text, count = re.subn(
        r"            if let Some\(origin\) = saved.returned \{.*?\n            \}\n",
        "", text, count=1, flags=re.S)
    assert count == 1, "missing legacy-origin restore"
    text = replace_once(text, "&mut submitted_prompt", "&mut prompt.to_string()")
    text = replace_once(text, "&mut fresh, wait_for_builder_retry", "&mut fresh.clone(), wait_for_builder_retry")
    Path(path).write_text(text)

    path = paths[1]
    text = original[path].decode()
    begin = text.index("pub(super) fn begin_prompt(")
    end = text.index("\npub(super) fn refuse_prompt(", begin)
    block = replace_once(text[begin:end], "    let _submission = submission_lock(dir)?;\n", "")
    Path(path).write_text(text[:begin] + block + text[end:])

    path = paths[2]
    text = original[path].decode()
    assert text.count("self.insert_run(root, run);") == 2
    Path(path).write_text(text.replace("self.insert_run(root, run);", "self.runs.insert(root, run);"))

    path = paths[3]
    text = original[path].decode()
    begin = text.index("pub(super) fn save(")
    end = text.index("\nfn already_started()", begin)
    Path(path).write_text(text[:begin] + BASELINE_SAVE + text[end:])

    path = paths[4]
    text = original[path].decode()
    text = replace_once(
        text, "if project.as_ref().is_some_and(|project| crate::manage::project_busy(self, project)) {",
        "if self.runs.is_running(run_root(&ws)) || self.runs.position(run_root(&ws)).is_some() {")
    text = replace_once(
        text, "*self.pending_attach_checks.entry(ProjectKey::from(identity)).or_default() += 1;",
        "self.pending_attach_checks.retain(|key, _| key.0.root() != identity.root() || key == &ProjectKey::from(identity));\n"
        "                *self.pending_attach_checks.entry(ProjectKey::from(identity)).or_default() += 1;")
    Path(path).write_text(text)

    cases = [
        (AI, "a_confirmed_return_attempts_every_note_and_retries_each_original_identity"),
        (AI, "a_returned_legacy_identity_survives_recovery_and_runtime_carried_snapshots"),
        (AI, "an_empty_fresh_turn_retries_its_actual_prompt_without_reopening_the_lost_session"),
        (AI, "competing_workers_claim_a_carried_note_only_once"),
        (AI, "same_project_restarts_preserve_unpolled_usage_and_completion"),
        (AI, "a_large_legacy_request_can_wait_for_a_slot_without_rewriting_its_backup"),
        (UI, "attaching_a_replacement_uses_its_saved_builder_and_consumes_only_accepted_make_requests"),
        (UI, "a_late_picker_cannot_replace_a_new_generations_pending_picture_checks"),
    ]
    for crate, test in cases:
        command = ["cargo", "test", "--locked", "-p", crate, "--lib", test, "--", "--nocapture"]
        print("NEGATIVE_CONTROL_RUN", test, flush=True)
        result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
        print(result.stdout, flush=True)
        runtime_failure = result.returncode == 101 and re.search(r"test result: FAILED\. 0 passed; 1 failed;", result.stdout) is not None
        report.append({"test": test, "exit": result.returncode, "runtime_failure": runtime_failure})
        print("NEGATIVE_CONTROL_RESULT", json.dumps(report[-1]), flush=True)
        if not runtime_failure:
            raise RuntimeError("The scoped negative control did not reach the expected single runtime failure: " + test)
finally:
    for path, data in original.items():
        Path(path).write_bytes(data)
    subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
    print("NEGATIVE_CONTROL_RESTORATION", "source restored byte for byte", flush=True)
print("NEGATIVE_CONTROLS_COMPLETE", json.dumps(report), flush=True)


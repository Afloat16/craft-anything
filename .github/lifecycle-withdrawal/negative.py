"""Restore only the preceding withdrawal behavior; keep the positive regression unchanged."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

BASELINE_SOURCE = "6b1aac8a552b3918cc10acbf6c825c64b3ab63d2"
BASELINE_FUNCTION = "pub fn take_back(dir: &Path, id: u64) -> Result<bool, craft_anything_evidence::ToolError> {\n    if sending(dir, id).try_exists().map_err(|error| craft_anything_evidence::ToolError::io(dir.display(), error))? {\n        return Err(craft_anything_evidence::ToolError::new(\n            craft_anything_evidence::ErrorCode::FileChanged,\n            \"This note may already have reached the builder and cannot be taken back until its submission is checked.\",\n        ));\n    }\n    let mut removed = false;\n    for path in [pending(dir, id), prompt(dir, id)] {\n        match std::fs::remove_file(&path) {\n            Ok(()) => removed = true,\n            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}\n            Err(error) => return Err(craft_anything_evidence::ToolError::io(path.display(), error)),\n        }\n    }\n    Ok(removed)\n}\n"
TEST = "rebuild::notes::tests::a_withdrawal_cannot_remove_a_note_during_another_workers_submission"
path = Path("crates/ai/src/rebuild/notes.rs")
original = path.read_bytes()
text = original.decode("utf-8")
begin = text.index("pub fn take_back(")
end = text.index("\n/// Claim a waiting note", begin)
patched = text[:begin] + BASELINE_FUNCTION + text[end:]
tests = "#[cfg(test)]\nmod tests"
assert text[text.index(tests):] == patched[patched.index(tests):], "negative control changed a regression"
report = None
try:
    path.write_text(patched, encoding="utf-8")
    print("NEGATIVE_CONTROL_BASELINE", BASELINE_SOURCE, "tests-sha256", hashlib.sha256(text[text.index(tests):].encode()).hexdigest(), flush=True)
    print("NEGATIVE_CONTROL_DIFF_BEGIN", flush=True)
    subprocess.run(["git", "diff", "--no-ext-diff", "--", str(path)], check=True)
    print("NEGATIVE_CONTROL_DIFF_END", flush=True)
    command = ["cargo", "test", "--locked", "-p", "craft-anything-ai", "--lib", TEST, "--", "--exact", "--nocapture"]
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
    print(result.stdout, flush=True)
    failed = result.returncode == 101 and re.search(r"test result: FAILED\. 0 passed; 1 failed; 0 ignored;", result.stdout) is not None
    report = {"test": TEST, "returncode": result.returncode, "single_runtime_failure": failed}
    print("NEGATIVE_CONTROL_RESULT", json.dumps(report), flush=True)
    if not failed:
        raise RuntimeError("The preceding withdrawal behavior did not reach the expected single runtime failure")
finally:
    path.write_bytes(original)
    subprocess.run(["git", "diff", "--exit-code", "--no-ext-diff"], check=True)
    print("NEGATIVE_CONTROL_RESTORATION", "source restored byte for byte", flush=True)
print("NEGATIVE_CONTROL_COMPLETE", json.dumps(report), flush=True)

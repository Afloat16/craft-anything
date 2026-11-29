#!/usr/bin/env bash
set -euo pipefail
source_file=crates/engine/src/feed.rs
trap 'git restore -- "$source_file"' EXIT
python3 - <<'PY'
from pathlib import Path
path = Path("crates/engine/src/feed.rs")
source = path.read_text()
backup = "    if let Some((backup, bytes)) = backup.as_ref().zip(damaged.as_ref()) {\n        keep_damaged(root, backup, bytes)?;\n    }\n"
anchor = "    let saved = Saved { version: FEED_VERSION, items };\n"
assert source.count(backup) == 1
assert source.count(anchor) == 1
path.write_text(source.replace(backup, "").replace(anchor, backup + anchor))
PY
set +e
cargo test --locked -p craft-anything-engine --lib feed::tests::oversized_save_retries_leave_damaged_bytes_without_recovery_copies -- --exact > "$RUNNER_TEMP/feed-size-control.log" 2>&1
control_status=$?
set -e
cat "$RUNNER_TEMP/feed-size-control.log"
git restore -- "$source_file"
trap - EXIT
if [ "$control_status" -eq 0 ]; then
    echo "The regression did not detect backup-before-size-check ordering."
    exit 1
fi
python3 - "$RUNNER_TEMP/feed-size-control.log" <<'PY'
from pathlib import Path
import re
import sys

log = re.sub(r"\x1b\[[0-9;]*m", "", Path(sys.argv[1]).read_text(errors="replace"))
markers = [
    "a rejected save must not create a recovery folder or copy",
    "test feed::tests::oversized_save_retries_leave_damaged_bytes_without_recovery_copies ... FAILED",
    "test result: FAILED. 0 passed; 1 failed;",
]
for marker in markers:
    assert marker in log, f"the control must reach its intended size-ordering assertion: {marker}"
PY
git diff --exit-code
echo "Regression control rejected the original backup-before-size-check ordering."

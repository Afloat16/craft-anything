#!/usr/bin/env bash
set -euo pipefail
source_path=crates/ui-egui/src/lib.rs
test_name=project::tests::calling_a_build_done_during_loading_displays_the_saved_completion_once
source_copy=$(mktemp)
control_log="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/craft-receipts-done-control.log"
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
python3 - "$source_path" <<'PY'
from pathlib import Path
import sys

p = Path(sys.argv[1])
s = p.read_text()
old = '''                    // The tool saved the completion. Replace any older read so this row is
                    // shown once whether that worker saw the save before or after it finished.
                    let ws = ws.clone();
                    self.read_conversation(&ws);
'''
new = '''                    // What the tool added to the saved conversation.
                    let text = craft_anything_engine::tools::project_tools::CALLED_DONE.to_string();
                    self.state.feed.push(craft_anything_engine::feed::FeedItem::Step { step: craft_anything_engine::workspace::Step::Done, text });
'''
start = s.index('            ("project_build_finish", Ok(v)) => {')
end = s.index('                self.toast(tr("Called done. A new message carries on from here."), false);', start)
block = s[start:end]
assert block.count(old) == 1, "the exact completion-refresh production block must appear once"
assert s.count(old) == 1, "the production anchor must be unique"
s = s[:start] + block.replace(old, new, 1) + s[end:]
p.write_text(s)
PY
set +e
cargo test --locked -p craft-anything-ui-egui --lib "$test_name" -- --exact > "$control_log" 2>&1
control_status=$?
set -e
cp "$source_copy" "$source_path"
rm -f "$source_copy"
trap - EXIT
cat "$control_log"
test "$control_status" -ne 0
rg -Fq "test $test_name ... FAILED" "$control_log"
rg -Fq 'test result: FAILED. 0 passed; 1 failed;' "$control_log"
rg -Fq 'the same saved completion is neither lost nor appended twice' "$control_log"
git diff --exit-code HEAD -- "$source_path"

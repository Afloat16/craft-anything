#!/usr/bin/env bash
set -euo pipefail
control_mode=${1:?choose ask, retry, answer-read, receipt-read, or root-lock}
case "$control_mode" in
  ask)
    source_path=crates/ai/src/rebuild/feed.rs
    crate=craft-anything-ai
    test_name=rebuild::feed::tests::a_late_ask_keeps_the_saved_reply_without_an_unanswered_copy
    ;;
  retry)
    source_path=crates/engine/src/inbox.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::consumption_between_the_publication_check_and_request_open_keeps_exact_retries_idempotent
    ;;
  answer-read)
    source_path=crates/engine/src/inbox.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::consuming_an_answer_between_metadata_and_read_does_not_leave_a_false_read_error
    ;;
  receipt-read)
    source_path=crates/engine/src/inbox.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::publication_reads_the_confirmed_receipt_after_an_answer_is_consumed
    ;;
  root-lock)
    source_path=crates/engine/src/workspace.rs
    crate=craft-anything-engine
    test_name=workspace::tests::a_project_is_renamed_duplicated_and_deleted_without_touching_the_persons_files
    ;;
  *) exit 2 ;;
esac
source_copy=$(mktemp)
control_log="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/craft-receipts-review-${control_mode}-control.log"
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
python3 - "$control_mode" "$source_path" <<'PY'
from pathlib import Path
import sys
mode, name = sys.argv[1:]
p = Path(name)
s = p.read_text()
if mode == 'ask':
    start = s.index('        RunEvent::Ask(r) => {')
    end = s.index('        RunEvent::Checked(c) =>', start)
    s = s[:start] + '        RunEvent::Ask(r) => feed.push(FeedItem::Ask { request: r.clone(), answer: None, submission: None }),\n' + s[end:]
elif mode == 'retry':
    start = s.index('    fn answer_open_error(')
    end = s.index('    /// Post a request; returns its id.', start)
    before = '''        if self.already_published(id, answer, receipt)? {
            return delivery::sync_directory(&self.dir);
        }
'''
    block = s[start:end]
    assert block.count(before) == 1
    s = s[:start] + block.replace(before, '', 1) + s[end:]
elif mode == 'answer-read':
    before = '        Err(error) if error.code == ErrorCode::NotFound && !request_entry_exists(path)? => return Ok(None),\n'
    assert s.count(before) == 1
    s = s.replace(before, '')
elif mode == 'receipt-read':
    before = '''            // The waiter confirms before removing the answer. Observe that receipt after the
            // absent answer, rather than projecting an earlier staged snapshot as undelivered.
            let receipt = delivery::read(&self.dir, id)?;
'''
    assert s.count(before) == 1
    s = s.replace(before, '')
elif mode == 'root-lock':
    # Reintroduce the initial receipt source's retroactive ownership of a root app filename.
    start = s.index('pub const OWN_NAMES: &[&str] = &[')
    at = s.index('    crate::feed::FEED_FILE,\n', start) + len('    crate::feed::FEED_FILE,\n')
    s = s[:at] + '    "feed.lock",\n' + s[at:]
p.write_text(s)
PY
set +e
cargo test --locked -p "$crate" --lib "$test_name" -- --exact > "$control_log" 2>&1
control_status=$?
set -e
cp "$source_copy" "$source_path"
rm -f "$source_copy"
trap - EXIT
cat "$control_log"
test "$control_status" -ne 0
python3 - "$control_log" "$test_name" "$control_mode" <<'PY'
from pathlib import Path
import re
import sys

log = re.sub(r"\x1b\[[0-9;]*m", "", Path(sys.argv[1]).read_text(errors="replace"))
intended = {
    "ask": "a delayed relay must not revive an already answered request",
    "retry": "an exact reply consumed before opening its request is still delivered",
    "answer-read": "a consumed answer is absent rather than an unreadable retained answer",
    "receipt-read": "consumption must not undo delivery evidence",
    "root-lock": "an existing root feed.lock must remain the person's app content",
}[sys.argv[3]]
for marker in [f"test {sys.argv[2]} ... FAILED", "test result: FAILED. 0 passed; 1 failed;", intended]:
    assert marker in log, f"the control must execute its intended failing test: {marker}"
PY
git diff --exit-code HEAD -- "$source_path"

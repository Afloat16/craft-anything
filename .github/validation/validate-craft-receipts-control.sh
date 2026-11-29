#!/usr/bin/env bash
set -euo pipefail
control_mode=${1:?choose publication, merge, live, or snapshot}
case "$control_mode" in
  publication)
    source_path=crates/engine/src/inbox.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::persistence_failure_leaves_the_request_waiting_without_publishing
    ;;
  merge)
    source_path=crates/engine/src/feed.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::separate_requests_keep_both_replies_when_their_writers_loaded_the_same_feed
    ;;
  live)
    source_path=crates/ai/src/rebuild/feed.rs
    crate=craft-anything-ai
    test_name=rebuild::feed::tests::a_failed_live_reply_save_does_not_become_an_in_memory_submission
    ;;
  snapshot)
    source_path=crates/ai/src/rebuild/mod.rs
    crate=craft-anything-ai
    test_name=rebuild::snapshot_tests::a_busy_snapshot_returns_without_waiting_and_keeps_queued_events
    ;;
  *) exit 2 ;;
esac
source_copy=$(mktemp)
control_log="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/craft-receipts-${control_mode}-control.log"
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
python3 - "$control_mode" "$source_path" <<'PY'
from pathlib import Path
import sys
mode, name = sys.argv[1:]
p = Path(name)
s = p.read_text()
if mode == 'publication':
    # Restore the pre-receipt callers' publish-before-save ordering inside the new API.
    before = '        persist(&request, receipt)?;\n'
    after = '        craft_anything_platform::fs::write_atomic_private(&answer_path, answer_bytes)?;\n'
    assert s.count(before) == 1 and s.count(after) == 1
    s = s.replace(before, '').replace(after, after + before)
elif mode == 'merge':
    # Reproduce the old stale-snapshot overwrite while retaining the real OS-lock path.
    before = '        merge_submissions(root, &mut items, saved)?;'
    assert s.count(before) == 1
    s = s.replace(before, '        let _ = saved;')
elif mode == 'live':
    # Restore mutation of the live writer before a failed save returns.
    start = s.index('    pub(super) fn persist_submission(')
    end = s.index('\n    fn save(', start)
    part = s[start:end]
    assert part.count('let mut candidate = self.feed.clone();') == 1
    part = part.replace('        let mut candidate = self.feed.clone();\n', '')
    part = part.replace('        self.feed = candidate;\n', '')
    part = part.replace('candidate', 'self.feed')
    s = s[:start] + part + s[end:]
elif mode == 'snapshot':
    # The old drain-and-forget boundary loses bookkeeping. Keep try_lock nonblocking so
    # the busy-lock regression fails by assertion instead of hanging on a blocking lock.
    start = s.index('    pub fn try_snapshot(')
    end = s.index('\n    /// Answer a question', start)
    part = s[start:end]
    drain = '        let events = self.rx.try_iter().collect();\n'
    lock = '        let feed = match self.feed.try_lock() {'
    assert part.count(drain) == 1 and part.count(lock) == 1
    part = part.replace(drain, '').replace(lock, drain + lock)
    s = s[:start] + part + s[end:]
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
grep -Fq "test $test_name ... FAILED" "$control_log"
grep -Fq 'test result: FAILED. 0 passed; 1 failed;' "$control_log"
git diff --exit-code HEAD -- "$source_path"

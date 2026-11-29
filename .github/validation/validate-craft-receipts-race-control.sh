#!/usr/bin/env bash
set -euo pipefail
control_mode=${1:?choose a receipt race control}
case "$control_mode" in
  stale-feed)
    source_path=crates/engine/src/feed.rs
    crate=craft-anything-engine
    test_name=feed::tests::a_failed_new_retry_does_not_block_a_stale_runs_later_events
    ;;
  post-replace)
    source_path=crates/ai/src/rebuild/feed.rs
    crate=craft-anything-ai
    test_name=rebuild::feed::tests::a_reply_replaced_before_a_sync_error_stays_visible_but_unconfirmed
    ;;
  replacement-read)
    source_path=crates/ui-egui/src/project.rs
    crate=craft-anything-ui-egui
    test_name=project::tests::a_replacement_read_keeps_unsaved_rows_until_the_run_adopts_them
    ;;
  unqueue)
    source_path=crates/ui-egui/src/project.rs
    crate=craft-anything-ui-egui
    test_name=project::tests::pausing_a_queued_follow_up_does_not_restore_it_when_reopened
    ;;
  publication-race)
    source_path=crates/engine/src/inbox.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::publication_pairs_a_changed_retry_with_its_current_submission
    ;;
  retired-wait)
    source_path=crates/engine/src/inbox.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::an_unreadable_wait_retires_its_question_without_changing_evidence
    ;;
  confirmation)
    source_path=crates/engine/src/inbox.rs
    crate=craft-anything-engine
    test_name=inbox::delivery_tests::a_failed_confirmation_sync_keeps_publication_evidence_for_retry
    ;;
  *) exit 2 ;;
esac
source_copy=$(mktemp)
control_log="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/craft-receipts-race-${control_mode}-control.log"
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
python3 - "$control_mode" "$source_path" <<'PY'
from pathlib import Path
import sys

mode, name = sys.argv[1:]
p = Path(name)
s = p.read_text()
if mode == 'stale-feed':
    before = '''        // A different staged receipt can belong to a retry whose feed save failed. It does
        // not supersede the reply already on disk. Keep that reply while retaining this
        // writer's other events, rather than making every later save fail on its stale row.
        *local = item;
'''
    after = '''        if current.as_deref() == Some(saved_id.as_str()) {
            *local = item;
            continue;
        }
        return Err(ToolError::new(ErrorCode::FileChanged, "A saved reply no longer matches this conversation's delivery record.")
            .with_remediation("Nothing was written. Reopen the project to keep its current replies, then retry."));
'''
elif mode == 'post-replace':
    before = '''            // Replacement can succeed before its directory sync fails. Refresh only replies
            // actually present on disk, preserving this run's unsaved events and read guard.
            // A pre-write failure must not turn the attempted reply into saved history.
            if let Ok(ws) = Workspace::open(&self.root) {
                for saved in load(&ws) {
                    let FeedItem::Ask { request, submission: Some(_), .. } = &saved else { continue };
                    if let Some(local) = self.feed.iter_mut().find(|item| matches!(item, FeedItem::Ask { request: local, .. } if local.id == request.id)) {
                        *local = saved;
                    } else {
                        self.feed.push(saved);
                    }
                }
            }
'''
    after = ''
elif mode == 'replacement-read':
    before = '''        // A replacement read (for example, after a language change) still owes the local
        // rows added after the original snapshot began. A different run owns its own feed.
        let previous = self.conversation_jobs.reading.take().filter(|read| read.root == ws.root && read.run == started);
        let retained_items = previous.as_ref().map_or(self.state.feed.len(), |read| read.retained_items.min(self.state.feed.len()));
        // Disk reads cannot include synthetic events from a failed queued start. A fresh
        // live snapshot does include its writer's events and must not replay them again.
        let events = previous.filter(|read| !read.from_run && !from_run).map_or_else(Vec::new, |read| read.events);
'''
    after = '''        let retained_items = self.state.feed.len();
        let events = Vec::new();
'''
elif mode == 'unqueue':
    before = '''            Stopped::Unqueued => {
                self.conversation_jobs.queued.remove(&root);
'''
    after = '''            Stopped::Unqueued => {
'''
elif mode == 'publication-race':
    before = '''                let current = delivery::read(&self.dir, id)?;
                if receipt.as_ref().map(|receipt| (&receipt.submission, &receipt.answer_sha256))
                    != current.as_ref().map(|receipt| (&receipt.submission, &receipt.answer_sha256))
                {
                    continue;
                }
'''
    after = '''                let current = receipt;
'''
elif mode == 'retired-wait':
    before = '''                            // A transient read can recover while this caller is still waiting.
                            // Once it stops, its question must not accept an orphaned reply.
                            if cancelled() || start.elapsed() >= timeout {
                                return Err(self.retire_failed_wait(id, &req, &request, error));
                            }
'''
    after = '''                            // Restore the earlier error return without retiring the request.
                            if cancelled() || start.elapsed() >= timeout {
                                return Err(error);
                            }
'''
elif mode == 'confirmation':
    before = '''                            receipt.map_or(Ok(()), |receipt| delivery::confirm(&self.dir, receipt))?;
                            sync(&self.dir)?;
'''
    after = '''                            receipt.map_or(Ok(()), |receipt| delivery::confirm(&self.dir, receipt))?;
                            if sync(&self.dir).is_err() {
                                return Ok(Some(answer));
                            }
'''
else:
    raise AssertionError(mode)
assert s.count(before) == 1, f'{mode}: the intended production block must be unique'
s = s.replace(before, after, 1)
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
    'stale-feed': 'a failed newer retry must not block later run events',
    'post-replace': 'a completed replacement stays visible after its sync error',
    'replacement-read': 'a replacement read preserves the unsaved follow-up',
    'unqueue': 'an explicitly unqueued follow-up cannot reappear from the display cache',
    'publication-race': 'publication must carry the current submission identity',
    'retired-wait': 'an abandoned unreadable wait must not leave a question accepting replies',
    'confirmation': 'confirmation failure must not hand the answer to its caller',
}[sys.argv[3]]
for marker in [f'test {sys.argv[2]} ... FAILED', 'test result: FAILED. 0 passed; 1 failed;', intended]:
    assert marker in log, f'the control must execute its intended failing test: {marker}'
PY
git diff --exit-code HEAD -- "$source_path"

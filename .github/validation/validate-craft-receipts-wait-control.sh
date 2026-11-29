#!/usr/bin/env bash
set -euo pipefail
control_mode=${1:?choose permanent-error, access-budget, or partial-retirement}
source_path=crates/engine/src/inbox.rs
case "$control_mode" in
  permanent-error)
    test_name=inbox::delivery_tests::a_replaced_answer_cannot_borrow_a_different_submissions_receipt
    ;;
  access-budget)
    test_name=inbox::delivery_tests::persistent_access_errors_stop_before_the_question_timeout
    ;;
  partial-retirement)
    test_name=inbox::delivery_tests::a_request_tombstoned_before_withdrawal_error_still_hands_out_its_answer_once
    ;;
  *) exit 2 ;;
esac
source_copy=$(mktemp)
control_log="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/craft-receipts-wait-${control_mode}-control.log"
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
python3 - "$control_mode" "$source_path" <<'PY'
from pathlib import Path
import sys

mode, name = sys.argv[1:]
p = Path(name)
s = p.read_text()
if mode in ('permanent-error', 'access-budget'):
    before = '    matches!(error.code, ErrorCode::FileError | ErrorCode::NoPermission) && since.get_or_insert_with(Instant::now).elapsed() < WAIT_READ_RETRY\n'
    if mode == 'permanent-error':
        after = '    since.get_or_insert_with(Instant::now).elapsed() < WAIT_READ_RETRY\n'
    else:
        after = '    matches!(error.code, ErrorCode::FileError | ErrorCode::NoPermission)\n'
elif mode == 'partial-retirement':
    before = '''        if let Err(mut error) = withdraw(&self.path(id, "request")?, request) {
            if matches!(self.request_withdrawn(id), Ok(true)) {
                // Truncation may end the request before its sync reports an error. A later
                // wait cannot recover this answer from a terminal request, so hand it out
                // once now. Only this fresh path observation proves that runtime state.
                log::warn!("The question ended, but completing its withdrawal failed: {}", error.for_people());
            } else {
                let guidance = "No answer was returned. Keep the saved answer and delivery record unchanged, restore access to the inbox, then retry waiting for this question.";
                let guidance = error.remediation.take().map_or_else(|| guidance.to_string(), |previous| format!("{previous} {guidance}"));
                return Err(error.with_remediation(guidance));
            }
        }
'''
    after = '''        withdraw(&self.path(id, "request")?, request)?;
'''
else:
    raise AssertionError(mode)
assert s.count(before) == 1, f'{mode}: the intended production block must be unique'
p.write_text(s.replace(before, after, 1))
PY
set +e
cargo test --locked -p craft-anything-engine --lib "$test_name" -- --exact > "$control_log" 2>&1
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
    'permanent-error': 'a permanent answer mismatch must not poll again',
    'access-budget': "persistent access failures must not use the question's full timeout",
    'partial-retirement': 'a request already terminal after a withdrawal error must hand out its answer once',
}[sys.argv[3]]
for marker in [f'test {sys.argv[2]} ... FAILED', 'test result: FAILED. 0 passed; 1 failed;', intended]:
    assert marker in log, f'the control must execute its intended failing test: {marker}'
PY
git diff --exit-code HEAD -- "$source_path"

#!/usr/bin/env bash
set -euo pipefail
source_path=crates/engine/src/inbox.rs
test_name=inbox::delivery_tests::a_transient_confirmation_sync_error_recovers_in_the_same_wait
source_copy=$(mktemp)
control_log="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/craft-receipts-finalization-control.log"
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
python3 - "$source_path" <<'PY_MUTATE'
from pathlib import Path
import sys
p = Path(sys.argv[1])
s = p.read_text()
before = '                        Ok(Observation::Published(answer, receipt)) => {\n                            match self.finish_wait_using(id, &request, answer, receipt, &mut sync, withdraw_request) {\n                                Ok(answer) => return Ok(Some(answer)),\n                                Err(mut error) => {\n                                    // The tool callers wait only once for this ID. Retry transient\n                                    // finalization failures here, releasing the reservation below\n                                    // and re-reading publication before another attempt. A healthy\n                                    // Published read must not reset this separate, anchored budget.\n                                    if !matches!(error.code, ErrorCode::FileError | ErrorCode::NoPermission)\n                                        || finalization_error_since.get_or_insert_with(Instant::now).elapsed() >= WAIT_FINALIZATION_RETRY\n                                        || cancelled()\n                                        || start.elapsed() >= timeout\n                                    {\n                                        let guidance = format!(\n                                            "No answer was returned for inbox request {id}. Keep its saved answer and delivery record unchanged and restore access to the inbox. Recovery requires an inbox caller to wait on this same ID; asking the question or approval tool again creates a new request."\n                                        );\n                                        let guidance = match error.remediation.take() {\n                                            Some(previous) => format!("{previous} {guidance}"),\n                                            None => guidance,\n                                        };\n                                        return Err(error.with_remediation(guidance));\n                                    }\n                                }\n                            }\n                        }\n'
after = '                        Ok(Observation::Published(answer, receipt)) => {\n                            return self.finish_wait_using(id, &request, answer, receipt, &mut sync, withdraw_request).map(Some);\n                        }\n'
timer = '        let mut finalization_error_since = None;\n'
assert s.count(before) == 1, 'the exact finalization retry branch must be unique'
assert s.count(timer) == 1, 'the finalization retry timer must be unique'
p.write_text(s.replace(before, after, 1).replace(timer, '', 1))
PY_MUTATE
set +e
cargo test --locked -p craft-anything-engine --lib "$test_name" -- --exact > "$control_log" 2>&1
control_status=$?
set -e
cp "$source_copy" "$source_path"
rm -f "$source_copy"
trap - EXIT
cat "$control_log"
test "$control_status" -ne 0
python3 - "$control_log" "$test_name" <<'PY_ASSERT'
from pathlib import Path
import re
import sys
log = re.sub(r"\x1b\[[0-9;]*m", "", Path(sys.argv[1]).read_text(errors="replace"))
for marker in [f'test {sys.argv[2]} ... FAILED', 'test result: FAILED. 0 passed; 1 failed;', 'a single wait must recover its published answer after a transient finalization failure']:
    assert marker in log, f'the old finalization control must execute its intended failing test: {marker}'
PY_ASSERT
git diff --exit-code HEAD -- "$source_path"

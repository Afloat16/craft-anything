#!/usr/bin/env bash
set -euo pipefail
source_file=crates/ai/src/rebuild/mod.rs
trap 'git restore -- "$source_file"' EXIT
git show 25e2aea120f6a4170e67c4c56b30498aa78fb8db:"$source_file" > "$source_file"
set +e
cargo test --locked -p craft-anything-ai --lib the_check_retry_uses_generic_guidance_only_when_none_was_supplied -- --nocapture > "$RUNNER_TEMP/retry-control.log" 2>&1
control_status=$?
set -e
cat "$RUNNER_TEMP/retry-control.log"
git restore -- "$source_file"
trap - EXIT
if [ "$control_status" -eq 0 ]; then
    echo "The regression did not detect discarded recovery guidance."
    exit 1
fi
if ! grep -Fq 'keep the supplied guidance, including an explicit empty value' "$RUNNER_TEMP/retry-control.log"; then
    echo "The control failed for a reason other than the intended regression."
    exit 1
fi
git diff --exit-code
echo "Regression control rejected the original discarded recovery guidance."

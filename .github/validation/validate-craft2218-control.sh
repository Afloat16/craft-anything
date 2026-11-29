#!/usr/bin/env bash
set -euo pipefail
source_path=crates/ai/src/rebuild/kinds/website.rs
source_copy=$(mktemp)
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
git show c01f059fd594b262bfa73db1f131d3beca0b8907:"$source_path" > "$source_path"
set +e
cargo test --locked -p craft-anything-ai --lib rebuild::kinds::website::inventory_tests::an_interrupted_state_study_does_not_block_later_checks -- --exact > "$RUNNER_TEMP/craft2218-control.log" 2>&1
control_status=$?
set -e
cp "$source_copy" "$source_path"
rm -f "$source_copy"
trap - EXIT
cat "$RUNNER_TEMP/craft2218-control.log"
test "$control_status" -ne 0
grep -Fq 'test rebuild::kinds::website::inventory_tests::an_interrupted_state_study_does_not_block_later_checks ... FAILED' "$RUNNER_TEMP/craft2218-control.log"
grep -Fq 'test result: FAILED. 0 passed; 1 failed;' "$RUNNER_TEMP/craft2218-control.log"
git diff --exit-code HEAD -- "$source_path"

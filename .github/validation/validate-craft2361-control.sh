#!/usr/bin/env bash
set -euo pipefail
source_path=crates/formats/src/ai_model.rs
source_copy=$(mktemp)
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy"' EXIT
git show 221e8596ea69fa6f94b547f8ac37b06fb66d3dbb:"$source_path" > "$source_path"
set +e
cargo test --locked -p craft-anything-formats --test safetensors_layout safetensors_fp8_types_keep_their_quantization_labels -- --exact > "$RUNNER_TEMP/craft2361-control.log" 2>&1
control_status=$?
set -e
cp "$source_copy" "$source_path"
rm -f "$source_copy"
trap - EXIT
cat "$RUNNER_TEMP/craft2361-control.log"
test "$control_status" -ne 0
grep -Fq 'test safetensors_fp8_types_keep_their_quantization_labels ... FAILED' "$RUNNER_TEMP/craft2361-control.log"
grep -Fq 'test result: FAILED. 0 passed; 1 failed;' "$RUNNER_TEMP/craft2361-control.log"
git diff --exit-code HEAD -- "$source_path"

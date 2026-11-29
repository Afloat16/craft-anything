#!/usr/bin/env bash
set -euo pipefail
source_path=crates/ai/src/rebuild/kinds/website_language.rs
source_copy=$(mktemp)
control_log=$(mktemp)
cp "$source_path" "$source_copy"
trap 'cp "$source_copy" "$source_path"; rm -f "$source_copy" "$control_log"' EXIT
python3 - <<'PY'
from pathlib import Path
p = Path('crates/ai/src/rebuild/kinds/website_language.rs')
s = p.read_text()
start = s.index('pub(super) fn translation_requested(')
end = s.index('\npub(super) fn state_claim(', start)
s = s[:start] + '''pub(super) fn translation_requested(language: Option<&WebsiteLanguage>, _original: Option<&Value>) -> bool {
    matches!(language, Some(WebsiteLanguage::Requested { .. }))
}
''' + s[end:]
p.write_text(s)
PY
set +e
cargo test --locked -p craft-anything-ai --lib rebuild::kinds::website_language::tests::same_language_requests_keep_missing_words_and_headings_in_refinement -- --exact > "$control_log" 2>&1
control_status=$?
set -e
cp "$source_copy" "$source_path"
cat "$control_log"
test "$control_status" -ne 0
grep -Fq 'a matching declaration cannot replace the content check' "$control_log"
grep -Fq 'test result: FAILED. 0 passed; 1 failed;' "$control_log"
git diff --exit-code HEAD -- "$source_path"
rm -f "$source_copy" "$control_log"
trap - EXIT
echo "The unchanged regression rejected the prior behavior that treated any language request as translation."

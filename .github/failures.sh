#!/bin/sh
# What failed in the output of `cargo test`: the names first, then what each test said.
#
#   .github/failures.sh tests.log
set -eu
log=$1
[ -s "$log" ] || { echo "No test ran."; exit 0; }

echo "## Failed"
echo
grep -E '^test .* \.\.\. FAILED$' "$log" | sed 's/^test \(.*\) \.\.\. FAILED$/- `\1`/' | sort -u
grep -E '^error(\[|:)' "$log" | grep -vE 'test failed, to rerun|targets? failed' | sed 's/^/- /' || true
# Cargo says so after a minute.
grep 'has been running for over' "$log" | sed 's/^test \([^ ]*\) .*/\1/' | sort -u |
    while read -r name; do
        grep -qE "^test $name \.\.\. " "$log" || echo "- \`$name\` had not ended"
    done
echo
echo "## What they said"
echo
echo '```'
# From "---- name stdout ----" to the list of names at the end.
awk '/^---- .* ----$/ { on = 1 } /^failures:$/ { on = 0 } on' "$log" | cut -c 1-600
echo '```'

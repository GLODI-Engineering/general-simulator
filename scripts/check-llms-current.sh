#!/usr/bin/env bash
# book/llms.txt and book/llms-full.txt are what their sources under book/ generate (#252).
#
# Both files are committed, and llms-full.txt embeds whole chapters, so an edit to a chapter --
# or a regenerated component reference -- leaves them stale until someone reruns the generator.
# This needs only Python's standard library, so it is part of scripts/gates.sh rather than a
# check that only CI could run; CI's fast `llms-fresh` job runs this same script.
#
# Compared against the working tree, not against HEAD: a regenerated but uncommitted pair is
# current, and a stale one is reported without being left rewritten -- the gate leaves the tree
# as it found it.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

files=(book/llms.txt book/llms-full.txt)
saved=$(mktemp -d)
trap 'rm -r -- "$saved"' EXIT
for f in "${files[@]}"; do cp "$f" "$saved/$(basename "$f")"; done

python3 scripts/generate-llms-txt.py >/dev/null

stale=()
for f in "${files[@]}"; do
  if ! cmp -s "$f" "$saved/$(basename "$f")"; then
    stale+=("$f")
  fi
  cp "$saved/$(basename "$f")" "$f"
done

if [ "${#stale[@]}" -ne 0 ]; then
  for f in "${stale[@]}"; do echo "✗ $f is not what its sources generate"; done
  echo "  hint: run 'python3 scripts/generate-llms-txt.py' and commit the result"
  exit 1
fi
echo "✓ book/llms.txt and book/llms-full.txt match their sources"

#!/usr/bin/env bash
# No tracked file matches an ignore rule (#219).
#
# Two `.pyc` files under crates/pyblock-ffi/tests/fixtures were committed before `.gitignore`
# covered them. Git keeps tracking a file once it is in the index, whatever the ignore rules say,
# so `cargo test` rewrote them on every run and left a clean checkout dirty after the gate. A file
# in that state is one that `.gitignore` says should not exist in the tree and the index says
# does; this lists every such file.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

files=$(git ls-files --cached --ignored --exclude-standard)
if [ -n "$files" ]; then
  echo "✗ tracked files that an ignore rule covers:"
  printf '%s\n' "$files" | sed 's/^/    /'
  printf '  hint: %s\n' "git rm --cached each one, or narrow the ignore rule if the file belongs in the tree"
  exit 1
fi
echo "No tracked file is ignored."

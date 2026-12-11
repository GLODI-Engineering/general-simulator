#!/usr/bin/env bash
# README's *Status* names every crate of the workspace.
#
# The list is prose (each crate gets a sentence on what it is for), so it is not generated; but
# its completeness is a fact the file system states. It listed 6 of the 10 crates when the
# documentation audit of 2026-12-11 counted, because four were added without a line. This fails
# when a directory under crates/ has no `crates/<name>` in README.md, and when a `crates/<name>`
# README.md names no longer exists.
set -euo pipefail

cd "$(dirname "$0")/.."

fail=0
found=0
for dir in crates/*/; do
  name="${dir%/}"
  [ -f "$name/Cargo.toml" ] || continue
  found=$((found + 1))
  if ! grep -q "\`$name\`" README.md; then
    echo "README.md: $name is a crate of this workspace and has no line in *Status*" >&2
    fail=1
  fi
done
[ "$found" -gt 0 ] || { echo "✗ no crate found under crates/; nothing was compared" >&2; exit 1; }

while IFS= read -r named; do
  if [ ! -f "$named/Cargo.toml" ]; then
    echo "README.md: names $named, which is not a crate of this workspace" >&2
    fail=1
  fi
done < <(grep -oE '`crates/[a-z0-9_-]+`' README.md | tr -d '`' | sort -u)

[ "$fail" -eq 0 ] || { echo "✗ README's crate list and crates/ disagree" >&2; exit 1; }
echo "README names all $found crates"

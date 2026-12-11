#!/usr/bin/env bash
# Every cargo invocation in a gate names its scope (gsim-core#170, rule 5).
#
# The rule's evidence is general-mna's `cargo fmt --all`, which handed rustfmt 102 crate roots,
# 10 of them in that repository, reached through path dependencies: without `--check` it rewrote
# other repositories' files. This workspace has path dependencies into the same sibling
# checkouts, and CI's own fmt step here was `cargo fmt --all` until this check.
#
# Read: scripts/gates.sh and every workflow; comment lines, and a line's ` #` tail, skipped, and a
# line ending in `\` joined to the next, so a command spread over lines is read whole. Refused:
#   - `cargo fmt` without `-p`/`--package`/`--manifest-path` (so `--all` and the bare form);
#   - `cargo clippy|test|doc|build|check` without one of those or `--workspace`.
# And the `cargo fmt -p` list in scripts/gates.sh is exactly the crates under crates/, so a new
# crate cannot be left out of the scope silently.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

hint() { printf '  hint: %s\n' "$1"; }

# Prints "<line>:<command>" for every non-comment line of $1, continuation lines joined.
commands() {
  awk '/^[[:space:]]*#/ { if (buf == "") next }
       { line = $0; sub(/[[:space:]]#.*$/, "", line)
         if (buf == "") start = FNR
         if (line ~ /\\[[:space:]]*$/) { sub(/\\[[:space:]]*$/, " ", line); buf = buf line; next }
         printf "%d:%s\n", start, buf line; buf = "" }' "$1"
}

files=(scripts/gates.sh)
while IFS= read -r f; do files+=("$f"); done < <(git ls-files -- '.github/workflows/*.yml' '.github/workflows/*.yaml')

fail=0
seen=0
for f in "${files[@]}"; do
  while IFS= read -r hit; do
    lineno="${hit%%:*}"
    cmd="${hit#*:}"
    case "$cmd" in
      *name:*) continue ;; # a step's title, not a command
    esac
    printf '%s' "$cmd" | grep -qE 'cargo[[:space:]]+(fmt|clippy|test|doc|build|check)([^-[:alnum:]_]|$)' || continue
    seen=$((seen + 1))
    if printf '%s' "$cmd" | grep -qE 'cargo[[:space:]]+fmt'; then
      if ! printf '%s' "$cmd" | grep -qE '(^|[[:space:]])(-p|--package|--manifest-path)([[:space:]]|=)'; then
        echo "✗ $f:$lineno: cargo fmt without a named package:$cmd"
        fail=1
      fi
    elif ! printf '%s' "$cmd" | grep -qE '(^|[[:space:]])(-p|--package|--manifest-path|--workspace)([[:space:]]|=)'; then
      echo "✗ $f:$lineno: cargo without a named scope:$cmd"
      fail=1
    fi
  done < <(commands "$f")
done

listed=$(commands scripts/gates.sh | { grep -E '^[0-9]+:[[:space:]]*cargo[[:space:]]+fmt' || true; } \
  | { grep -oE -- '-p[[:space:]]+[A-Za-z0-9_-]+' || true; } | awk '{print $2}' | sort -u)
members=$(for d in crates/*/; do
  [ -f "$d/Cargo.toml" ] && sed -n 's/^name *= *"\(.*\)"/\1/p' "$d/Cargo.toml" | head -1
done | sort)
if [ -z "$members" ]; then
  echo "✗ found no crate under crates/"
  fail=1
elif [ "$listed" != "$members" ]; then
  echo "✗ scripts/gates.sh formats [$(echo $listed)] and crates/ holds [$(echo $members)]"
  fail=1
fi

if [ "$seen" -eq 0 ]; then
  echo "✗ no cargo invocation found in ${files[*]}"
  hint "the gate files moved, or this script reads the wrong ones"
  exit 1
fi
if [ "$fail" -ne 0 ]; then
  hint "name the packages (-p) or --workspace, with a comment saying why the broader form is wrong"
  exit 1
fi
echo "$seen cargo invocation(s), every one scoped; the fmt scope is every crate."

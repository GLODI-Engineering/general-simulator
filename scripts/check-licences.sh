#!/usr/bin/env bash
# Every crate declares the same licence, and ships its text (gsim-core#170, rule 4).
#
# Rule 4's evidence is that fourteen of seventeen crates in this project shipped no licence file
# until someone looked, because cargo never looks above a crate directory. Every crate here is
# publishable (`publish.workspace = true`), so for each one this checks, with gsim-core's
# `check-licences.sh` as the model:
#   - the workspace declares AGPL-3.0-or-later, and no crate overrides it;
#   - the root LICENSE is that text;
#   - the crate's own LICENSE resolves to the same text. Each is a symlink to the root one;
#     `cargo package` dereferences it, so a *broken* link is the failure that would ship;
#   - `cargo package --list` -- the packaged file list, not the working tree -- carries LICENSE,
#     so an `include` or `exclude` that drops it is caught too.
set -euo pipefail

cd "$(dirname "$0")/.."

readonly EXPECTED="AGPL-3.0-or-later"
readonly HEADER="GNU AFFERO GENERAL PUBLIC LICENSE"

fail=0
note() { printf '  %s\n' "$1"; fail=1; bad=1; }

echo "Licences:"

declared=$(sed -n 's/^license *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
if [ "$declared" = "$EXPECTED" ]; then
  echo "  ✓ workspace declares $EXPECTED"
else
  note "✗ workspace declares '${declared:-nothing}', expected '$EXPECTED'"
fi

if head -2 LICENSE | grep -q "$HEADER"; then
  echo "  ✓ LICENSE is the $HEADER text"
else
  note "✗ LICENSE does not begin with the $HEADER text"
fi

crates=0
for dir in crates/*/; do
  dir="${dir%/}"
  [ -f "$dir/Cargo.toml" ] || continue
  crates=$((crates + 1))
  crate=$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$dir/Cargo.toml" | head -1)
  bad=0
  if [ ! -e "$dir/LICENSE" ]; then
    # `-e` follows the link, so a broken one lands here too. `cargo package --list` still lists
    # a broken link, which is why the text is read rather than the list trusted alone.
    note "✗ $crate's LICENSE is missing or a broken link, so a published tarball carries no text"
  elif ! head -2 "$dir/LICENSE" | grep -q "$HEADER"; then
    note "✗ $crate's LICENSE does not resolve to the $HEADER text"
  elif ! cmp -s LICENSE "$dir/LICENSE"; then
    note "✗ $crate's LICENSE differs from the root LICENSE"
  fi
  # `license.workspace = true` inherits the checked value; anything else is a second opinion
  # about the licence and must say the same thing.
  own=$(sed -n 's/^license *= *"\(.*\)"/\1/p' "$dir/Cargo.toml" | head -1)
  if [ -n "$own" ] && [ "$own" != "$EXPECTED" ]; then
    note "✗ $crate overrides the licence with '$own'"
  fi
  # `--allow-dirty` so the check reads the tree as it is; the list is what `cargo publish`
  # would package from it.
  if ! packaged=$(cargo package -p "$crate" --list --allow-dirty 2>&1); then
    note "✗ cargo package --list failed for $crate:"
    printf '%s\n' "$packaged" | sed 's/^/      /'
  elif ! printf '%s\n' "$packaged" | grep -qx 'LICENSE'; then
    note "✗ $crate's packaged file list carries no LICENSE"
  fi
  if [ "$bad" -eq 0 ]; then
    echo "  ✓ $crate declares $EXPECTED and packages the same LICENSE text"
  fi
done

if [ "$crates" -eq 0 ]; then
  note "✗ found no crate under crates/ to check"
fi

if [ "$fail" -ne 0 ]; then
  echo
  echo "Licence check failed."
  printf '  hint: %s\n' "the licence is declared in the workspace Cargo.toml and shipped through each crate's LICENSE link; fix the declaration, the link or the package's include/exclude, never this check"
  exit 1
fi
echo "All $crates crates agree."

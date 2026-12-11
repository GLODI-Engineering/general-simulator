#!/usr/bin/env bash
# The gate the documents name is the gate CI runs (gsim-core#170, rule 6).
#
# Before this, AGENTS.md, README.md, CONTRIBUTING.md and the dev guide's workflow page each
# spelled the gate by hand, in three different ways: CONTRIBUTING's `cargo fmt --all` rewrote files instead of checking them, and none
# of them matched CI, which also checked the L4 codes, ran the tests on one thread and built the
# `python` feature. So there is one gate, scripts/gates.sh, and this checks that:
#   - CI runs it, once for each half it declares (GATES_ONLY=default and GATES_ONLY=python), so
#     a half cannot be dropped from CI while the documents still promise it;
#   - AGENTS.md, README.md, CONTRIBUTING.md and book/dev-guide/src/workflow.md each name it;
#   - none of their code blocks spells a cargo gate command of its own, which is how the
#     variants came back.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

hint() { printf '  hint: %s\n' "$1"; }
fail=0

runs=$(grep -cE '^[[:space:]]*(-[[:space:]]+)?run:[[:space:]]*\./scripts/gates\.sh[[:space:]]*$' .github/workflows/ci.yml || true)
if [ "$runs" -eq 0 ]; then
  echo "✗ .github/workflows/ci.yml has no step running ./scripts/gates.sh"
  fail=1
else
  echo "✓ CI runs scripts/gates.sh ($runs step(s))"
fi
for half in default python; do
  if grep -qE "^[[:space:]]*GATES_ONLY:[[:space:]]*\"?$half\"?[[:space:]]*$" .github/workflows/ci.yml; then
    echo "✓ CI runs its $half half"
  else
    echo "✗ .github/workflows/ci.yml never sets GATES_ONLY: $half, so that half of the gate does not run in CI"
    fail=1
  fi
done

for doc in AGENTS.md README.md CONTRIBUTING.md book/dev-guide/src/workflow.md; do
  if grep -q 'scripts/gates.sh' "$doc"; then
    echo "✓ $doc names scripts/gates.sh"
  else
    echo "✗ $doc does not name scripts/gates.sh"
    fail=1
  fi
  while IFS= read -r line; do
    echo "✗ $doc spells a gate command of its own: $line"
    fail=1
  done < <(awk '/^[[:space:]]*```/ { inside = !inside; next }
                inside && /^[[:space:]]*(RUSTDOCFLAGS=[^ ]+[[:space:]]+)?cargo[[:space:]]+(fmt|clippy|test|doc)([[:space:]]|$)/ { print }' "$doc")
done

if [ "$fail" -ne 0 ]; then
  hint "change scripts/gates.sh and point the documents and CI at it, rather than listing commands"
  exit 1
fi

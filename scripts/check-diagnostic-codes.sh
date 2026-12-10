#!/usr/bin/env bash
# The L4 code vocabulary this engine declares is the one it actually raises.
#
# `code` is the API of a diagnostic (gsim-core's docs/contract/l4-diagnostics.md, rule 1). This
# gate checks docs/contract/solve-codes.json, which is generated from the registry in
# crates/dae-runtime/src/diagnostic.rs (#195), against the codes the mappings in that file raise,
# and fails when the two disagree in either direction. See scripts/check_diagnostic_codes.py.
set -euo pipefail
cd "$(dirname "$0")/.."
exec python3 -I scripts/check_diagnostic_codes.py

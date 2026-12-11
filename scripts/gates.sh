#!/usr/bin/env bash
# The gate. What AGENTS.md, README.md and CONTRIBUTING.md tell you to run before pushing, and what
# CI's two "Gates" jobs run -- the same file, so the documented gate and the green check cannot be
# two things with one name (gsim-core#170, rule 6). Before this, the documents spelled three
# different gates by hand, one of them `cargo fmt --all` without `--check`, which rewrites files.
#
# Two halves, because the CLI's `python` feature links libpython and is a second build of the
# whole workspace:
#   - default: rustfmt, the L4 codes, clippy, test and doc with default features, and the
#     repository's own checks;
#   - python:  clippy and test with `general-simulator-cli/python`, and `doc-verify` against a
#     CLI built with it.
# With no GATES_ONLY both run, which is what to do before pushing. CI runs the two in parallel
# jobs with GATES_ONLY=default and GATES_ONLY=python; it is still this file in both.
#
# Every cargo invocation names its scope (rule 5). `cargo fmt --all` hands rustfmt every crate
# reachable through a path dependency, and this workspace has path dependencies into the sibling
# checkouts `../general-mna`, `../spice-lsp` and `../gs-waveform-measurements`, which are read-only
# from here; so fmt names this workspace's crates, and `check-gate-scope.sh` keeps that list equal
# to crates/ and rejects the unscoped forms.
#
# Needs: those three sibling checkouts (scripts/ci/prefer-sibling-branches.sh says which ref CI
# uses), a gsim-core checkout beside them whose history holds the revision
# scripts/generate-messages.py pins, `octave-cli` on PATH for crates/octave-ffi, Python 3 with
# numpy for kind=pyblock, and pytest for doc-verify.
#
# What does not run here, and why -- each is its own CI job:
#   - `check-skill-copies.sh` (`shared-files-match-gsim-core`): fetches gsim-core over the network;
#   - the docs site (docs.yml): needs mdbook and TeX;
#   - the Windows smoke test (`windows-smoke`) and the release builds (release.yml): other
#     platforms.
set -euo pipefail

cd "$(dirname "$0")/.."

part="${GATES_ONLY:-all}"
case "$part" in
  all | default | python) ;;
  *)
    echo "✗ GATES_ONLY='$part'; expected default, python, or unset for both" >&2
    exit 2
    ;;
esac

step() { printf '\n== %s\n' "$*"; }

if [ "$part" != python ]; then
  step "rustfmt"
  cargo fmt -p continuous-blocks -p cscript-ffi -p dae-runtime -p general-simulator-cli \
    -p gsim-rules -p gsim-samples -p lcp-solver -p octave-ffi -p pwl-devices -p pyblock-ffi \
    -- --check

  # `code` is the API of an L4 diagnostic: the vocabulary is re-derived from what diagnostic.rs
  # raises, and the committed codes file must be the one its registry generates (#195).
  step "L4 diagnostic codes"
  ./scripts/check-diagnostic-codes.sh
  cargo run -q -p dae-runtime --example write-codes-json
  git diff --exit-code docs/contract/solve-codes.json

  step "clippy (default features)"
  cargo clippy --workspace --all-targets -- -D warnings

  # One test thread, as CI has always run them: several suites drive real subprocesses and an
  # embedded interpreter that do not tolerate running side by side.
  step "test (default features)"
  cargo test --workspace --release -- --test-threads=1

  # Not `-D warnings`: several crates have rustdoc links to private items or to a sibling crate's
  # symbols. A genuine doc-build error still fails here.
  step "doc"
  cargo doc --workspace --no-deps

  step "repository checks"
  ./scripts/check-licences.sh
  ./scripts/check-anchored-statements.sh
  ./scripts/check-advertised-gates-tracked.sh
  ./scripts/check-gate-scope.sh
  ./scripts/check-documented-gate-is-ci.sh
  ./scripts/check-no-tracked-ignored-files.sh
  ./scripts/check-llms-current.sh
  ./scripts/check-glodi-links.sh
  ./scripts/check-readme-crates.sh

  # Pages generated from the code, each rerun and compared with what is committed (#265). Both
  # read general-mna's sources from the sibling checkout.
  step "the Component Reference is the doc comments"
  python3 scripts/generate-component-reference.py --check
  step "the block index is the parser's kinds"
  python3 scripts/generate-block-library.py --check
  # Runs the release binary `cargo test --release` above has already built (#266).
  step "the CLI reference is the help text"
  python3 scripts/generate-cli-reference.py --check
  # Reads gsim-core's codes.json at a pinned revision from the gsim-core sibling (#267).
  step "the messages page is the two code registries"
  python3 scripts/generate-messages.py --check
fi

if [ "$part" != default ]; then
  step "clippy (python feature)"
  cargo clippy --workspace --all-targets --features general-simulator-cli/python -- -D warnings

  step "test (python feature)"
  cargo test --workspace --release --features general-simulator-cli/python -- --test-threads=1

  # doc-verify runs every `## Example` and `## Errors` claim in the Component Reference against
  # the real CLI. Built explicitly, because `cargo test` does not guarantee the binary is.
  step "doc-verify"
  cargo build --release -p general-simulator-cli --features python
  python3 -m pytest doc-verify -q
fi

printf '\nAll gates passed (%s).\n' "$part"

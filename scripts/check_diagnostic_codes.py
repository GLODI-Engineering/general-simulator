"""The L4 code vocabulary this engine declares is the one it actually raises.

Run through scripts/check-diagnostic-codes.sh. The contract is gsim-core's
docs/contract/l4-diagnostics.md; docs/contract/solve-codes.json is the part this repository owns,
and crates/dae-runtime/src/diagnostic.rs is where it is raised from.

`code` is the API of a diagnostic (rule 1). An API written down in one place and raised from
another drifts, silently, and the drift is only visible to whoever is broken by it. So this gate
re-derives the vocabulary from the mapping and fails when the declaration disagrees -- in either
direction:

  * a variant gained a code and the contract was not told  -> consumers cannot handle it
  * the contract lists a code nothing raises               -> consumers handle a ghost

This is the counterpart of gsim-core's own scripts/check_diagnostic_codes.py, reading this
repository's half of the same vocabulary. Deliberately the same shape, so that whoever has read
one has read both.

What this does *not* check is which `stage` each code is raised under, beyond the three codes
that are not `solve`: that is pinned by the unit tests in `diagnostic.rs`, which assert the
serialized record rather than the text of the source file.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "crates/dae-runtime/src/diagnostic.rs"
CONTRACT = ROOT / "docs/contract/solve-codes.json"

# Which functions in SOURCE raise the vocabulary. A code is raised as the first argument of
# `known(...)`, which is the one spelling the module doc tells an editor to use.
MAPPERS = (
    "dae_known",
    "sample_period_below_step_known",
    "non_finite_block_output_known",
    "duty_out_of_range_known",
    "table_input_out_of_range_known",
)
RAISED = re.compile(r'known\(\s*"([a-z0-9-]+)"')
# The two overrides that move a code off the `solve` stage.
IN_STAGE = re.compile(r"\.in_stage\(Stage::(\w+)\)")

problems: list[str] = []


def body_of(text: str, fn: str) -> str | None:
    """One function's body, found by counting braces from its own opening one.

    Nothing in these functions carries an unbalanced brace inside a string literal, which the
    module doc in SOURCE states as the condition this depends on.
    """
    try:
        start = text.index(f"fn {fn}(")
        opening = text.index("{", text.index(")", start))
    except ValueError:
        problems.append(
            f"{SOURCE.relative_to(ROOT)} has no function '{fn}', which this gate reads the "
            "vocabulary out of. Either it was renamed -- update MAPPERS here -- or the "
            "vocabulary now comes from somewhere this gate cannot see."
        )
        return None
    depth = 0
    for i in range(opening, len(text)):
        if text[i] == "{":
            depth += 1
        elif text[i] == "}":
            depth -= 1
            if depth == 0:
                return text[opening : i + 1]
    problems.append(f"{SOURCE.relative_to(ROOT)}: '{fn}' has unbalanced braces")
    return None


def main() -> int:
    contract = json.loads(CONTRACT.read_text())
    if contract.get("schema_version") != 1:
        problems.append(
            f"{CONTRACT.relative_to(ROOT)}: schema_version is "
            f"{contract.get('schema_version')!r}; this gate reads version 1."
        )

    declared: set[str] = set()
    for stage, block in contract["stages"].items():
        for code in block["codes"]:
            if code in declared:
                problems.append(f"'{code}' is declared twice in {CONTRACT.relative_to(ROOT)}")
            declared.add(code)
        if sorted(block["codes"]) != block["codes"]:
            problems.append(f"{stage}: codes are not in sorted order, which makes a diff noisy")

    text = SOURCE.read_text()
    raised: set[str] = set()
    for fn in MAPPERS:
        body = body_of(text, fn)
        if body is not None:
            raised |= set(RAISED.findall(body))

    for code in sorted(raised - declared):
        problems.append(
            f"the code raises '{code}' but {CONTRACT.relative_to(ROOT)} does not declare it. "
            "A consumer cannot handle a code it was never told about."
        )
    for code in sorted(declared - raised):
        problems.append(
            f"{CONTRACT.relative_to(ROOT)} declares '{code}' but nothing raises it. "
            "A consumer branching on it is handling a ghost."
        )

    # A code raised from a function this gate was not told to read is a code that would pass both
    # checks above by being invisible to them -- the silent half of the drift.
    for code in sorted(set(RAISED.findall(text)) - raised):
        problems.append(
            f"'{code}' is raised in {SOURCE.relative_to(ROOT)} from a function this gate does "
            "not read. Add that function to MAPPERS in scripts/check_diagnostic_codes.py."
        )

    # Every code outside `solve` needs its own `.in_stage(...)`, and every `.in_stage(...)` needs
    # a code declared outside `solve`: the two counts are the same number or one side moved.
    off_solve = sum(
        len(block["codes"]) for stage, block in contract["stages"].items() if stage != "solve"
    )
    overrides = IN_STAGE.findall(text)
    if len(overrides) != off_solve:
        problems.append(
            f"{CONTRACT.relative_to(ROOT)} declares {off_solve} code(s) outside the 'solve' "
            f"stage, but the mapping carries {len(overrides)} .in_stage(...) override(s) "
            f"({', '.join(sorted(overrides)) or 'none'}). A code's stage moved on one side only."
        )
    for stage in contract["stages"]:
        if stage == "solve":
            continue
        if stage.capitalize() not in overrides:
            problems.append(
                f"{CONTRACT.relative_to(ROOT)} declares a '{stage}' stage, but nothing in the "
                f"mapping raises .in_stage(Stage::{stage.capitalize()})."
            )

    if problems:
        print("The L4 diagnostics vocabulary and the code disagree:\n", file=sys.stderr)
        for problem in problems:
            print(f"  - {problem}", file=sys.stderr)
        print(
            "\nFix the side that is wrong. Do not delete a code to make this pass -- a code is "
            "the API, and removing or respelling one is a schema_version bump in gsim-core's "
            "docs/contract/codes.json.",
            file=sys.stderr,
        )
        return 1

    print(f"L4 contract: {len(declared)} solve-side codes match the mapping")
    return 0


if __name__ == "__main__":
    sys.exit(main())

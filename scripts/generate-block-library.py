#!/usr/bin/env python3
"""Generates the `kind=` table in book/user-guide/src/block-library.md from the parser itself.

The table used to be typed by hand beside the `match kind` it copied, and said "every `kind=`
value the parser accepts is one entry" while two of them (`filewave`, `port`) had no row. Now
the rows are derived, and `--check` fails the build when the page and the parser disagree.

Where each column comes from:

- **The kinds.** general-mna's `build_kind` (`src/system_builder.rs`, path sibling): one string
  literal arm per kind, plus its fall-through arm, which resolves names through
  `continuous_blocks::<Type>::from_name` -- so the names of each such `Type` are read from that
  function's own literal arms in `crates/continuous-blocks/src/`. Then the three kinds the CLI
  strips before general-mna sees the netlist: `rule` and `port` (`rules.rs`) and `measure`
  (`measure.rs`).
- **Which component each kind is.** Each arm builds one `kind: BlockKind::<Variant>`. The
  Component Reference entry for that kind is the `<!-- component -->` doc comment sitting on
  that variant in general-mna's `src/block_graph.rs`, the same comments
  `generate-component-reference.py` renders.
- **What it is, and its library.** That entry's `**Purpose:**` and `**Library:**` lines, and a
  link to its heading in `component-reference.md`.
- **The kinds no entry documents** (the two devices, and the three CLI kinds) are described in
  `DESCRIBED_ELSEWHERE` below, next to the chapter that explains them. That map is the only
  hand-written data here, and it is checked: a kind the parser accepts with neither an entry nor
  a line in the map fails, and so does a line in the map naming a kind the parser does not accept
  or one an entry already documents.

Writes only between the `<!-- generated:block-kinds ... -->` markers, so the prose around the
table stays hand-written. Deterministic: rerunning it on an unchanged tree changes no byte.

`--check` writes nothing; it exits 1 with a diff when the committed table is not the generated
one, and when any input is missing or a construct it reads is no longer found, because a check
that could not read its source has compared nothing. `scripts/gates.sh` runs it.
"""
import difflib
import importlib.util
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
GENERAL_MNA = REPO_ROOT.parent / "general-mna"
SYSTEM_BUILDER = GENERAL_MNA / "src" / "system_builder.rs"
CONTINUOUS_BLOCKS = REPO_ROOT / "crates" / "continuous-blocks" / "src"
RULES_RS = REPO_ROOT / "crates" / "general-simulator-cli" / "src" / "rules.rs"
MEASURE_RS = REPO_ROOT / "crates" / "general-simulator-cli" / "src" / "measure.rs"
PAGE = REPO_ROOT / "book" / "user-guide" / "src" / "block-library.md"

BEGIN = "<!-- generated:block-kinds (scripts/generate-block-library.py) — do not edit by hand -->"
END = "<!-- /generated:block-kinds -->"

# Kinds the parser accepts that have no `<!-- component -->` entry, in the order they are listed.
# (kind, what it is, library column, where it is explained)
DESCRIBED_ELSEWHERE = [
    ("ideal_diode",
     "a 3-segment PWL diode (breakdown / leakage / forward), the default when `kind=` is omitted.",
     "Electrical devices",
     "[PWL devices](pwl-devices.md)"),
    ("ideal_switch",
     "a gated-on channel (`r_on`) that falls back to its body diode when gated off; its gate "
     "is bound by `gate=` (see Gate Binding).",
     "Electrical devices",
     "[PWL devices](pwl-devices.md), [Gate Binding](component-reference.md#gate-binding)"),
    ("rule",
     "a condition watched during the run (a rating, a bound, a balance), reported as a pair of "
     "edge events with a severity and an action; observes only, except `action=stop`.",
     "Run checks (read by the CLI, never by the solver)",
     "[Rules and ratings](rules-and-ratings.md)"),
    ("port",
     "a declared power port, a voltage and a current, that a run's power and efficiency are "
     "computed from.",
     "Run checks (read by the CLI, never by the solver)",
     "[Ports and efficiency](ports-and-efficiency.md)"),
    ("measure",
     "an ngspice `.measure`-style computation over the completed trace, written to "
     "`<netlist stem>.log`.",
     "Run checks (read by the CLI, never by the solver)",
     "[`kind=measure`](measurements.md)"),
]
DEVICE_LIBRARY = "Electrical devices"


class SourceError(Exception):
    """A construct this generator reads was not found where it is expected."""


def load_component_reference_module():
    # Imported for its parser, so the two pages read the doc comments the same way. No
    # __pycache__ beside the scripts: it would be an untracked file in every clone.
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(
        "generate_component_reference", REPO_ROOT / "scripts" / "generate-component-reference.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def build_kind_arms(text):
    """[(names, variant)] for every arm of `build_kind`'s `match kind`. `names` is the list of
    literal kind names of one arm; the fall-through arm contributes one item per
    `<Type>::from_name(other)` it tries, with `names` the string `<Type>` to be resolved."""
    start = text.find("\nfn build_kind(")
    if start < 0:
        raise SourceError(f"{SYSTEM_BUILDER}: `fn build_kind(` not found")
    body = text[start:]
    m = body.find("    let entry = match kind {")
    if m < 0:
        raise SourceError(f"{SYSTEM_BUILDER}: `let entry = match kind {{` not found in build_kind")
    body = body[m:]
    body = body[: body.index("\n    };\n")]
    arms = list(re.finditer(r'\n        ((?:"[a-z0-9_]+"(?: \| )?)+|other) =>', body))
    if not arms:
        raise SourceError(f"{SYSTEM_BUILDER}: no arm found in build_kind's `match kind`")
    out = []
    for k, arm in enumerate(arms):
        arm_body = body[arm.end(): arms[k + 1].start() if k + 1 < len(arms) else len(body)]
        if arm.group(1) == "other":
            parts = re.split(r"(\w+)::from_name\(other\)", arm_body)
            if len(parts) < 3:
                raise SourceError(f"{SYSTEM_BUILDER}: the fall-through arm tries no `from_name`")
            for type_name, segment in zip(parts[1::2], parts[2::2]):
                variant = re.findall(r"kind: BlockKind::(\w+)", segment)
                if len(variant) != 1:
                    raise SourceError(f"{SYSTEM_BUILDER}: {type_name}::from_name builds "
                                      f"{len(variant)} BlockKind variants, expected one")
                out.append((type_name, variant[0]))
            continue
        names = re.findall(r'"([a-z0-9_]+)"', arm.group(1))
        variants = sorted(set(re.findall(r"kind: BlockKind::(\w+)", arm_body)))
        if len(variants) > 1:
            raise SourceError(f"{SYSTEM_BUILDER}: the arm for {names} builds {variants}, "
                              "expected one BlockKind variant")
        out.append((names, variants[0] if variants else None))
    return out


def from_name_literals(type_name):
    """The kind names `<type_name>::from_name` accepts, read from its literal arms."""
    for rs in sorted(CONTINUOUS_BLOCKS.glob("*.rs")):
        text = rs.read_text()
        impl = re.search(rf"\nimpl {type_name} \{{\n", text)
        if not impl:
            continue
        rest = text[impl.end():]
        fn = rest.find("fn from_name(")
        if fn < 0:
            continue
        rest = rest[fn:]
        rest = rest[: rest.index("\n    }\n")]
        names = re.findall(r'"([a-z0-9_]+)" =>', rest)
        if names:
            return names
    raise SourceError(f"{CONTINUOUS_BLOCKS}: no `impl {type_name}` with a literal `from_name`")


def cli_kinds():
    """The kinds the CLI strips before general-mna sees the netlist."""
    rules = re.findall(r'kind != "([a-z0-9_]+)"', RULES_RS.read_text())
    measure = re.findall(r'get\("kind"\)\.copied\(\) != Some\("([a-z0-9_]+)"\)',
                         MEASURE_RS.read_text())
    if not rules:
        raise SourceError(f"{RULES_RS}: no `kind != \"...\"` test found")
    if not measure:
        raise SourceError(f"{MEASURE_RS}: no `get(\"kind\").copied() != Some(\"...\")` test found")
    return list(dict.fromkeys(rules + measure))


def component_entries(gcr):
    """{BlockKind variant: (title, purpose, library)} from general-mna's `<!-- component -->`
    doc comments, each keyed by the variant it sits on."""
    path = gcr.GENERAL_MNA_BLOCK_GRAPH
    lines = path.read_text().splitlines()
    entries = {}
    i = 0
    while i < len(lines):
        if not gcr.COMPONENT_MARKER_RE.match(lines[i]):
            i += 1
            continue
        title_m = gcr.TITLE_RE.match(lines[i + 1]) if i + 1 < len(lines) else None
        j = i + 1
        body = []
        while j < len(lines) and gcr.DOC_LINE_RE.match(lines[j]):
            body.append(gcr.strip_doc_prefix(lines[j]))
            j += 1
        while j < len(lines) and lines[j].lstrip().startswith("#["):
            j += 1
        variant_m = re.match(r"\s*(\w+)\b", lines[j]) if j < len(lines) else None
        if title_m and variant_m:
            entries[variant_m.group(1)] = (title_m.group(1).strip(), purpose_of(body),
                                           gcr.library_of(body))
        i = j
    if not entries:
        raise SourceError(f"{path}: no `<!-- component -->` doc comment found")
    return entries


def purpose_of(body):
    text = "\n".join(body)
    m = re.search(r"\*\*Purpose:\*\*\s*(.*?)(?=\n\*\*|\n\n|\Z)", text, re.S)
    if not m:
        return ""
    purpose = " ".join(m.group(1).split())
    # A rustdoc intra-doc link (`[`BlockKind::PyBlock`]`) means nothing on a book page.
    purpose = re.sub(r"\[(`[^`]+`)\](?!\()", r"\1", purpose)
    return purpose.replace("|", "\\|")


def anchor(title):
    """mdBook's heading id: lowercase, spaces to hyphens, other punctuation dropped."""
    return "".join(c for c in title.lower().replace(" ", "-") if c.isalnum() or c in "-_")


def rows():
    gcr = load_component_reference_module()
    for path in (SYSTEM_BUILDER, gcr.GENERAL_MNA_BLOCK_GRAPH, RULES_RS, MEASURE_RS):
        if not path.exists():
            raise SourceError(f"{path} not found (general-mna is expected as a sibling checkout)")
    entries = component_entries(gcr)

    kinds_of_variant = {}
    device_kinds = []
    for names, variant in build_kind_arms(SYSTEM_BUILDER.read_text()):
        if isinstance(names, str):
            names = from_name_literals(names)
        if variant is None:
            device_kinds.extend(names)
        else:
            kinds_of_variant.setdefault(variant, []).extend(names)
    accepted = device_kinds + [k for ks in kinds_of_variant.values() for k in ks] + cli_kinds()

    problems = []
    elsewhere = {kind: rest for kind, *rest in DESCRIBED_ELSEWHERE}
    documented = set()
    out = []
    for variant, kinds in kinds_of_variant.items():
        if variant not in entries:
            continue
        title, purpose, library = entries[variant]
        documented.update(kinds)
        out.append((library, title, kinds, purpose,
                    f"[{title}](component-reference.md#{anchor(title)})"))
    for kind in accepted:
        if kind not in documented and kind not in elsewhere:
            problems.append(f"kind={kind} is accepted by the parser but has no Component "
                            "Reference entry and no line in DESCRIBED_ELSEWHERE")
    for kind, (what, library, where) in elsewhere.items():
        if kind not in accepted:
            problems.append(f"DESCRIBED_ELSEWHERE names kind={kind}, which the parser does not "
                            "accept")
        elif kind in documented:
            problems.append(f"DESCRIBED_ELSEWHERE names kind={kind}, which a Component Reference "
                            "entry already documents; delete the line")
    if problems:
        raise SourceError("\n".join(problems))

    # Devices first, the Component Reference's own order next, the CLI's kinds last.
    devices = [(lib, "", [k], what, where) for k, what, lib, where in DESCRIBED_ELSEWHERE
               if lib == DEVICE_LIBRARY]
    cli = [(lib, "", [k], what, where) for k, what, lib, where in DESCRIBED_ELSEWHERE
           if lib != DEVICE_LIBRARY]
    return devices + sorted(out, key=lambda r: (r[0], r[1])) + cli, len(set(accepted))


def render():
    table, count = rows()
    lines = [
        BEGIN,
        "",
        f"{count} `kind=` values, generated from the parser by `scripts/generate-block-library.py`.",
        "",
        "| `kind=` | What it is | Library | Explained in |",
        "|---|---|---|---|",
    ]
    for library, _title, kinds, what, where in table:
        names = ", ".join(f"`{k}`" for k in kinds)
        lines.append(f"| {names} | {what} | {library} | {where} |")
    lines += ["", END]
    return "\n".join(lines)


def splice(page_text, generated):
    if page_text.count(BEGIN) != 1 or page_text.count(END) != 1:
        raise SourceError(f"{PAGE}: expected exactly one `{BEGIN}` and one `{END}`")
    before, rest = page_text.split(BEGIN, 1)
    _, after = rest.split(END, 1)
    return before + generated + after


def main(argv):
    check = "--check" in argv[1:]
    try:
        page = PAGE.read_text()
        new = splice(page, render())
    except (SourceError, FileNotFoundError) as e:
        print(f"✗ {e}", file=sys.stderr)
        return 1
    rel = PAGE.relative_to(REPO_ROOT)
    if not check:
        if new != page:
            PAGE.write_text(new)
        print(f"wrote the kind= table in {rel}")
        return 0
    if new == page:
        print(f"the kind= table in {rel} is the parser's")
        return 0
    sys.stdout.writelines(difflib.unified_diff(
        page.splitlines(keepends=True), new.splitlines(keepends=True),
        f"{rel} (committed)", f"{rel} (generated)"))
    print(f"\n✗ the kind= table in {rel} is not what the parser generates. Rerun "
          "`python3 scripts/generate-block-library.py` and commit the result.", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

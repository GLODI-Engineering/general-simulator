#!/usr/bin/env python3
"""Generates book/user-guide/src/messages.md: every diagnostic code a run or a compile can report.

Two registries, each generated from its producer's own code, are the source:

- this repository's `docs/contract/solve-codes.json` (the engine and the CLI: stages usage, io,
  parse and solve), with each code's stage, severity and one-sentence summary;
- gsim-core's `docs/contract/codes.json` (stages build and compile: what a sheet is refused for
  before any netlist exists), read at the revision pinned in `GSIM_CORE_REV` below.

Each code gets its stage, its severity, its summary, and its hint when the registry exports one.
What usually causes a code cannot be derived from either registry, so it is hand-written in
`book/user-guide/messages-causes.md`, one `## <code>` section per code, and spliced in. The code
names are never retyped anywhere else.

**The gsim-core pin.** A commit SHA, the way this repository pins what it does not control
(`cla.yml` pins its action the same way): the page changes when someone moves the pin, never
because gsim-core's default branch moved. The file is read with
`git -C ../gsim-core show <rev>:docs/contract/codes.json`, so any clone of gsim-core that has
the commit will do, whatever it has checked out. To move the pin, set `GSIM_CORE_REV` to a newer
gsim-core commit, rerun this script and commit both.

**Severity, summary and hint of a gsim-core code.** Taken from `codes.json` when it exports
them; `per_code_exports` reads the shapes that may land, so moving the pin is the only change
needed. Since gsim-core#253 it exports hint templates, a `hints` map per stage with a list per
code (one template per case). It exports no summary or severity yet, so the page shows none of
the first, and `error` for every build and compile code, because gsim-core builds every such
record with `severity: Severity::Error`; this script reads that line from
`crates/gsim-core/src/diagnostic.rs` at the same revision and fails if it is no longer there,
rather than go on saying it.

`--check` writes nothing. It exits 1 when the committed page differs from the generated one,
when the causes file has a section for a code no registry declares (an orphan, usually a code
renamed or removed), when an engine code has no cause, when a code is declared by both
producers, and when an input cannot be read. `scripts/gates.sh` runs it.
"""
import difflib
import json
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SOLVE_CODES = REPO_ROOT / "docs" / "contract" / "solve-codes.json"
GSIM_CORE = REPO_ROOT.parent / "gsim-core"
# gsim-core master on 2026-12-12 (c92bab8, "feat(diagnostics): every code says what to do, from
# one set of templates (#253)"), the first revision whose codes.json exports hints.
GSIM_CORE_REV = "c92bab836e9ced612c11005d6df73913f7afabea"
CAUSES = REPO_ROOT / "book" / "user-guide" / "messages-causes.md"
OUT = REPO_ROOT / "book" / "user-guide" / "src" / "messages.md"

# The order a reader meets the stages in: before the run (gsim-core), then the run itself.
STAGE_ORDER = ["build", "compile", "usage", "io", "parse", "solve"]
STAGE_TITLE = {
    "build": "Build: the sheet cannot be read as a document",
    "compile": "Compile: the sheet cannot be turned into a netlist",
    "usage": "Usage: the command line",
    "io": "I/O: files",
    "parse": "Parse: the netlist cannot be read",
    "solve": "Solve: the run",
}


class InputError(Exception):
    """An input is missing, unreadable or not in the shape this generator reads."""


def git_show(path):
    if not (GSIM_CORE / ".git").exists():
        raise InputError(f"{GSIM_CORE} is not a git checkout; clone gsim-core beside this "
                         "repository (CI checks it out as a sibling)")
    out = subprocess.run(["git", "-C", str(GSIM_CORE), "show", f"{GSIM_CORE_REV}:{path}"],
                         capture_output=True, text=True)
    if out.returncode != 0:
        raise InputError(f"gsim-core has no {path} at {GSIM_CORE_REV[:12]}: {out.stderr.strip()} "
                         f"(fetch it with `git -C ../gsim-core fetch origin {GSIM_CORE_REV}`)")
    return out.stdout


def engine_codes():
    data = json.loads(SOLVE_CODES.read_text())
    codes = data.get("codes")
    if not isinstance(codes, dict) or not codes:
        raise InputError(f"{SOLVE_CODES}: no `codes` object")
    out = {}
    for code, spec in codes.items():
        for key in ("stage", "severity", "summary"):
            if key not in spec:
                raise InputError(f"{SOLVE_CODES}: code {code} has no `{key}`")
        out[code] = {"stages": [spec["stage"]], "severity": spec["severity"],
                     "summary": spec["summary"], "hint": spec.get("hint"),
                     "producer": "general-simulator"}
    return out


SEVERITIES = ("error", "warning")


def exported_text(value, where):
    """A summary as gsim-core may export it: a string, or an object holding one under
    `text`/`summary`. None when absent."""
    if value is None:
        return None
    if isinstance(value, str):
        return value.strip() or None
    if isinstance(value, dict):
        for key in ("text", "summary"):
            if key in value:
                return exported_text(value[key], where)
    raise InputError(f"gsim-core codes.json: {where} is in a shape this page cannot read: "
                     f"{json.dumps(value)[:120]}")


def exported_hints(value, where):
    """A code's hint templates, as a list: gsim-core#253 exports a list per code, one template
    per case the code covers, and a record carries the one that applies. A single string or a
    `{template: ...}` object is one template. `{name}` placeholders are kept as written: they
    name the record's `fields` the real hint is filled from. None when absent."""
    if value is None:
        return None
    if isinstance(value, str):
        value = [value]
    elif isinstance(value, dict) and ("template" in value or "templates" in value):
        value = value.get("templates", value.get("template"))
        return exported_hints(value, where)
    if isinstance(value, list) and all(isinstance(v, str) for v in value):
        hints = [v.strip() for v in value if v.strip()]
        return hints or None
    raise InputError(f"gsim-core codes.json: {where} is in a shape this page cannot read: "
                     f"{json.dumps(value)[:120]}")


def per_code_exports(data):
    """{code: {"severity", "summary", "hint"}} from whatever gsim-core exports per code.

    Today codes.json exports none of the three (gsim-core#249 adds them). Read so that a re-pin
    after #249 fills them in with no change here, whichever of these shapes it lands as:
    - `codes: {<code>: {severity, summary, hint | hint_template | template}}`, the shape
      general-simulator's own solve-codes.json uses;
    - top-level `hints: {<code>: <text or template>}` and `severities: {<code>: <severity>}`;
    - the same two maps inside each `stages.<stage>` object.
    A value that is present but unreadable fails, rather than drop what gsim-core exported."""
    out = {}

    def put(code, key, value, where):
        if value is None:
            return
        if key == "severity":
            if value not in SEVERITIES:
                raise InputError(f"gsim-core codes.json: {where} is {value!r}, not one of "
                                 f"{SEVERITIES}")
        elif key == "hint":
            value = exported_hints(value, where)
        else:
            value = exported_text(value, where)
        if value is not None:
            out.setdefault(code, {})[key] = value

    def maps(holder, prefix):
        for key, field in (("hints", "hint"), ("severities", "severity"),
                           ("summaries", "summary")):
            table = holder.get(key)
            if isinstance(table, dict):
                for code, value in table.items():
                    put(code, field, value, f"{prefix}{key}.{code}")

    codes = data.get("codes")
    if isinstance(codes, dict):
        for code, spec in codes.items():
            if not isinstance(spec, dict):
                continue
            put(code, "severity", spec.get("severity"), f"codes.{code}.severity")
            put(code, "summary", spec.get("summary"), f"codes.{code}.summary")
            for key in ("hint", "hint_template", "template"):
                if key in spec:
                    put(code, "hint", spec[key], f"codes.{code}.{key}")
                    break
    maps(data, "")
    for stage, spec in (data.get("stages") or {}).items():
        if isinstance(spec, dict):
            maps(spec, f"stages.{stage}.")
    return out


def gsim_core_codes():
    data = json.loads(git_show("docs/contract/codes.json"))
    stages = data.get("stages")
    if not isinstance(stages, dict) or not stages:
        raise InputError("gsim-core codes.json: no `stages` object")
    exports = per_code_exports(data)
    default_severity = None
    out = {}
    for stage, spec in stages.items():
        codes = spec.get("codes") if isinstance(spec, dict) else None
        if not isinstance(codes, list) or not codes:
            raise InputError(f"gsim-core codes.json: stage {stage} lists no codes")
        for code in codes:
            entry = out.setdefault(code, {"stages": [], "severity": None, "summary": None,
                                          "hint": None, "producer": "gsim-core"})
            entry["stages"].append(stage)
            exported = exports.get(code, {})
            entry["summary"] = exported.get("summary")
            entry["hint"] = exported.get("hint")
            entry["severity"] = exported.get("severity")
            if entry["severity"] is None:
                # Only read when gsim-core exports no severity for some code, so a re-pin
                # after #249 stops depending on the source text.
                if default_severity is None:
                    default_severity = gsim_core_default_severity()
                entry["severity"] = default_severity
    stray = sorted(set(exports) - set(out))
    if stray:
        raise InputError(f"gsim-core codes.json exports a hint, severity or summary for "
                         f"{stray}, which no stage lists")
    return out


def gsim_core_default_severity():
    source = git_show("crates/gsim-core/src/diagnostic.rs")
    if "severity: Severity::Error," not in source or "severity: Severity::Warning," in source:
        raise InputError("gsim-core's diagnostic.rs no longer builds every build and compile "
                         "record with `severity: Severity::Error,`, and codes.json exports no "
                         "severity; this page cannot say which codes are warnings")
    return "error"


def read_causes():
    if not CAUSES.exists():
        raise InputError(f"{CAUSES} not found")
    causes = {}
    current = None
    for line in CAUSES.read_text().splitlines():
        m = re.match(r"^## `?([a-z0-9-]+)`?\s*$", line)
        if m:
            current = m.group(1)
            if current in causes:
                raise InputError(f"{CAUSES.name}: two sections for `{current}`")
            causes[current] = []
            continue
        if line.startswith("## "):
            raise InputError(f"{CAUSES.name}: heading {line!r} is not `## <code>`")
        if current is not None:
            causes[current].append(line)
    return {code: "\n".join(lines).strip() for code, lines in causes.items()}


def collect():
    engine = engine_codes()
    core = gsim_core_codes()
    both = sorted(set(engine) & set(core))
    problems = [f"`{c}` is declared by both general-simulator and gsim-core; a code belongs to "
                "one producer (l4-diagnostics.md, rule 1)" for c in both]
    codes = {**core, **engine}
    causes = read_causes()
    for code in sorted(set(causes) - set(codes)):
        problems.append(f"{CAUSES.name} has a section for `{code}`, which neither registry "
                        "declares: it was renamed or removed; move or delete the section")
    for code in sorted(c for c in engine if not causes.get(c)):
        problems.append(f"`{code}` is raised by this engine and {CAUSES.name} says nothing "
                        f"about what causes it; add a `## {code}` section")
    if problems:
        raise InputError("\n".join(problems))
    for code, entry in codes.items():
        entry["cause"] = causes.get(code)
    return codes, len(engine), len(core)


def render(codes, n_engine, n_core):
    out = [
        "<!-- AUTO-GENERATED by scripts/generate-messages.py -->",
        "<!-- Do not edit by hand: the codes come from docs/contract/solve-codes.json and "
        "gsim-core's docs/contract/codes.json, the causes from book/user-guide/"
        "messages-causes.md. -->",
        "",
        "# Messages and diagnostic codes",
        "",
        "Every failure and warning carries a **code**: a short, stable name such as `lcp` or "
        "`algebraic-loop`. The sentence beside it says what happened in this particular run and "
        "may be reworded at any time; the code never is, so it is what to search for, and what "
        "this page is keyed by. Each heading below is a code, so `messages.html#lcp` links "
        "straight to one.",
        "",
        "Where a code appears:",
        "",
        "- **In the event stream** (`--events`, or any run of a netlist that declares rules), "
        "as one JSON record per diagnostic: "
        "`{\"record\": \"diagnostic\", \"stage\": ..., \"code\": ..., \"severity\": ..., "
        "\"message\": ..., \"hint\": ...}`. `message` says what happened; `hint`, when present, "
        "says what to do about it. The record also carries `where` (the element, block or "
        "netlist line) and `fields` (the values involved) when the producer knows them.",
        "- **On stderr**, as a line starting `error:` or `warning:` that carries the message and "
        "the hint, but not the code.",
        "- **In the editor**, before a run starts: the build and compile codes are gsim-core's, "
        "raised while a drawn sheet is turned into a netlist.",
        "",
        f"This page lists all {n_engine + n_core} codes: {n_engine} raised by general-simulator "
        f"(`docs/contract/solve-codes.json`) and {n_core} by gsim-core "
        f"(`docs/contract/codes.json` at "
        f"[`{GSIM_CORE_REV[:7]}`](https://github.com/GLODI-Engineering/gsim-core/blob/"
        f"{GSIM_CORE_REV}/docs/contract/codes.json)). Both files are generated from their "
        "producers' code, and this page from them, by `scripts/generate-messages.py`. *What "
        "usually causes it* is written by hand, per code, in `book/user-guide/messages-causes.md`. "
        "A word in braces in a hint, such as `{candidates}`, is filled in from the failure's own "
        "values when the hint is shown.",
        "",
    ]
    for stage in STAGE_ORDER:
        members = sorted(c for c, e in codes.items() if e["stages"][0] == stage)
        if not members:
            continue
        out += [f"## {STAGE_TITLE[stage]}", ""]
        for code in members:
            e = codes[code]
            stages = ", ".join(e["stages"])
            out += [f"### `{code}`", "",
                    f"**{e['severity']}** · stage {stages} · raised by {e['producer']}", ""]
            if e["summary"]:
                out += [e["summary"], ""]
            hints = e["hint"]
            if isinstance(hints, str):
                hints = [hints]
            if hints and len(hints) == 1:
                out += [f"**Hint:** {hints[0]}", ""]
            elif hints:
                out += ["**Hints**, one per case; the record carries the one that applies:", ""]
                out += [f"- {h}" for h in hints] + [""]
            if e["cause"]:
                out += ["**What usually causes it.** " + e["cause"], ""]
    unknown = sorted(set(s for e in codes.values() for s in e["stages"]) - set(STAGE_ORDER))
    if unknown:
        raise InputError(f"stage(s) this page has no section for: {unknown}")
    return "\n".join(out).rstrip() + "\n"


def main(argv):
    check = "--check" in argv[1:]
    try:
        text = render(*collect())
    except (InputError, FileNotFoundError, json.JSONDecodeError) as e:
        print(f"✗ {e}", file=sys.stderr)
        return 1
    rel = OUT.relative_to(REPO_ROOT)
    if not check:
        OUT.write_text(text)
        print(f"wrote {rel}")
        return 0
    committed = OUT.read_text() if OUT.exists() else ""
    if committed == text:
        print(f"{rel} is the two registries and the causes file")
        return 0
    sys.stdout.writelines(difflib.unified_diff(
        committed.splitlines(keepends=True), text.splitlines(keepends=True),
        f"{rel} (committed)", f"{rel} (generated)"))
    print(f"\n✗ {rel} is not what the registries and {CAUSES.name} generate. Rerun "
          "`python3 scripts/generate-messages.py` and commit the result.", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

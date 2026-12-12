#!/usr/bin/env python3
"""Generates the flag tables in book/user-guide/src/cli-reference.md from the CLI's own --help.

`help()` in crates/general-simulator-cli/src/main.rs is the one complete list of the CLI's
flags, grouped, each with its default. The page used to keep a second list by hand, and it fell
two flags behind (`--fail-on`, `--cscript-header`). Now the tables are the help text, and
`--check` fails the build when the two differ.

The source is the binary's real output, not the Rust source: `cargo run -p general-simulator-cli
-- --help`, or the binary named by `--bin <path>`. So what the page says is what a user typing
`--help` reads, escapes and formatting included.

How the help text is read (and `--check` fails when it stops reading this way):
- a line at column 0 in capitals is a group heading (`ANALYSIS`, `TIME STEPPING`...); text after
  it on the same line is the group's note;
- a line indented four spaces and starting with `-` or `<` names one or more flags; their text
  starts at the description column, the column of the first description in the help text;
- a flag line with no text joins the row above it (`--dt-min` and `--dt-init` share
  `--dt-max`'s);
- text that starts in lower case continues the sentence of the row above, even on a flag line
  of its own (`--reltol`/`--abstol` share one sentence);
- `[default: X]` becomes the Default column;
- `USAGE` contributes its positional argument; `EXAMPLES` and `NOTES` are not flags and are
  not tabulated.

Writes only between the `<!-- generated:cli-flags ... -->` markers. Deterministic: the version
line is not used.
"""
import difflib
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
PAGE = REPO_ROOT / "book" / "user-guide" / "src" / "cli-reference.md"
BEGIN = "<!-- generated:cli-flags (scripts/generate-cli-reference.py) — do not edit by hand -->"
END = "<!-- /generated:cli-flags -->"
NOT_FLAG_GROUPS = {"EXAMPLES", "NOTES"}


class HelpFormatError(Exception):
    """The help text no longer has the shape this generator reads."""


def help_text(argv):
    if "--bin" in argv:
        binary = argv[argv.index("--bin") + 1]
        cmd = [binary, "--help"]
    else:
        cmd = ["cargo", "run", "-q", "--release", "-p", "general-simulator-cli", "--", "--help"]
    out = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True)
    if out.returncode != 0:
        raise HelpFormatError(f"`{' '.join(cmd)}` exited {out.returncode}:\n{out.stderr}")
    return out.stdout


def parse(text):
    """[(group, note, [row])], row = {"flags": [str], "text": str, "default": str|None}."""
    lines = text.splitlines()[1:]  # the first line is the version
    flag_line = re.compile(r"^    ([-<]\S.*?)(?:\s{2,}(\S.*))?$")
    desc_cols = [m.start(2) for m in (flag_line.match(l) for l in lines) if m and m.group(2)]
    if not desc_cols:
        raise HelpFormatError("no flag with a description found")
    col = min(desc_cols)
    groups = []
    for line in lines:
        if not line.strip():
            continue
        if re.match(r"^[A-Z][A-Z ]+[A-Z](\s{2,}|$)", line):
            name = line[:col].strip() if len(line) > col else line.strip()
            note = line[col:].strip() if len(line) > col else ""
            groups.append((name, note, []))
            continue
        if not groups:
            continue  # the description paragraph above USAGE
        name, _note, rows = groups[-1]
        if name in NOT_FLAG_GROUPS:
            continue
        m = flag_line.match(line)
        if m and line[:col].strip():
            specs = [s.strip() for s in line[4:col].split(", ")]
            text_part = line[col:].strip() if len(line) > col else ""
            if not text_part:
                if not rows:
                    raise HelpFormatError(f"a flag with no text and no row above it: {line!r}")
                rows[-1]["flags"].extend(specs)
                continue
            if text_part[0].islower() and rows:
                rows[-1]["flags"].extend(specs)
                rows[-1]["text"] += " " + text_part
                continue
            rows.append({"flags": specs, "text": text_part})
            continue
        if line.startswith(" " * col):
            if not rows:
                if name == "USAGE":
                    continue
                raise HelpFormatError(f"text with no flag above it in {name}: {line.strip()!r}")
            rows[-1]["text"] += " " + line.strip()
            continue
        if name == "USAGE":
            continue  # the synopsis line itself
        raise HelpFormatError(f"line not understood in {name}: {line!r}")
    for _name, _note, rows in groups:
        for row in rows:
            defaults = re.findall(r"\s*\[default: ([^\]]+)\]", row["text"])
            row["default"] = defaults[0] if defaults else None
            row["text"] = re.sub(r"\s*\[default: [^\]]+\]", "", row["text"]).strip()
    tabulated = [g for g in groups if g[0] not in NOT_FLAG_GROUPS and g[2]]
    if not tabulated:
        raise HelpFormatError("no group of flags found")
    return tabulated


def md_cell(text):
    """Help text as a table cell: `|` escaped, and `<...>` kept visible outside code spans."""
    parts = re.split(r"(`[^`]*`)", text)
    for i in range(0, len(parts), 2):
        parts[i] = parts[i].replace("<", "&lt;").replace(">", "&gt;")
    return "".join(parts).replace("|", "\\|")


def render(groups):
    total = sum(len(f) for _, _, rows in groups for f in (r["flags"] for r in rows))
    out = [BEGIN, "",
           f"Generated from `general-simulator --help` by `scripts/generate-cli-reference.py`: "
           f"{total} arguments, in the help text's own groups and words.", ""]
    for name, note, rows in groups:
        out.append(f"### {name.capitalize()}")
        out.append("")
        if note:
            out.append(md_cell(note))
            out.append("")
        out.append("| Argument | What it does | Default |")
        out.append("| --- | --- | --- |")
        for row in rows:
            flags = ", ".join(f"`{f.replace('|', chr(92) + '|')}`" for f in row["flags"])
            default = f"`{row['default']}`" if row["default"] else ""
            out.append(f"| {flags} | {md_cell(row['text'])} | {md_cell(default)} |")
        out.append("")
    out.append(END)
    return "\n".join(out)


def splice(page_text, generated):
    if page_text.count(BEGIN) != 1 or page_text.count(END) != 1:
        raise HelpFormatError(f"{PAGE}: expected exactly one `{BEGIN}` and one `{END}`")
    before, rest = page_text.split(BEGIN, 1)
    _, after = rest.split(END, 1)
    return before + generated + after


def main(argv):
    check = "--check" in argv[1:]
    try:
        page = PAGE.read_text()
        new = splice(page, render(parse(help_text(argv))))
    except (HelpFormatError, FileNotFoundError) as e:
        print(f"✗ {e}", file=sys.stderr)
        return 1
    rel = PAGE.relative_to(REPO_ROOT)
    if not check:
        if new != page:
            PAGE.write_text(new)
        print(f"wrote the flag tables in {rel}")
        return 0
    if new == page:
        print(f"the flag tables in {rel} are the CLI's --help")
        return 0
    sys.stdout.writelines(difflib.unified_diff(
        page.splitlines(keepends=True), new.splitlines(keepends=True),
        f"{rel} (committed)", f"{rel} (generated)"))
    print(f"\n✗ the flag tables in {rel} are not the CLI's --help. Rerun "
          "`python3 scripts/generate-cli-reference.py` and commit the result.", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

"""Shared check for the once-per-block range warnings (general-simulator#63), used by the pwm,
pspwm and table doc-verify tests."""
import pathlib
import tempfile
import json

import _lib


def run_with_events(cir, *extra):
    """A transient run from 0 to 1e-4 s at dt = 1e-5 s, with an event stream. Returns
    (returncode, stdout, stderr, diagnostics)."""
    with tempfile.TemporaryDirectory() as tmp:
        events = pathlib.Path(tmp) / "events.jsonl"
        code, stdout, stderr = _lib.run(
            cir, "--mode", "transient", "--tfinal", "1e-4", "--dt", "1e-5",
            "--events", str(events), *extra, expect_success=False,
        )
        records = [json.loads(l) for l in events.read_text().splitlines() if l.strip()] \
            if events.exists() else []
    return code, stdout, stderr, [r for r in records if r.get("record") == "diagnostic"]


def assert_one_warning(cir, code, block, fields):
    """Exit 0 under --fail-on warning, one `warning:` line, one L4 warning record."""
    rc, stdout, stderr, diags = run_with_events(cir, "--fail-on", "warning")
    assert rc == 0, f"--fail-on warning must not count it; exit {rc}\n{stderr}"
    assert len(diags) == 1, diags
    record = _lib.assert_diagnostic(diags, code, element=block, fields=fields)
    assert record["severity"] == "warning", record
    assert stderr.count("warning: ") == 1, stderr
    assert f"warning: {record['message']}" in stderr, stderr
    return stdout, record


def column(stdout, name):
    return [r[name] for r in _lib.parse_csv(stdout)]

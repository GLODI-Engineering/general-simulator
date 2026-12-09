//! A block sampled faster than the solver step is reported through the real binary (#183).
//!
//! The runtime's half -- that the report exists, once per block, and follows the step actually
//! taken -- is pinned in `dae-runtime/tests/a_block_faster_than_the_step_is_reported.rs`. What is
//! pinned here is what a person and a tool see: a `warning:` line on stderr, an L4 record of
//! severity `warning` on the event stream when the run has one, an exit code that says the run
//! completed, and no file dropped beside a netlist nobody asked a stream from.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-ts-below-dt-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

fn write(name: &str, contents: &str) -> PathBuf {
    let path = scratch(name);
    fs::write(&path, contents).expect("writing the netlist");
    path
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args(args)
        .output()
        .expect("failed to run general-simulator binary")
}

/// Every line of a JSONL stream, parsed -- which also proves every line is one JSON object.
fn records(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .unwrap_or_else(|e| panic!("every line is one JSON object: {e}\n{line}"))
        })
        .collect()
}

fn diagnostics(path: &Path) -> Vec<serde_json::Value> {
    records(path)
        .into_iter()
        .filter(|r| r["record"] == "diagnostic")
        .collect()
}

/// A discrete filter at `ts`, under whatever step the test chooses.
fn deck(ts: &str, extra: &str) -> String {
    format!(
        "V1 a 0 5\nR1 a 0 1k\nU kind=const value=1\n\
         CTRL kind=discretetf in=U num=[0.5] den=[1,-0.5] ts={ts}\n{extra}"
    )
}

/// `ts = dt / 10` under a fixed step: the issue's own case, a 1 us loop under a 10 us step.
#[test]
fn a_block_at_a_tenth_of_the_step_is_a_warning_record_and_the_run_completes() {
    let netlist = write("tenth.cir", &deck("1e-6", ""));
    let events = scratch("tenth.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-4",
        "--dt",
        "1e-5",
        "--events",
        events.to_str().unwrap(),
        // Not a rule finding, so not something `--fail-on` counts: see the record's own doc.
        "--fail-on",
        "warning",
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a note about the run, not a failure of it\n{stderr}"
    );
    // The waveform is all there: a header and ten rows.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.lines().count(), 11, "{stdout}");

    let found = diagnostics(&events);
    assert_eq!(
        found.len(),
        1,
        "once for the block, not once per step: {found:#?}"
    );
    let record = &found[0];
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["code"], "sample-period-below-step");
    assert_eq!(record["severity"], "warning");
    assert_eq!(record["where"]["element"], "CTRL");
    assert_eq!(record["when"]["step"], 0);
    assert_eq!(record["when"]["time"], 1e-5);
    assert_eq!(record["fields"]["ts"], 1e-6);
    assert_eq!(record["fields"]["dt"], 1e-5);

    // The person's half, and the same sentence as the record's.
    let message = record["message"].as_str().expect("a message is a string");
    assert!(stderr.contains(&format!("warning: {message}")), "{stderr}");
    assert_eq!(
        stderr.matches("warning: ").count(),
        1,
        "said once, not once per step\n{stderr}"
    );
}

#[test]
fn the_record_joins_the_stream_a_rule_card_opened_without_breaking_it() {
    let netlist = write(
        "with_rule.cir",
        &deck(
            "1e-6",
            "WATCH kind=rule type=above target=V(a) max=1e9 severity=warning action=log\n",
        ),
    );
    let stream = scratch("with_rule.events.jsonl");
    let _ = fs::remove_file(&stream);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-4",
        "--dt",
        "1e-5",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `records` parses every line, so a record written over the reporter's buffer would fail
    // here rather than pass by accident.
    let all = records(&stream);
    assert!(
        all.iter().any(|r| r["record"] == "summary"),
        "the rule's own summary survives: {all:#?}"
    );
    let found = diagnostics(&stream);
    assert_eq!(found.len(), 1, "{all:#?}");
    assert_eq!(found[0]["code"], "sample-period-below-step");
}

#[test]
fn a_run_nobody_asked_a_stream_from_still_says_it_and_writes_no_file() {
    let netlist = write("no_stream.cir", &deck("1e-6", ""));
    let default_stream = scratch("no_stream.events.jsonl");
    let _ = fs::remove_file(&default_stream);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-4",
        "--dt",
        "1e-5",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warning: ") && stderr.contains("CTRL"),
        "{stderr}"
    );
    assert!(
        !default_stream.exists(),
        "acquired {} as a side effect",
        default_stream.display()
    );
}

#[test]
fn an_honoured_period_says_nothing() {
    // Two and a half steps: honoured in the long run since #182, so a report would be a false
    // alarm on a correct deck.
    let netlist = write("honoured.cir", &deck("2.5e-5", ""));
    let events = scratch("honoured.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-4",
        "--dt",
        "1e-5",
        "--events",
        events.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert!(diagnostics(&events).is_empty());
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("warning: "),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

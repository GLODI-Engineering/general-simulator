//! A run given `--events <path>` starts that file empty, whether or not its deck declares a rule
//! (#206).
//!
//! Only the rules reporter used to create the stream, so a deck with no `kind=rule` card
//! appended its L4 records -- a failure's diagnostic, and since #183 a completed run's warning --
//! after whatever an earlier run had left in the same file. A reader then could not tell which
//! records belonged to the run that had just finished, and a stale `error` beside a run that
//! exited `0` read as a contradiction.
//!
//! Each test runs twice into one path and asserts that what is left is exactly one run's worth.
//! The rule-card case already truncated, through the reporter; it is pinned here so that the
//! two paths cannot drift apart again.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-events-empty-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

fn write(name: &str, contents: &str) -> PathBuf {
    let path = scratch(name);
    fs::write(&path, contents).expect("writing the netlist");
    path
}

/// One transient run of `netlist` into the stream `events`.
fn run(netlist: &Path, events: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args([
            netlist.to_str().unwrap(),
            "--mode",
            "transient",
            "--tfinal",
            "1e-4",
            "--dt",
            "1e-5",
            "--events",
            events.to_str().unwrap(),
            "--events-text",
            events.with_extension("txt").to_str().unwrap(),
        ])
        .output()
        .expect("failed to run general-simulator binary")
}

/// Every line of a JSONL stream, parsed -- which also proves every line is one JSON object.
fn records(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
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

/// Refused before the first step: a `kind=sig2phys` converter wired in as a node (#197's path).
const REFUSED: &str = "\
V1 vdrv 0 1
R1 vdrv 0 1k
VDRV kind=sig2phys domain=voltage in=SRC
SRC kind=const value=3
";

/// Completes, with one `sample-period-below-step` warning: a 1 us loop under a 10 us step.
const FAST_BLOCK: &str = "\
V1 a 0 5
R1 a 0 1k
U kind=const value=1
CTRL kind=discretetf in=U num=[0.5] den=[1,-0.5] ts=1e-6
";

/// Completes and says nothing at all.
const QUIET: &str = "V1 a 0 5\nR1 a 0 1k\n";

#[test]
fn a_failing_run_twice_leaves_one_failure() {
    let netlist = write("refused.cir", REFUSED);
    let events = scratch("refused.events.jsonl");
    let _ = fs::remove_file(&events);
    for _ in 0..2 {
        assert!(!run(&netlist, &events).status.success(), "must be refused");
    }
    let found = diagnostics(&events);
    assert_eq!(
        found.len(),
        1,
        "the first run's record survived: {found:#?}"
    );
    assert_eq!(found[0]["code"], "sig2phys-used-as-circuit-node");
}

#[test]
fn a_warned_run_twice_leaves_one_warning() {
    let netlist = write("fast_block.cir", FAST_BLOCK);
    let events = scratch("fast_block.events.jsonl");
    let _ = fs::remove_file(&events);
    for _ in 0..2 {
        let out = run(&netlist, &events);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let found = diagnostics(&events);
    assert_eq!(
        found.len(),
        1,
        "the first run's record survived: {found:#?}"
    );
    assert_eq!(found[0]["code"], "sample-period-below-step");
}

#[test]
fn a_run_with_a_rule_card_twice_leaves_one_run() {
    let netlist = write(
        "with_rule.cir",
        &format!(
            "{FAST_BLOCK}WATCH kind=rule type=above target=V(a) max=1e9 severity=warning \
             action=log\n"
        ),
    );
    let events = scratch("with_rule.events.jsonl");
    let _ = fs::remove_file(&events);
    for _ in 0..2 {
        let out = run(&netlist, &events);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let all = records(&events);
    let summaries = all.iter().filter(|r| r["record"] == "summary").count();
    assert_eq!(summaries, 1, "one run's summary, not two: {all:#?}");
    let found = diagnostics(&events);
    assert_eq!(found.len(), 1, "the first run's record survived: {all:#?}");
    assert_eq!(found[0]["code"], "sample-period-below-step");
}

/// The sharpest form of the defect: a clean run after a failed one, into the same path, used to
/// leave the failure there beside an exit status of `0`.
#[test]
fn a_clean_run_after_a_failed_one_leaves_an_empty_stream() {
    let refused = write("before.cir", REFUSED);
    let quiet = write("after.cir", QUIET);
    let events = scratch("shared.events.jsonl");
    let _ = fs::remove_file(&events);
    assert!(!run(&refused, &events).status.success());
    assert_eq!(diagnostics(&events).len(), 1, "the failure was recorded");
    let out = run(&quiet, &events);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let all = records(&events);
    assert!(all.is_empty(), "a stale record outlived its run: {all:#?}");
}

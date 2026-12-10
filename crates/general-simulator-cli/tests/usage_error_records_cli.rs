//! The CLI's own failures carry an L4 record, like the engine's (#195).
//!
//! Before #195 a bad flag or an unreadable file printed a sentence and wrote nothing to the
//! stream `--events` named, so a tool driving the binary had to match English. Each case below
//! checks the record's code and stage, which come from the registry, and that its `message` is
//! the sentence stderr printed.

use std::path::PathBuf;
use std::process::Command;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .to_str()
        .unwrap()
        .to_string()
}

/// Runs `general-simulator <netlist> --events <fresh dir>/run.events.jsonl <rest>`; returns
/// stderr and the one record the stream holds. `--events` goes right after the netlist so the
/// flag under test can be the last argument.
fn refused(tag: &str, netlist: &str, rest: &[&str]) -> (String, serde_json::Value) {
    let dir = std::env::temp_dir().join(format!("gsim-usage-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let events = dir.join("run.events.jsonl");
    let output = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .arg(netlist)
        .arg("--events")
        .arg(&events)
        .args(rest)
        .output()
        .expect("failed to run general-simulator binary");
    assert!(!output.status.success(), "{rest:?} must be refused");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let text = std::fs::read_to_string(&events).expect("the named stream exists");
    let records: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("each line is JSON"))
        .collect();
    assert_eq!(records.len(), 1, "one record, got {text}");
    let _ = std::fs::remove_dir_all(&dir);
    (stderr, records.into_iter().next().unwrap())
}

fn assert_record(record: &serde_json::Value, stderr: &str, code: &str, stage: &str) {
    assert_eq!(record["record"], "diagnostic");
    assert_eq!(record["code"], code, "{record}");
    assert_eq!(record["stage"], stage, "{record}");
    assert_eq!(record["severity"], "error");
    let message = record["message"].as_str().unwrap();
    assert!(
        stderr.contains(message),
        "stderr does not carry the record's message\nmessage: {message}\nstderr: {stderr}"
    );
}

#[test]
fn an_unknown_flag_is_unknown_flag() {
    let (stderr, r) = refused("unknown", &fixture("rc_diode.cir"), &["--bogus", "1"]);
    assert_record(&r, &stderr, "unknown-flag", "usage");
    assert_eq!(r["fields"]["flag"], "--bogus");
}

#[test]
fn a_flag_with_no_value_is_missing_value() {
    let (stderr, r) = refused("missing", &fixture("rc_diode.cir"), &["--mode"]);
    assert_record(&r, &stderr, "missing-value", "usage");
    assert_eq!(r["fields"]["flag"], "--mode");
}

#[test]
fn a_bad_number_is_bad_value() {
    let (stderr, r) = refused("bad", &fixture("rc_diode.cir"), &["--dt", "fast"]);
    assert_record(&r, &stderr, "bad-value", "usage");
    assert_eq!(r["fields"]["flag"], "--dt");
    assert_eq!(r["fields"]["value"], "fast");
}

#[test]
fn fixed_and_adaptive_step_together_are_incompatible_flags() {
    let (stderr, r) = refused(
        "incompatible",
        &fixture("rc_diode.cir"),
        &[
            "--mode",
            "transient",
            "--tfinal",
            "1e-3",
            "--dt",
            "1e-6",
            "--dt-max",
            "1e-5",
        ],
    );
    assert_record(&r, &stderr, "incompatible-flags", "usage");
}

#[test]
fn a_netlist_that_does_not_exist_is_unreadable_file() {
    let (stderr, r) = refused("unreadable", "/nonexistent/deck.cir", &[]);
    assert_record(&r, &stderr, "unreadable-file", "io");
    assert_eq!(r["fields"]["path"], "/nonexistent/deck.cir");
}

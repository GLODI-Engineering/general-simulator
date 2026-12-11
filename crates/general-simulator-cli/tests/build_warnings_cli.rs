//! general-mna's build warnings reach the user (#240).
//!
//! `general_mna::MnaSystem::warnings` holds what the build noticed and did not apply. Until #240
//! nothing in this repository read it, so a `.param` general-mna could not parse, a `.NODESET`
//! hint or a skipped element was reported to nobody. Each is now one `warning:` line on stderr
//! and, when the run has an event stream, one L4 record of code `build-warning`, severity
//! `warning`, in both modes. A warning changes nothing else: the exit code is the run's own.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-build-warn-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

struct Ran {
    code: Option<i32>,
    stderr: String,
    diagnostics: Vec<serde_json::Value>,
}

fn run(name: &str, deck: &str, mode_args: &[&str]) -> Ran {
    let netlist = scratch(&format!("{name}.cir"));
    fs::write(&netlist, deck).expect("writing the netlist");
    let events = scratch(&format!("{name}.events.jsonl"));
    let _ = fs::remove_file(&events);
    let mut args = vec![netlist.to_str().unwrap().to_string()];
    args.extend(mode_args.iter().map(|s| s.to_string()));
    args.extend([
        "--events".to_string(),
        events.to_str().unwrap().to_string(),
        "--events-text".to_string(),
        events.with_extension("txt").to_str().unwrap().to_string(),
    ]);
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args(&args)
        .output()
        .expect("failed to run general-simulator binary");
    let diagnostics = fs::read_to_string(&events)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("one JSON object"))
        .filter(|r| r["record"] == "diagnostic")
        .collect();
    Ran {
        code: out.status.code(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        diagnostics,
    }
}

/// An RC deck with a `.param` nothing reads, written in arithmetic general-mna refuses, and a
/// `.NODESET` hint: two build warnings, neither of which stops the build.
const DECK: &str =
    ".param tstop={pow(2,3)}\n.nodeset v(out)=1\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1u\n";

fn assert_two_build_warnings(ran: &Ran) {
    assert_eq!(
        ran.code,
        Some(0),
        "a warning does not fail the run\n{}",
        ran.stderr
    );
    let lines: Vec<&str> = ran
        .stderr
        .lines()
        .filter(|l| l.starts_with("warning: "))
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("'tstop'") && l.contains("function 'pow'")),
        "the .param warning is not on stderr:\n{}",
        ran.stderr
    );
    assert!(
        lines.iter().any(|l| l.contains(".NODESET")),
        "the .NODESET warning is not on stderr:\n{}",
        ran.stderr
    );
    let records: Vec<&serde_json::Value> = ran
        .diagnostics
        .iter()
        .filter(|r| r["code"] == "build-warning")
        .collect();
    assert_eq!(records.len(), 2, "{:#?}", ran.diagnostics);
    for record in records {
        assert_eq!(record["stage"], "solve");
        assert_eq!(record["severity"], "warning");
        assert!(record.get("where").is_none() && record.get("when").is_none());
        let message = record["message"].as_str().unwrap();
        assert!(
            ran.stderr.contains(&format!("warning: {message}")),
            "the record's message is not the stderr line: {message}"
        );
    }
}

#[test]
fn a_transient_run_shows_the_build_warnings() {
    assert_two_build_warnings(&run(
        "transient",
        DECK,
        &["--mode", "transient", "--tfinal", "1e-4", "--dt", "1e-5"],
    ));
}

#[test]
fn a_dc_run_shows_the_build_warnings() {
    assert_two_build_warnings(&run("dc", DECK, &["--mode", "dc"]));
}

#[test]
fn a_deck_without_any_says_nothing() {
    let ran = run(
        "clean",
        "V1 in 0 1\nR1 in out 1k\nC1 out 0 1u\n",
        &["--mode", "transient", "--tfinal", "1e-4", "--dt", "1e-5"],
    );
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(!ran.stderr.contains("warning:"), "{}", ran.stderr);
    assert!(ran.diagnostics.is_empty(), "{:#?}", ran.diagnostics);
}

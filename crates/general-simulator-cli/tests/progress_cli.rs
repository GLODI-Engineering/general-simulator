//! `--progress` through the real binary (#114): `record:"progress"` lines in the event stream,
//! every half second of wall-clock time and once at the end, and nothing without the flag.
//!
//! The half-second spacing itself is tested in `src/progress.rs` against a clock the test
//! controls. Here the run is long enough to need more than one record on a slow machine and
//! short enough to need none on a fast one, so what is checked is what holds either way: the
//! final record is there and says where the run ended, the records advance, and a run that
//! took longer than the interval has more than the final one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .to_str()
        .unwrap()
        .to_string()
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-progress-{tag}-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn records(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("each line is JSON"))
        .collect()
}

/// The rc_diode deck to `t_final` with a fixed `dt`, output to a samples file so stdout stays
/// empty, as it is for the long runs this flag is for.
fn transient(dir: &Path, extra: &[&str]) -> (std::process::Output, Duration) {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .arg(fixture("rc_diode.cir"))
        .args(["--devices", &fixture("rc_diode_devices.txt")])
        .args(["--mode", "transient", "--tfinal", "1", "--dt", "1e-5"])
        .args(["--format", "samples", "--out"])
        .arg(dir.join("out.gsim_samples"))
        .args(extra)
        .output()
        .expect("failed to run general-simulator binary");
    (output, started.elapsed())
}

#[test]
fn a_run_with_progress_reports_where_it_got_to() {
    let dir = scratch("on");
    let events = dir.join("run.events.jsonl");
    let (output, took) = transient(&dir, &["--events", events.to_str().unwrap(), "--progress"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let progress: Vec<_> = records(&events)
        .into_iter()
        .filter(|r| r["record"] == "progress")
        .collect();
    assert!(!progress.is_empty(), "the final record is always written");

    for r in &progress {
        assert_eq!(r["t_final"], 1.0);
        assert!(r["time"].as_f64().unwrap() <= 1.0 + 1e-9);
    }
    // Simulated time and the step only go forward.
    for pair in progress.windows(2) {
        assert!(pair[0]["time"].as_f64() < pair[1]["time"].as_f64());
        assert!(pair[0]["step"].as_u64() < pair[1]["step"].as_u64());
    }
    // The last one is the end of the run: 100,000 fixed steps, numbered from 0.
    let last = progress.last().unwrap();
    assert!(
        (last["time"].as_f64().unwrap() - 1.0).abs() < 1e-6,
        "{last}"
    );
    assert_eq!(last["step"], 99_999);
    // The process ran for longer than it took to solve, so only a run comfortably past the
    // interval is held to a second record.
    if took > Duration::from_millis(1500) {
        assert!(progress.len() >= 2, "{took:?} and only {progress:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn without_the_flag_the_stream_has_no_progress() {
    let dir = scratch("off");
    let events = dir.join("run.events.jsonl");
    let (output, _) = transient(&dir, &["--events", events.to_str().unwrap()]);
    assert!(output.status.success());
    assert!(
        records(&events).iter().all(|r| r["record"] != "progress"),
        "a run that did not ask for progress must not get it"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn progress_with_no_stream_is_refused_before_the_run() {
    let dir = scratch("nostream");
    let (output, took) = transient(&dir, &["--progress"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--events <path>"), "{stderr}");
    assert!(
        !dir.join("out.gsim_samples").exists(),
        "refused before anything was solved ({took:?})"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn progress_in_dc_mode_is_incompatible_flags() {
    let dir = scratch("dc");
    let events = dir.join("run.events.jsonl");
    let output = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .arg(fixture("rc_diode.cir"))
        .args(["--devices", &fixture("rc_diode_devices.txt")])
        .args(["--mode", "dc", "--progress", "--events"])
        .arg(&events)
        .output()
        .expect("failed to run general-simulator binary");
    assert!(!output.status.success());
    let records = records(&events);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["code"], "incompatible-flags");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn with_a_rule_card_the_final_record_comes_before_the_summary() {
    let dir = scratch("rule");
    let deck = dir.join("deck.cir");
    fs::write(
        &deck,
        "V1 a 0 5\nR1 a b 1\nC1 b 0 1e-3\nR_v kind=rule type=above target=V(b) max=10 unit=V \
         severity=warning\n",
    )
    .unwrap();
    let events = dir.join("run.events.jsonl");
    let output = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .arg(&deck)
        .args(["--mode", "transient", "--tfinal", "1e-2", "--dt", "1e-5"])
        .args(["--progress", "--events"])
        .arg(&events)
        .output()
        .expect("failed to run general-simulator binary");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let kinds: Vec<String> = records(&events)
        .iter()
        .map(|r| r["record"].as_str().unwrap().to_string())
        .collect();
    let last_progress = kinds
        .iter()
        .rposition(|k| k == "progress")
        .unwrap_or_else(|| panic!("no progress record: {kinds:?}"));
    let summary = kinds
        .iter()
        .position(|k| k == "summary")
        .unwrap_or_else(|| panic!("no summary record: {kinds:?}"));
    assert!(last_progress < summary, "{kinds:?}");
    let _ = fs::remove_dir_all(&dir);
}

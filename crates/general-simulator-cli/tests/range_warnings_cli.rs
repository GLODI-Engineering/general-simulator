//! A block asked for something it cannot represent says so, once (#63).
//!
//! Two cases, both answered today by a clamp nobody sees: a modulator's duty outside $[0, 1]$,
//! and a `kind=table` read outside its first and last `x`. Each is reported once per block, at
//! the first accepted step it happens on, as one `warning:` line on stderr and, when the run
//! has an event stream, one L4 record of severity `warning`. The run is not changed by it: the
//! block computes what it computed before, the exit code is the one the run would have had, and
//! `--fail-on` does not count it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-range-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

fn write(name: &str, contents: &str) -> PathBuf {
    let path = scratch(name);
    fs::write(&path, contents).expect("writing the netlist");
    path
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    diagnostics: Vec<serde_json::Value>,
}

/// One transient run of `deck` from $0$ to $10^{-4}$ s at $\Delta t = 10^{-5}$ s, into its own
/// event stream. The first accepted step lands at $t = \Delta t$ and is step 0.
fn run(name: &str, deck: &str, extra: &[&str]) -> Ran {
    let netlist = write(&format!("{name}.cir"), deck);
    let events = scratch(&format!("{name}.events.jsonl"));
    let _ = fs::remove_file(&events);
    let mut args = vec![
        netlist.to_str().unwrap().to_string(),
        "--mode".into(),
        "transient".into(),
        "--tfinal".into(),
        "1e-4".into(),
        "--dt".into(),
        "1e-5".into(),
        "--events".into(),
        events.to_str().unwrap().to_string(),
        "--events-text".into(),
        events.with_extension("txt").to_str().unwrap().to_string(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args(&args)
        .output()
        .expect("failed to run general-simulator binary");
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        diagnostics: diagnostics(&events),
    }
}

fn diagnostics(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .unwrap_or_else(|e| panic!("every line is one JSON object: {e}\n{line}"))
        })
        .filter(|r| r["record"] == "diagnostic")
        .collect()
}

/// The one record `ran` must hold, checked for everything the two codes share, and returned so
/// a test can check what is its own.
fn the_one_warning<'a>(ran: &'a Ran, code: &str, block: &str) -> &'a serde_json::Value {
    assert_eq!(ran.code, Some(0), "a note about the run\n{}", ran.stderr);
    assert_eq!(
        ran.diagnostics.len(),
        1,
        "once per block: {:#?}",
        ran.diagnostics
    );
    let record = &ran.diagnostics[0];
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["code"], code);
    assert_eq!(record["severity"], "warning");
    assert_eq!(record["where"]["element"], block);
    let message = record["message"].as_str().expect("a message is a string");
    assert!(
        ran.stderr.contains(&format!("warning: {message}")),
        "stderr carries the record's own sentence\n{}",
        ran.stderr
    );
    assert_eq!(
        ran.stderr.matches("warning: ").count(),
        1,
        "said once, not once per step\n{}",
        ran.stderr
    );
    record
}

const LOAD: &str = "V1 a 0 5\nR1 a 0 1k\n";

#[test]
fn a_duty_above_one_is_reported_once_with_the_value_and_the_bound() {
    let deck = format!("{LOAD}DUTY kind=const value=1.4\nPWM1 kind=pwm freq=10000 in=DUTY\n");
    let ran = run("duty_high", &deck, &[]);
    let record = the_one_warning(&ran, "duty-out-of-range", "PWM1");
    assert_eq!(record["when"]["step"], 0);
    assert_eq!(record["when"]["time"], 1e-5);
    assert_eq!(record["fields"]["duty"], 1.4);
    assert_eq!(record["fields"]["bound"], 1.0);
}

#[test]
fn a_duty_that_falls_below_zero_is_reported_at_the_step_it_does() {
    // duty = 5.5e-5 - t: positive up to t = 5e-5 (step 4), negative from t = 6e-5 (step 5).
    let deck = format!(
        "{LOAD}T kind=time\nC kind=const value=5.5e-5\nDUTY kind=sum inputs=C,T signs=1,-1\n\
         PWM1 kind=pwm freq=10000 in=DUTY\n"
    );
    let ran = run("duty_low", &deck, &[]);
    let record = the_one_warning(&ran, "duty-out-of-range", "PWM1");
    assert_eq!(record["when"]["step"], 5);
    assert_eq!(record["fields"]["bound"], 0.0);
    assert!(record["fields"]["duty"].as_f64().unwrap() < 0.0, "{record}");
}

#[test]
fn a_phase_shift_modulator_reads_its_third_input_as_the_duty() {
    // Frequency and phase in range, so the only thing out of range is the duty.
    let deck = format!(
        "{LOAD}FREQ kind=const value=10000\nPHASE kind=const value=0\n\
         DUTY kind=const value=-0.2\n\
         PS1 kind=pspwm f_min=1000 f_max=50000 inputs=FREQ,PHASE,DUTY\n"
    );
    let ran = run("pspwm_duty", &deck, &[]);
    let record = the_one_warning(&ran, "duty-out-of-range", "PS1");
    assert_eq!(record["fields"]["duty"], -0.2);
    assert_eq!(record["fields"]["bound"], 0.0);
}

#[test]
fn a_table_read_past_its_last_point_is_reported_once_with_the_value_and_the_bound() {
    // x = t * 1e5: 1 at step 0, 10 at step 9. The table covers [0, 3.5], so the first read
    // past it is x = 4 at step 3.
    let deck = format!(
        "{LOAD}T kind=time\nX kind=gain in=T k=1e5\n\
         TBL kind=table in=X points=[[0,0],[1,10],[3.5,0]]\n"
    );
    let ran = run("table_high", &deck, &[]);
    let record = the_one_warning(&ran, "table-input-out-of-range", "TBL");
    assert_eq!(record["when"]["step"], 3);
    assert_eq!(record["fields"]["bound"], 3.5);
    let x = record["fields"]["x"].as_f64().unwrap();
    assert!((x - 4.0).abs() < 1e-9, "{record}");
}

#[test]
fn a_table_read_below_its_first_point_names_the_first_point() {
    let deck = format!("{LOAD}X kind=const value=-1\nTBL kind=table in=X points=[[0,0],[1,10]]\n");
    let ran = run("table_low", &deck, &[]);
    let record = the_one_warning(&ran, "table-input-out-of-range", "TBL");
    assert_eq!(record["fields"]["x"], -1.0);
    assert_eq!(record["fields"]["bound"], 0.0);
}

#[test]
fn the_warning_does_not_count_towards_fail_on_and_changes_no_value() {
    let deck = format!("{LOAD}DUTY kind=const value=1.4\nPWM1 kind=pwm freq=10000 in=DUTY\n");
    let warned = run("duty_fail_on", &deck, &["--fail-on", "warning"]);
    the_one_warning(&warned, "duty-out-of-range", "PWM1");
    // The same block at a duty of exactly 1 computes the same waveform: the clamp is what it
    // was, and the warning only says it happened.
    let at_one = format!("{LOAD}DUTY kind=const value=1\nPWM1 kind=pwm freq=10000 in=DUTY\n");
    let reference = run("duty_at_one", &at_one, &[]);
    assert!(
        reference.diagnostics.is_empty(),
        "{:#?}",
        reference.diagnostics
    );
    let column = |csv: &str| -> Vec<String> {
        let header: Vec<&str> = csv.lines().next().unwrap().split(',').collect();
        let i = header
            .iter()
            .position(|c| *c == "PWM1")
            .expect("a PWM1 column");
        csv.lines()
            .skip(1)
            .map(|l| l.split(',').nth(i).unwrap().to_string())
            .collect()
    };
    assert_eq!(column(&warned.stdout), column(&reference.stdout));
}

#[test]
fn values_on_the_bounds_and_inside_them_say_nothing() {
    let deck = format!(
        "{LOAD}D0 kind=const value=0\nD1 kind=const value=1\n\
         PWM0 kind=pwm freq=10000 in=D0\nPWM1 kind=pwm freq=10000 in=D1\n\
         X kind=const value=1\nTBL kind=table in=X points=[[1,0],[2,10]]\n"
    );
    let ran = run("in_range", &deck, &[]);
    assert_eq!(ran.code, Some(0), "{}", ran.stderr);
    assert!(ran.diagnostics.is_empty(), "{:#?}", ran.diagnostics);
    assert!(!ran.stderr.contains("warning: "), "{}", ran.stderr);
}

#[test]
fn a_run_nobody_asked_a_stream_from_says_it_and_writes_no_file() {
    let netlist = write(
        "duty_no_stream.cir",
        &format!("{LOAD}DUTY kind=const value=1.4\nPWM1 kind=pwm freq=10000 in=DUTY\n"),
    );
    let default_stream = scratch("duty_no_stream.events.jsonl");
    let _ = fs::remove_file(&default_stream);
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args([
            netlist.to_str().unwrap(),
            "--mode",
            "transient",
            "--tfinal",
            "1e-4",
            "--dt",
            "1e-5",
        ])
        .output()
        .expect("failed to run general-simulator binary");
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warning: ") && stderr.contains("PWM1"),
        "{stderr}"
    );
    assert!(
        !default_stream.exists(),
        "acquired {}",
        default_stream.display()
    );
}

#[test]
fn a_table_reading_the_previous_step_is_checked_against_that_step() {
    // `prev:X` is X one accepted step late: X = 4 at step 3, so the table reads 4 at step 4.
    let deck = format!(
        "{LOAD}T kind=time\nX kind=gain in=T k=1e5\n\
         TBL kind=table in=prev:X points=[[0,0],[1,10],[3.5,0]]\n"
    );
    let ran = run("table_prev", &deck, &[]);
    let record = the_one_warning(&ran, "table-input-out-of-range", "TBL");
    assert_eq!(record["when"]["step"], 4);
    let x = record["fields"]["x"].as_f64().unwrap();
    assert!((x - 4.0).abs() < 1e-9, "{record}");
}

#[test]
fn a_vector_table_read_names_the_element_that_went_out() {
    let deck =
        format!("{LOAD}V kind=const value=[1,5]\nTBL kind=table in=V points=[[0,0],[2,1]]\n");
    let ran = run("table_vector", &deck, &[]);
    let record = the_one_warning(&ran, "table-input-out-of-range", "TBL");
    assert_eq!(record["fields"]["index"], 1);
    assert_eq!(record["fields"]["x"], 5.0);
    assert_eq!(record["fields"]["bound"], 2.0);
}

/// A time between 1 and 10 s reads as a plain decimal, not `3.5e0` (#217).
///
/// The table's own `## Example` deck from doc-verify, run to 4 s at 0.5 s: it reads `T` past
/// its last point at step 6, $t = 3.5$ s. Before #217 the sentence said `t = 3.5e0 s`.
#[test]
fn a_time_of_a_few_seconds_is_printed_without_an_exponent() {
    let netlist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../doc-verify/table/example.cir");
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args([
            netlist.to_str().unwrap(),
            "--mode",
            "transient",
            "--tfinal",
            "4",
            "--dt",
            "0.5",
        ])
        .output()
        .expect("failed to run general-simulator binary");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("at step 6 (t = 3.5 s)"), "{stderr}");
    assert!(!stderr.contains("e0 s"), "{stderr}");
}

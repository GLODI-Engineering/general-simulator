//! `clamped(NAME)` as a rule quantity, through the real binary (#63, part 2).
//!
//! A controller sitting on its limit is not controlling anything, and the waveform looks stable
//! precisely because the loop is open in effect. The owner's decision was a quantity rather than
//! a built-in warning: `clamped(NAME)` is 1 on a step where the named block's output differs
//! from its unclamped value, and a `per_period` rule with `measure=mean` turns it into the
//! fraction of each window the block spent clamped. A deck that does not ask is not judged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-clamped-{}", std::process::id()));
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

/// A PI around a first-order plant, $P(s) = 1/(10^{-3} s + 1)$, with its output clamped to
/// $[0, 5]$. `{REF}` is the reference.
///
/// With a reference of 10 the plant can never get there -- its output is at most the clamp's
/// 5 -- so the PI rails within a millisecond and stays railed for the rest of the run. With a
/// reference of 2 the initial error of 2 asks for $k_p e = 20$, so the PI is clamped briefly
/// at start-up and then settles inside its range.
fn loop_deck(reference: f64, card: &str) -> String {
    format!(
        "\
V1 a 0 1
R1 a 0 1k
REF kind=const value={reference}
ERR kind=sum inputs=REF,prev:PLANT signs=1,-1
PI kind=pid in=ERR kp=10 ki=10000 kd=0 n=100 clamp_lo=0 clamp_hi=5
PLANT kind=tf num=[1] den=[1e-3,1] in=PI
{card}
"
    )
}

const HELD_CARD: &str = "CLAMP kind=rule type=per_period target=clamped(PI) measure=mean \
                         period=5e-3 max=0.8 severity=error";

fn transient(netlist: &Path) -> std::process::Output {
    run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "20e-3",
        "--dt",
        "1e-6",
    ])
}

#[test]
fn a_pi_held_on_its_clamp_fails_a_per_period_mean_rule() {
    let netlist = write("held.cir", &loop_deck(10.0, HELD_CARD));
    let output = transient(&netlist);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(2),
        "an error-severity finding: {stderr}"
    );
    assert!(stderr.contains("clamped(PI)"), "{stderr}");
    assert!(!stderr.contains("1 passed"), "{stderr}");
}

#[test]
fn a_pi_saturated_only_at_start_up_passes_the_same_rule() {
    let netlist = write("brief.cir", &loop_deck(2.0, HELD_CARD));
    let output = transient(&netlist);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("1 passed"), "{stderr}");
}

#[test]
fn the_brief_start_up_saturation_is_really_there() {
    // The passing case above would also pass if the indicator were always 0. So the same deck,
    // judged on an instant rather than a window, has to see the start-up clamp.
    let card = "SEEN kind=rule type=above target=clamped(PI) max=0.5 severity=error";
    let netlist = write("seen.cir", &loop_deck(2.0, card));
    let output = transient(&netlist);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("SEEN"), "{stderr}");
}

#[test]
fn a_saturation_and_a_limit_are_read_the_same_way() {
    let deck = "\
V1 a 0 1
R1 a 0 1k
TWO kind=const value=2
ZERO kind=const value=0
ONE kind=const value=1
SAT kind=saturation in=TWO limit=1
LIM kind=limit in1=TWO in2=ZERO in3=ONE
S kind=rule type=per_period target=clamped(SAT) measure=mean period=1e-4 max=0.5 severity=error
L kind=rule type=per_period target=clamped(LIM) measure=mean period=1e-4 max=0.5 severity=error
";
    let netlist = write("satlim.cir", deck);
    let output = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-3",
        "--dt",
        "1e-6",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("clamped(SAT)"), "{stderr}");
    assert!(stderr.contains("clamped(LIM)"), "{stderr}");
}

#[test]
fn a_name_that_is_not_a_clamping_block_is_refused_with_its_line() {
    for (card, expected) in [
        (
            "C kind=rule type=per_period target=clamped(NOPE) measure=mean period=5e-3 max=0.8",
            "rule 'C': clamped(NOPE) names no block in this deck",
        ),
        (
            "C kind=rule type=per_period target=clamped(REF) measure=mean period=5e-3 max=0.8",
            "rule 'C': clamped(REF) names a kind=const block",
        ),
        (
            "C kind=rule type=above target=clamped(PLANT) max=0.5",
            "rule 'C': clamped(PLANT) names a kind=tf block",
        ),
    ] {
        let netlist = write("refused.cir", &loop_deck(10.0, card));
        let output = transient(&netlist);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "for {card}:\n{stderr}");
        // The card is the seventh line of the deck.
        assert!(stderr.contains("line 7: "), "for {card}:\n{stderr}");
        assert!(stderr.contains(expected), "for {card}:\n{stderr}");
        assert!(
            stderr.contains("kind=saturation, kind=limit, kind=pid or kind=discretepid"),
            "the refusal says what is accepted, for {card}:\n{stderr}"
        );
    }
}

#[test]
fn a_rule_in_the_netlist_may_name_a_block_in_the_devices_file() {
    // With `--devices` the blocks are in one file and the cards may be in the other, so the name
    // is checked against the blocks of both rather than of the file the card sits in.
    let devices = write("split.devices", &loop_deck(10.0, ""));
    let netlist = write("split.cir", &format!("V1 a 0 1\nR1 a 0 1k\n{HELD_CARD}\n"));
    let output = run(&[
        netlist.to_str().unwrap(),
        "--devices",
        devices.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "20e-3",
        "--dt",
        "1e-6",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("clamped(PI)"), "{stderr}");
}

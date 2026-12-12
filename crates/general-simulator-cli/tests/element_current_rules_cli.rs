//! #292: a `kind=rule` card, a device-line rating and a `kind=port` read the element currents
//! the run computes (#291) exactly as they read a branch current.
//!
//! The reference is the old workaround: the same circuit with a zero-volt sense source in series
//! with each element. That source's current is an unknown the solver solves for, so a rule on
//! it was always evaluated. The two decks are the same circuit, so every finding must agree.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-292-{}", std::process::id()));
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

/// A 12 V buck at 50 kHz and duty 0.4, its load and capacitor read directly.
const BUCK: &str = "\
VIN in 0 12
DSW in sw idealswitchmodel i_max=1.5
DSW kind=ideal_switch r_on=0.01 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=0 body_v_f=0.5 body_g_on=100 gate=block ctrl=GATE
D1 0 sw idealdiodemodel
D1 kind=ideal_diode g_breakdown=0 v_breakdown=-100 g_off=0 v_f=0.4 g_on=100
L1 sw out 1e-3
C1 out 0 1e-4
R1 out 0 5
DUTY kind=const value=0.4
PWM1 kind=pwm freq=50000 in=DUTY
GATE kind=sig2phys domain=voltage in=PWM1
P_IN kind=port v=(in,0) i=-VIN
P_OUT kind=port v=(out,0) i=R1
ETA kind=rule type=efficiency in=P_IN out=P_OUT max=0.5 period=2e-3
CR kind=rule type=above target=I(C1) max=0.5
DR kind=rule type=above target=I(D1) max=1.2
";

/// The same circuit with a zero-volt source in series with the switch, the diode, the capacitor
/// and the load, and every rule and port naming the source instead.
const BUCK_SENSED: &str = "\
VIN in 0 12
VS in a 0 i_max=1.5
DSW a sw idealswitchmodel
DSW kind=ideal_switch r_on=0.01 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=0 body_v_f=0.5 body_g_on=100 gate=block ctrl=GATE
VD 0 d 0
D1 d sw idealdiodemodel
D1 kind=ideal_diode g_breakdown=0 v_breakdown=-100 g_off=0 v_f=0.4 g_on=100
L1 sw out 1e-3
VC out c 0
C1 c 0 1e-4
VR out r 0
R1 r 0 5
DUTY kind=const value=0.4
PWM1 kind=pwm freq=50000 in=DUTY
GATE kind=sig2phys domain=voltage in=PWM1
P_IN kind=port v=(in,0) i=-VIN
P_OUT kind=port v=(out,0) i=VR
ETA kind=rule type=efficiency in=P_IN out=P_OUT max=0.5 period=2e-3
CR kind=rule type=above target=I(VC) max=0.5
DR kind=rule type=above target=I(VD) max=1.2
";

/// Every event of a run's `.events.jsonl`, as (rule, kind, step, value).
fn events(netlist: &std::path::Path) -> Vec<(String, String, u64, f64)> {
    let text = fs::read_to_string(netlist.with_extension("events.jsonl")).expect("the log");
    text.lines()
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
            (
                v["rule"].as_str().unwrap_or_default().to_string(),
                v["kind"].as_str().unwrap_or_default().to_string(),
                v["step"].as_u64().unwrap_or_default(),
                v["value"].as_f64().unwrap_or(f64::NAN),
            )
        })
        .filter(|(_, kind, _, _)| kind != "summary")
        .collect()
}

#[test]
fn a_rule_a_rating_and_a_port_read_an_element_current_as_they_read_a_sense_source() {
    let direct = write("direct.cir", BUCK);
    let sensed = write("sensed.cir", BUCK_SENSED);
    // `--currents branches` on the direct deck: the columns are not written, and the rules still
    // read the currents.
    let args = ["--mode", "transient", "--tfinal", "6e-3", "--dt", "2e-7"];
    let a = run(&[
        &[direct.to_str().unwrap()],
        &args[..],
        &["--currents", "branches"],
    ]
    .concat());
    let b = run(&[&[sensed.to_str().unwrap()], &args[..]].concat());
    let header = String::from_utf8_lossy(&a.stdout);
    let header = header.lines().next().expect("a header");
    assert!(!header.contains("I(R1)"), "{header}");

    let a_events = events(&direct);
    let b_events = events(&sensed);
    for rule in ["i_max", "ETA", "CR", "DR"] {
        assert!(
            a_events.iter().any(|(r, _, _, _)| r == rule),
            "{rule} never reported:\n{}",
            String::from_utf8_lossy(&a.stderr)
        );
    }
    assert_eq!(a_events.len(), b_events.len());
    let mut worst: f64 = 0.0;
    for (x, y) in a_events.iter().zip(&b_events) {
        assert_eq!((&x.0, &x.1, x.2), (&y.0, &y.1, y.2), "{x:?} vs {y:?}");
        worst = worst.max((x.3 - y.3).abs());
    }
    assert!(worst < 1e-9, "worst disagreement {worst:e}");
    assert_eq!(a.status.code(), b.status.code());
}

#[test]
fn a_current_rating_on_a_resistor_is_evaluated() {
    // $12 / 50 = 0.24$ A, every step.
    let over = write("r_over.cir", "VIN vin 0 12\nR1 vin 0 50 i_max=0.2\n");
    let output = run(&[
        over.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-5",
        "--dt",
        "1e-6",
    ]);
    assert_eq!(output.status.code(), Some(2), "a rating is an error");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("R1.i_max"), "{stderr}");
    assert!(stderr.contains("0.2400"), "{stderr}");

    let under = write("r_under.cir", "VIN vin 0 12\nR1 vin 0 50 i_max=0.3\n");
    let output = run(&[
        under.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-5",
        "--dt",
        "1e-6",
    ]);
    assert_eq!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("0 violated, 1 passed"), "{stderr}");
}

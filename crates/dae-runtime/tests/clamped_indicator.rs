//! The `clamped(NAME)` indicator (#63, part 2): 1 on an accepted step where a clamping block's
//! output differs from its unclamped value, 0 otherwise, published only for the blocks a caller
//! named.
//!
//! What is pinned here is the runtime's half: the value for each of the four block kinds that
//! clamp -- `kind=saturation`, `kind=limit`, and the anti-windup clamp of `kind=pid` and
//! `kind=discretepid` -- both while clamping and while not, and that a run which asked for
//! nothing gets nothing. The rule quantity that reads it, and the refusal of a name that is not
//! one of these blocks, are the CLI's half: `general-simulator-cli/tests/clamped_rule_cli.rs`.

use std::collections::{BTreeMap, BTreeSet};

use dae_runtime::{
    clamped_indicator, run_transient, AdaptiveConfig, Indicators, SignalValue, TimeStep,
    TransientCallbacks, TransientRun,
};
use general_spice_core::Dialect;

/// Every clamping block twice, once driven into its clamp and once not.
///
/// - `SAT_*`: a symmetric clamp at $\pm 1$, fed $0.5$ (inside) and $2$ (outside).
/// - `LIM_*`: wired bounds, fed $0.5$ inside $[0, 1]$, and $-3$ against the same bounds given
///   reversed (`in2=1 in3=0`), which `limit` sorts.
/// - `PI_*`: a pure integrator, $y = 1000\,t$ for a unit error, so it reaches a clamp at $1$
///   at $t = 1\,\text{ms}$ and a clamp at $100$ never within the run.
/// - `DPI_*`: the same integrator sampled every $100\,\mu\text{s}$ with forward Euler, so its
///   output climbs $0.1$ per sample and reaches $1$ on the tenth.
const DECK: &str = "\
V1 a 0 1
R1 a 0 1k
ONE kind=const value=1
ZERO kind=const value=0
HALF kind=const value=0.5
TWO kind=const value=2
NEG kind=const value=-3
SAT_FREE kind=saturation in=HALF limit=1
SAT_HELD kind=saturation in=TWO limit=1
LIM_FREE kind=limit in1=HALF in2=ZERO in3=ONE
LIM_HELD kind=limit in1=NEG in2=ONE in3=ZERO
PI_FREE kind=pid in=ONE kp=0 ki=1000 kd=0 n=100 clamp_lo=-100 clamp_hi=100
PI_HELD kind=pid in=ONE kp=0 ki=1000 kd=0 n=100 clamp_lo=-1 clamp_hi=1
DPI_FREE kind=discretepid in=ONE kp=0 ki=1000 kd=0 n=100 ts=1e-4 clamp_lo=-100 clamp_hi=100
DPI_HELD kind=discretepid in=ONE kp=0 ki=1000 kd=0 n=100 ts=1e-4 clamp_lo=-1 clamp_hi=1
G kind=gain k=2 in=ONE
";

/// Every accepted step's `(t, outputs)`, with `watch` asked for, at a fixed step.
fn run(watch: &[&str]) -> Vec<(f64, BTreeMap<String, SignalValue>)> {
    run_with(watch, TimeStep::Fixed(1e-5))
}

fn run_with(watch: &[&str], step: TimeStep) -> Vec<(f64, BTreeMap<String, SignalValue>)> {
    let system = general_mna::build_system(DECK, Dialect::Ngspice).expect("the deck builds");
    let indicators = Indicators {
        clamped: watch.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>(),
    };
    let mut rows = Vec::new();
    run_transient(
        TransientRun::new(DECK, Dialect::Ngspice, 3e-3, step)
            .with_devices(&system.ideal_diodes, &system.ideal_switches)
            .with_blocks(&system.blocks, &system.gates)
            .shared_r_on(system.shared_r_on)
            .max_adaptive_steps(1_000_000)
            .indicators(&indicators),
        TransientCallbacks {
            on_report: |_| {},
            on_step: |t, _, outputs| {
                rows.push((t, outputs));
                Ok(())
            },
        },
    )
    .expect("the run completes");
    rows
}

/// The indicator for `block` on every step, as read from the outputs.
fn indicator(rows: &[(f64, BTreeMap<String, SignalValue>)], block: &str) -> Vec<(f64, f64)> {
    let key = clamped_indicator(block);
    rows.iter()
        .map(|(t, outputs)| match outputs.get(&key) {
            Some(SignalValue::Scalar(v)) => (*t, *v),
            other => panic!("{key} at t = {t}: expected a scalar, got {other:?}"),
        })
        .collect()
}

const ALL: [&str; 8] = [
    "SAT_FREE", "SAT_HELD", "LIM_FREE", "LIM_HELD", "PI_FREE", "PI_HELD", "DPI_FREE", "DPI_HELD",
];

#[test]
fn the_indicator_is_spelled_as_the_rule_quantity() {
    assert_eq!(clamped_indicator("PI"), "clamped(PI)");
}

#[test]
fn a_saturation_is_clamped_exactly_while_its_input_is_past_the_limit() {
    let rows = run(&ALL);
    assert!(indicator(&rows, "SAT_FREE").iter().all(|&(_, v)| v == 0.0));
    assert!(indicator(&rows, "SAT_HELD").iter().all(|&(_, v)| v == 1.0));
}

#[test]
fn a_limit_is_clamped_exactly_while_its_input_is_outside_its_bounds_in_either_order() {
    let rows = run(&ALL);
    assert!(indicator(&rows, "LIM_FREE").iter().all(|&(_, v)| v == 0.0));
    assert!(indicator(&rows, "LIM_HELD").iter().all(|&(_, v)| v == 1.0));
}

#[test]
fn a_pid_is_clamped_from_the_step_its_integrator_reaches_the_bound() {
    let rows = run(&ALL);
    assert!(indicator(&rows, "PI_FREE").iter().all(|&(_, v)| v == 0.0));
    let held = indicator(&rows, "PI_HELD");
    // $y = 1000\,t$ reaches 1 at 1 ms. Allow one step either side for where the tentative step
    // lands; everything well before is free and everything well after is held.
    for &(t, v) in &held {
        if t < 0.98e-3 {
            assert_eq!(v, 0.0, "free before the clamp, t = {t}");
        } else if t > 1.02e-3 {
            assert_eq!(v, 1.0, "held after the clamp, t = {t}");
        }
    }
}

#[test]
fn a_discrete_pid_is_clamped_from_the_sample_that_reaches_the_bound_and_stays_so_between_samples() {
    let rows = run(&ALL);
    assert!(indicator(&rows, "DPI_FREE").iter().all(|&(_, v)| v == 0.0));
    let held = indicator(&rows, "DPI_HELD");
    // The tenth sample asks for 1.0 and the eleventh for 1.1; from there on every sample is
    // clamped, and so is every step between two samples, because the output those steps hold
    // is the clamped one.
    for &(t, v) in &held {
        if t < 0.95e-3 {
            assert_eq!(v, 0.0, "free before the clamp, t = {t}");
        } else if t > 1.15e-3 {
            assert_eq!(v, 1.0, "held after the clamp, t = {t}");
        }
    }
}

#[test]
fn a_run_that_asked_for_nothing_publishes_nothing() {
    let rows = run(&[]);
    assert!(rows
        .iter()
        .all(|(_, outputs)| outputs.keys().all(|k| !k.starts_with("clamped("))));
}

#[test]
fn only_the_named_blocks_are_published() {
    let rows = run(&["PI_HELD"]);
    for (_, outputs) in &rows {
        let published: Vec<&String> = outputs
            .keys()
            .filter(|k| k.starts_with("clamped("))
            .collect();
        assert_eq!(published, vec!["clamped(PI_HELD)"]);
    }
}

#[test]
fn a_block_that_cannot_clamp_publishes_nothing_even_if_named() {
    // The caller is the one that refuses such a name, with the deck's line in hand; the runtime
    // only declines to invent a value for it.
    let rows = run(&["G"]);
    assert!(rows
        .iter()
        .all(|(_, outputs)| !outputs.contains_key("clamped(G)")));
}

#[test]
fn an_adaptive_run_publishes_the_accepted_steps_indicator() {
    // The adaptive loop may evaluate the blocks several times per step and keep only the last
    // trial, so this pins the second of the two places an indicator is published.
    let rows = run_with(
        &["PI_HELD", "SAT_HELD"],
        TimeStep::Adaptive(AdaptiveConfig {
            dt_init: 1e-6,
            dt_min: 1e-9,
            dt_max: 2e-5,
            reltol: 1e-4,
            abstol: 1e-7,
        }),
    );
    assert!(rows.len() > 10, "{} steps", rows.len());
    assert!(indicator(&rows, "SAT_HELD").iter().all(|&(_, v)| v == 1.0));
    for &(t, v) in &indicator(&rows, "PI_HELD") {
        if t < 0.9e-3 {
            assert_eq!(v, 0.0, "free before the clamp, t = {t}");
        } else if t > 1.1e-3 {
            assert_eq!(v, 1.0, "held after the clamp, t = {t}");
        }
    }
}

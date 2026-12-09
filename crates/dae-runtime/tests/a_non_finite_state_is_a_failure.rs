//! A solved step whose state is not finite is a failure, not a result (#199).
//!
//! # The circuit
//!
//! Two *ideal* switches — `r_on = 0`, so a closed one is a zero-ohm branch — in **series**
//! across an ideal voltage source:
//!
//! ```text
//! V1 a 0 5
//! DSW1 a m sw
//! DSW2 m 0 sw
//! ```
//!
//! A closed switch is stamped as the conductance $1/R_{on}$, which at $R_{on} = 0$ is
//! $+\infty$. In series, the infinity lands in two rows with opposite signs, the elimination
//! computes $\infty - \infty = \text{NaN}$, and nothing in the factorisation refuses a `NaN`
//! pivot (GOTCHA-007). Before #199 the run returned `Ok` with every unknown `NaN`, and a
//! transient run wrote that column to its CSV and exited zero.
//!
//! The *parallel* form of the same mistake is the singular matrix
//! `a_solver_failure_says_where.rs` pins; this is the half of GOTCHA-007 that had no gate.
//!
//! Every assertion below reads the error through its `Display` and its L4 record rather than by
//! matching a variant, so that this file compiles against the code before the fix and fails
//! there for the reason it exists: the run was accepted.

use std::collections::BTreeMap;

use dae_runtime::diagnostic::Diagnostic;
use dae_runtime::{
    simulate_transient_with_ideal_switches, solve_dc_with_ideal_switches, DaeError, GateState,
};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

/// The issue's own deck, unchanged.
const SERIES: &str = "V1 a 0 5\nDSW1 a m sw\nDSW2 m 0 sw";

/// The same series pair across a source that also feeds an RC, so the run is a real transient
/// that solves until the gate edge below.
const SERIES_WITH_LOAD: &str = "V1 a 0 5\nR1 a 0 10\nC1 a 0 1u\nDSW1 a m sw\nDSW2 m 0 sw";
const DT: f64 = 1e-7;
/// Between two samples of the `DT` grid, for the reason `a_solver_failure_says_where.rs` gives:
/// the first step at or past it is $\lceil 4.9995 \times 10^{-4} / 10^{-7} \rceil = 5000$
/// counting from one, index 4999 counting from zero.
const GATE_INSTANT: f64 = 4.9995e-4;

fn ideal_switch() -> IdealSwitch {
    // `r_on = 0` is the whole point; a body diode with `g_off = 0` blocks completely.
    IdealSwitch::new(0.0, IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0))
}

fn operating_point_error() -> DaeError {
    let switch = ideal_switch();
    match solve_dc_with_ideal_switches(
        SERIES,
        Dialect::Ngspice,
        &BTreeMap::new(),
        &BTreeMap::from([
            ("DSW1".to_string(), (switch, GateState::On)),
            ("DSW2".to_string(), (switch, GateState::On)),
        ]),
        0.0,
    ) {
        Ok(point) => panic!(
            "two zero-ohm switches in series across an ideal source must not solve, but the \
             operating point was accepted: {:?} = {:?}",
            point.unknowns, point.x
        ),
        Err(error) => error,
    }
}

fn transient_error() -> DaeError {
    // A body diode that leaks, $g_{off} = 10^{-9}\,\text{S}$: with $g_{off} = 0$ the node `m`
    // between two *open* switches is floating, so the run would fail as a singular matrix on
    // its first step instead of reaching the gate edge this test is about.
    let switch = IdealSwitch::new(0.0, IdealDiode::new(0.0, -1e4, 1e-9, 0.7, 1.0));
    let ideal_switches =
        BTreeMap::from([("DSW1".to_string(), switch), ("DSW2".to_string(), switch)]);
    match simulate_transient_with_ideal_switches(
        SERIES_WITH_LOAD,
        Dialect::Ngspice,
        &BTreeMap::new(),
        &ideal_switches,
        |_name, t| {
            if t >= GATE_INSTANT {
                GateState::On
            } else {
                GateState::Off
            }
        },
        0.0,
        None,
        1e-3,
        DT,
    ) {
        Ok(trace) => {
            let (t, last) = trace.last().expect("a run of 10,000 steps has a last step");
            panic!(
                "the run was accepted with {} steps; at t = {t} its state was {:?} = {:?}",
                trace.len(),
                last.unknowns,
                last.x
            )
        }
        Err(error) => error,
    }
}

#[test]
fn an_operating_point_with_a_nan_state_is_refused() {
    let error = operating_point_error();
    let record = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();
    assert_eq!(record["code"], "non-finite-state", "{record}");
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["severity"], "error");
    // Every unknown went `NaN`, and the record names them by the deck's own names.
    assert_eq!(
        record["fields"]["unknowns"],
        serde_json::json!(["V(a)", "V(m)", "I(V1)"]),
        "{record}"
    );
    // An operating point is not a step of anything.
    assert!(error.location().is_none(), "{error}");
    assert!(record.get("when").is_none(), "{record}");
}

#[test]
fn a_transient_run_that_goes_non_finite_is_located_at_that_step() {
    let error = transient_error();
    let record = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();
    assert_eq!(record["code"], "non-finite-state", "{record}");

    let expected_step = (GATE_INSTANT / DT).ceil() as usize - 1;
    assert_eq!(expected_step, 4999);
    let at = error
        .location()
        .expect("raised inside the fold, so located like every other solve failure");
    assert_eq!(at.step, expected_step);
    assert!((at.time - 5e-4).abs() < 1e-12, "{}", at.time);
    assert_eq!(record["when"]["step"], 4999);
    assert_eq!(
        record["fields"]["conducting"],
        serde_json::json!(["DSW1", "DSW2"])
    );
    assert_eq!(
        record["fields"]["gated_on"],
        serde_json::json!(["DSW1", "DSW2"])
    );
    assert!(
        record["fields"]["unknowns"]
            .as_array()
            .is_some_and(|names| names.contains(&serde_json::json!("V(m)"))),
        "the record names which unknowns went non-finite: {record}"
    );
}

#[test]
fn the_sentence_names_the_unknowns_and_then_the_instant() {
    let error = transient_error();
    let sentence = error.to_string();
    assert!(
        sentence.starts_with("the solved state is not finite"),
        "{sentence}"
    );
    assert!(sentence.contains("V(m)"), "{sentence}");
    assert!(
        sentence.ends_with(
            "-- at t = 5.000000e-4 s, step 4999, DSW1 and DSW2 were conducting and nothing \
             was blocking"
        ),
        "{sentence}"
    );
}

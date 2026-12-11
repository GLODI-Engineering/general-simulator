//! A circuit matrix with an infinite entry is refused as its own failure, not as a singular
//! matrix and not as a `NaN` state (#220).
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
//! $+\infty$. In series, the infinity lands in two rows with opposite signs and the elimination
//! would compute $\infty - \infty = \text{NaN}$ (GOTCHA-007). Before #199 the run returned `Ok`
//! with every unknown `NaN`; from #199 the fold's state check caught it as `non-finite-state`.
//! Since general-mna#110 the factorisation refuses the infinite pivot candidate itself, before
//! any `NaN` exists, and this repository reports that refusal as `non-finite-matrix`: the
//! failure is named at the column it was met in, by the deck's own name for that unknown.
//!
//! The candidate is met in column 0, the unknown `V(a)`: the first column's search is the first
//! search, and node `a` is where the closed `DSW1` stamps $+\infty$ on the diagonal.
//!
//! The *parallel* form of the same mistake is the singular matrix
//! `a_solver_failure_says_where.rs` pins. What `non-finite-state` still catches -- a solve that
//! overflowed from a matrix the factorisation accepted -- is pinned by
//! `a_non_finite_state_is_a_failure.rs`.
//!
//! Every assertion below reads the error through its `Display` and its L4 record rather than by
//! matching a variant, so that this file compiles against a mapping that folds the refusal into
//! `linear`, and fails there for the reason it exists.

use std::collections::BTreeMap;

use dae_runtime::diagnostic::Diagnostic;
use dae_runtime::{
    simulate_transient_gated, solve_dc_with_ideal_switches, DaeError, GateState, TimeStep,
    TransientRun,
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
    match simulate_transient_gated(
        TransientRun::new(
            SERIES_WITH_LOAD,
            Dialect::Ngspice,
            1e-3,
            TimeStep::Fixed(DT),
        )
        .with_devices(&BTreeMap::new(), &ideal_switches)
        .shared_r_on(0.0),
        |_name, t| {
            if t >= GATE_INSTANT {
                GateState::On
            } else {
                GateState::Off
            }
        },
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
fn an_operating_point_with_an_infinite_entry_is_refused_at_its_column() {
    let error = operating_point_error();
    let record = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();
    assert_eq!(
        record["code"], "non-finite-matrix",
        "not `linear` (the matrix is not singular) and not `non-finite-state` (no state was \
         solved): {record}"
    );
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["severity"], "error");
    assert_eq!(record["fields"]["column"], 0, "{record}");
    assert_eq!(record["fields"]["unknown"], "V(a)", "{record}");
    assert!(record["fields"]["row"].is_u64(), "{record}");
    // An operating point is not a step of anything.
    assert!(error.location().is_none(), "{error}");
    assert!(record.get("when").is_none(), "{record}");
}

#[test]
fn a_transient_run_that_meets_an_infinite_entry_is_located_at_that_step() {
    let error = transient_error();
    let record = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();
    assert_eq!(record["code"], "non-finite-matrix", "{record}");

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
    assert_eq!(record["fields"]["column"], 0, "{record}");
    assert_eq!(record["fields"]["unknown"], "V(a)", "{record}");
}

#[test]
fn the_sentence_names_the_entry_and_the_unknown_and_then_the_instant() {
    let error = transient_error();
    assert_eq!(
        error.to_string(),
        "the circuit matrix holds a non-finite entry (NaN or infinity) at column 0, the unknown \
         `V(a)`: an infinite conductance reached it, usually a conducting zero-valued \
         resistance (an ideal switch with `r_on = 0`, or a zero-ohm resistor) -- at t = \
         5.000000e-4 s, step 4999, DSW1 and DSW2 were conducting and nothing was blocking. \
         Give that resistance a small finite value instead"
    );
    // #196: the L4 record carries the two halves apart.
    let record = Diagnostic::from_dae_error(&error);
    assert_eq!(
        record.hint.as_deref(),
        Some("Give that resistance a small finite value instead")
    );
    assert!(!record.message.contains("Give"), "{}", record.message);
}

/// The *parallel* form of the same mistake now fails with the same code.
///
/// GOTCHA-007's two decks used to fail differently: the parallel one as a singular matrix,
/// because dividing a finite entry by the $+\infty$ pivot gives exactly zero, and the series one
/// as a `NaN` state. The infinity is a pivot candidate in both, so both are now refused before
/// the elimination makes anything of it, and one mistake gets one code.
#[test]
fn the_parallel_zero_ohm_deck_fails_with_the_same_code() {
    let switch = ideal_switch();
    let error = solve_dc_with_ideal_switches(
        "V1 a 0 5\nDSW1 a 0 sw\nDSW2 a 0 sw",
        Dialect::Ngspice,
        &BTreeMap::new(),
        &BTreeMap::from([
            ("DSW1".to_string(), (switch, GateState::On)),
            ("DSW2".to_string(), (switch, GateState::On)),
        ]),
        0.0,
    )
    .expect_err("two zero-ohm switches across an ideal source must not solve");
    let record = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();
    assert_eq!(record["code"], "non-finite-matrix", "{record}");
    assert_eq!(record["fields"]["unknown"], "V(a)", "{record}");
}

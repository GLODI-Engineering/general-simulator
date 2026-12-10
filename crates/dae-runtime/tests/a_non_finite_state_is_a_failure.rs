//! A solved step whose state is not finite is a failure, not a result (#199).
//!
//! # What still reaches this check
//!
//! This file used to pin GOTCHA-007's series deck, two zero-ohm switches in series across an
//! ideal source. Since general-mna#110 the factorisation refuses that matrix's infinite entry
//! before any `NaN` exists, and it fails as `non-finite-matrix` instead
//! (`a_non_finite_matrix_entry_is_its_own_failure.rs`, #220). The state check stays as the
//! backstop for what a factorisation cannot see: a matrix it *accepted*, whose solve still
//! overflowed.
//!
//! # The circuit
//!
//! ```text
//! I1 0 a 1e308
//! R1 a 0 1e10
//! ```
//!
//! Every entry is finite and the one pivot, $G = 10^{-10}\,\text{S}$, is above the tolerance, so
//! the matrix factors. The answer is $V(a) = I/G = 10^{308} \cdot 10^{10} = 10^{318}$, which is
//! beyond the largest `f64` (about $1.8 \times 10^{308}$) and comes out $+\infty$. The netlist
//! refuses a literal infinite value, so overflow in the solve is the honest way to get here.
//!
//! Every assertion reads the error through its `Display` and its L4 record rather than by
//! matching a variant, as before.

use std::collections::BTreeMap;

use dae_runtime::diagnostic::Diagnostic;
use dae_runtime::{
    simulate_transient_gated, solve_dc_with_ideal_switches, DaeError, TimeStep, TransientRun,
};
use general_spice_core::Dialect;

const OVERFLOW: &str = "I1 0 a 1e308\nR1 a 0 1e10";

/// The same source and resistor with a capacitor, so the run is a real transient.
///
/// The first step is backward Euler: $(G + C/\Delta t)\,V_0 = I$ with
/// $C/\Delta t = 10^{-6}/10^{-7} = 10\,\text{S}$, so $V_0 \approx 10^{307}$, finite. The second is
/// trapezoidal, whose right-hand side carries $(I_n + I_{n+1})/2 + (C/\Delta t)\,V_0$, and
/// $10^{308} + 10^{308}$ is already past the largest `f64`. So the run solves step 0 and fails on
/// step 1, at $t = 2\Delta t = 2 \times 10^{-7}\,\text{s}$ -- derived here, not read off the
/// failure.
const OVERFLOW_WITH_CAPACITOR: &str = "I1 0 a 1e308\nR1 a 0 1e10\nC1 a 0 1u";
const DT: f64 = 1e-7;

fn operating_point_error() -> DaeError {
    match solve_dc_with_ideal_switches(
        OVERFLOW,
        Dialect::Ngspice,
        &BTreeMap::new(),
        &BTreeMap::new(),
        0.0,
    ) {
        Ok(point) => panic!(
            "a solve that overflowed must not be accepted: {:?} = {:?}",
            point.unknowns, point.x
        ),
        Err(error) => error,
    }
}

fn transient_error() -> DaeError {
    match simulate_transient_gated(
        TransientRun::new(
            OVERFLOW_WITH_CAPACITOR,
            Dialect::Ngspice,
            1e-3,
            TimeStep::Fixed(DT),
        )
        .with_devices(&BTreeMap::new(), &BTreeMap::new())
        .shared_r_on(0.0),
        |_name, _t| unreachable!("there are no switches to gate"),
    ) {
        Ok(trace) => {
            let (t, last) = trace.last().expect("a run has a last step");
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
fn an_operating_point_with_an_infinite_state_is_refused() {
    let error = operating_point_error();
    let record = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();
    assert_eq!(record["code"], "non-finite-state", "{record}");
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["severity"], "error");
    // The record names the unknown that went non-finite by the deck's own name.
    assert_eq!(
        record["fields"]["unknowns"],
        serde_json::json!(["V(a)"]),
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

    let at = error
        .location()
        .expect("raised inside the fold, so located like every other solve failure");
    assert_eq!(
        at.step, 1,
        "the first trapezoidal step is the one that overflows"
    );
    assert!((at.time - 2.0 * DT).abs() < 1e-18, "{}", at.time);
    assert_eq!(record["when"]["step"], 1);
    assert!(
        record["fields"]["unknowns"]
            .as_array()
            .is_some_and(|names| names.contains(&serde_json::json!("V(a)"))),
        "the record names which unknowns went non-finite: {record}"
    );
}

#[test]
fn the_sentence_names_the_unknowns_and_then_the_instant() {
    let error = transient_error();
    let sentence = error.to_string();
    assert!(
        sentence.starts_with("the solved state is not finite: V(a) was NaN or infinite"),
        "{sentence}"
    );
    assert!(sentence.contains("overflowed"), "{sentence}");
    assert!(
        sentence.ends_with("-- at t = 2.000000e-7 s, step 1"),
        "{sentence}"
    );
}

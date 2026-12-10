//! A solver failure says *where*: which step, which instant, which switches.
//!
//! The failure this is about is the one a user cannot act on. A converter stops solving at one
//! switching instant, the exit code says the run died, and nothing says where — so there is no
//! instant to put a marker on and no way to tell which switch configuration failed. The
//! difference this file exists to pin is the difference between *"your circuit is broken"* and
//! *"at t = 5.000000e-4 s, step 4999, DSW1 and DSW2 were conducting"* (#187).
//!
//! # The circuit
//!
//! Two ideal switches across one ideal voltage source, gated off and then both gated on at the
//! same instant:
//!
//! ```text
//! V1 a 0 5        an ideal 5 V source
//! R1 a 0 10       a load, so the run before the short is a well-posed circuit
//! C1 a 0 1u       state, so this is a real transient and not a sequence of operating points
//! DSW1 a 0 sw     ideal switch, gated off until the instant below
//! DSW2 a 0 sw     the same
//! ```
//!
//! With $R_{on} = 10^{-15}\,\Omega$ a conducting switch is a short as far as the factorisation
//! can tell, so closing both of them shorts `V1`. In the unknowns $(V(a), I(V1))$ the matrix is
//! $\begin{pmatrix} 2/R_{on} + \ldots & 1 \\ 1 & 0 \end{pmatrix}$; eliminating the first column
//! leaves the pivot $-R_{on}/2 \approx -5 \times 10^{-16}$, below the $10^{-12}$ pivot
//! tolerance, so the matrix is singular at column 1 — one of the three causes the engine's own
//! sentence already names. Before that instant both switches are their body diodes, blocking,
//! and the circuit is an RC across a source, which solves.
//!
//! The on-resistance is tiny rather than zero on purpose. At $R_{on} = 0$ the stamp is
//! $1/R_{on} = +\infty$, and since general-mna#110 the factorisation refuses that entry as
//! non-finite before it can find the matrix singular, so the zero-ohm deck now fails as
//! `non-finite-matrix` (#220, `a_non_finite_matrix_entry_is_its_own_failure.rs`) and is no
//! longer a fixture for a *singular* matrix.
//!
//! The gate instant, $4.9995 \times 10^{-4}\,\text{s}$, is deliberately **between** two steps
//! of the $\Delta t = 10^{-7}\,\text{s}$ grid rather than on one: a loop's accumulated `t`
//! carries one rounding error per step, and a threshold sitting exactly on a sample would make
//! which step fails a question about floating-point luck. The first step at or past it is step
//! $\lceil 4.9995 \times 10^{-4} / 10^{-7} \rceil = 5000$ counting from one, which is index
//! 4999 counting from zero — derived here rather than read off the failure it is checking.

use std::collections::BTreeMap;

use dae_runtime::diagnostic::Diagnostic;
use dae_runtime::{
    simulate_transient_gated, DaeError, DeviceState, GateState, TimeStep, TransientRun,
};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

const NETLIST: &str = "V1 a 0 5\nR1 a 0 10\nC1 a 0 1u\nDSW1 a 0 sw\nDSW2 a 0 sw";
const DT: f64 = 1e-7;
const GATE_INSTANT: f64 = 4.9995e-4;
/// Small enough that the closed pair is a short to the factorisation, finite so that it is a
/// *singular* matrix rather than an infinite entry; see the module doc.
const R_ON: f64 = 1e-15;

/// The run: both switches close at `GATE_INSTANT` and the source is shorted from there on.
fn shorted_run() -> DaeError {
    // `R_ON`: small enough to be a short to the factorisation (see the module doc). A body diode
    // with `g_off = 0` blocks completely while the gate is off.
    let switch = IdealSwitch::new(R_ON, IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0));
    let ideal_switches =
        BTreeMap::from([("DSW1".to_string(), switch), ("DSW2".to_string(), switch)]);
    simulate_transient_gated(
        TransientRun::new(NETLIST, Dialect::Ngspice, 1e-3, TimeStep::Fixed(DT))
            .with_devices(&BTreeMap::new(), &ideal_switches)
            .shared_r_on(R_ON),
        |_name, t| {
            if t >= GATE_INSTANT {
                GateState::On
            } else {
                GateState::Off
            }
        },
    )
    .expect_err("two ideal switches across an ideal source is a short, and must not solve")
}

#[test]
fn the_reported_instant_is_the_one_the_user_would_look_at() {
    let error = shorted_run();
    let at = error
        .location()
        .expect("a failure inside a transient step knows which step it was");

    // The step the gate edge lands on, derived from the grid rather than from the answer.
    let expected_step = (GATE_INSTANT / DT).ceil() as usize - 1;
    assert_eq!(expected_step, 4999);
    assert_eq!(
        at.step, expected_step,
        "the run failed on the first step at which both switches were commanded on, and that \
         is the step the diagnostic must name"
    );
    // The full `f64`, not the six figures the sentence prints: a displayer puts its marker here.
    assert!(
        (at.time - 5e-4).abs() < 1e-12,
        "reported instant {} s is not the step-4999 sample at 5e-4 s",
        at.time
    );
    // The last instant that *did* solve is one step earlier, so the reported one is the first
    // that is missing from the output -- which is where a reader's eye goes.
    assert!(at.time - DT < GATE_INSTANT);
}

#[test]
fn the_reported_configuration_names_both_switches_as_conducting() {
    let error = shorted_run();
    let at = error.location().expect("located");

    assert_eq!(
        at.switches.conducting(),
        vec!["DSW1", "DSW2"],
        "both switches were commanded on at this step, and both are the diagnosis"
    );
    assert_eq!(
        at.switches.blocking(),
        Vec::<&str>::new(),
        "nothing was blocking: with both channels closed there is no device left in the \
         complementarity problem at all"
    );
    assert_eq!(
        at.switches.gated_on(),
        vec!["DSW1", "DSW2"],
        "a gate command is exact for the failing step, unlike a segment carried over from the \
         step before it"
    );
    for (_, state) in at.switches.devices() {
        assert_eq!(state, DeviceState::GatedOn);
    }
}

#[test]
fn the_sentence_a_user_reads_is_the_failure_then_the_instant_then_the_switches() {
    let error = shorted_run();
    assert_eq!(
        error.to_string(),
        "the circuit matrix is singular at column 1: some node or branch is not determined by \
         the netlist (a floating node, a shorted voltage source, or two inductors in series \
         with no path to ground) -- at t = 5.000000e-4 s, step 4999, DSW1 and DSW2 were conducting \
         and nothing was blocking"
    );
}

#[test]
fn the_record_carries_the_instant_a_consumer_branches_on() {
    let error = shorted_run();
    let value = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();

    assert_eq!(value["record"], "diagnostic");
    assert_eq!(value["stage"], "solve");
    assert_eq!(
        value["code"], "linear",
        "the code is the inner failure's own: a step index is not a kind of failure"
    );
    assert_eq!(value["severity"], "error");
    assert_eq!(value["when"]["step"], 4999);
    assert!((value["when"]["time"].as_f64().unwrap() - 5e-4).abs() < 1e-12);
    assert_eq!(
        value["fields"]["conducting"],
        serde_json::json!(["DSW1", "DSW2"])
    );
    assert_eq!(value["fields"]["blocking"], serde_json::json!([]));
    assert_eq!(
        value["fields"]["gated_on"],
        serde_json::json!(["DSW1", "DSW2"])
    );
    assert_eq!(value["fields"]["pivot_column"], 1);
}

/// The same failure raised with no step around it keeps saying so, rather than gaining a zero.
///
/// This is the other half of the contract's rule 3 and the reason the location is a wrapper
/// rather than a field: an operating point is not a step of anything, so there is no instant to
/// report for one.
#[test]
fn an_operating_point_has_no_step_to_report() {
    let switch = IdealSwitch::new(R_ON, IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0));
    let error = dae_runtime::solve_dc_with_ideal_switches(
        NETLIST,
        Dialect::Ngspice,
        &BTreeMap::new(),
        &BTreeMap::from([
            ("DSW1".to_string(), (switch, GateState::On)),
            ("DSW2".to_string(), (switch, GateState::On)),
        ]),
        R_ON,
    )
    .expect_err("the same short, with no transient around it");
    assert!(error.location().is_none(), "{error}");
    assert!(
        Diagnostic::from_dae_error(&error).when.is_none(),
        "an absent `when` says this failure happened outside any step"
    );
}

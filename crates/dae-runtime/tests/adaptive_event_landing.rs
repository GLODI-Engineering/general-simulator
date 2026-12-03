//! Regression test for the previously-demonstrated bug (see an internal phase-shift-PWM
//! modulator experiment): under
//! `TimeStep::Adaptive`, once `dt_max` approaches or exceeds a `PhaseShiftPwm` modulator's own
//! switching period, real gate edges were **silently missed** (not just jittered) — the adaptive
//! controller had zero awareness of any block's "when do I next change" information, only ever
//! detecting a gate change *after* a trial step had already landed past it. If two edges fell
//! inside one trial step, both transitions collapsed into a single detected change and a pulse
//! vanished outright.
//!
//! `earliest_next_event_dt` (`crates/dae-runtime/src/block_graph.rs`) fixes this by clamping
//! every outer adaptive-loop trial `dt` to the earliest predicted edge, computed in closed form
//! from the modulator's own persisted phase/last-evaluated inputs, *before* the LTE-driven
//! retry loop ever runs. This test proves the fix directly: it drives an ideal switch with a
//! `PhaseShiftPwm` modulator (fixed 600kHz, 40% duty, 2% dead time on each edge) into a quiet RC
//! load (`RC = 100us >> 1.667us period`, so nothing about the circuit's own LTE would otherwise
//! force a small step near an edge), runs the *same* netlist and modulator under `TimeStep::
//! Adaptive` at the three `dt_max` levels that previously demonstrated missed edges in the
//! sibling experiment (`0.48x`, `0.9x`, and `3x` the switching period), and compares each run's
//! own edge count (transitions of the `MOD` block's own output) against a fine fixed-step ground
//! truth over the same `t_final` — asserting **zero missed edges** at every level.

use std::collections::BTreeMap;

use continuous_blocks::StateSpace;
use dae_runtime::{
    simulate_transient_with_blocks, AdaptiveConfig, BlockInstance, BlockKind, ConstValue,
    GateBinding, PhysicalDomain, SampleTimeSpec, Signal, SignalValue, TimeStep,
    TransientWithBlocksStep,
};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

const FSW: f64 = 600_000.0;
const PERIOD: f64 = 1.0 / FSW;
const DUTY: f64 = 0.4;
const DEAD_FRAC: f64 = 0.02;
const NUM_PERIODS: f64 = 40.0;
const T_FINAL: f64 = NUM_PERIODS * PERIOD;

fn netlist() -> &'static str {
    // V1 -- D1 (ideal switch) -- R1 -- C1 -- ground: RC = 1k * 100n = 100us, ~60x the switching
    // period, so the load is "quiet" -- an LTE-only adaptive controller would happily take huge
    // steps across many periods if not for the event clamp under test.
    "V1 a 0 10\nD1 a b idealswitchmodel\nR1 b c 1k\nC1 c 0 100n"
}

fn blocks() -> Vec<BlockInstance> {
    vec![
        BlockInstance {
            name: "FREQ".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(FSW)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "PHASE".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(0.0)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "DUTY".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(DUTY)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "MOD".to_string(),
            kind: BlockKind::PhaseShiftPwm {
                osc: continuous_blocks::Vco::new(FSW, FSW).unwrap(),
                red: DEAD_FRAC * PERIOD,
                fed: DEAD_FRAC * PERIOD,
                output_names: vec!["MOD".to_string(), "MOD_COMP".to_string()],
            },
            inputs: vec![
                Signal::Block("FREQ".to_string()),
                Signal::Block("PHASE".to_string()),
                Signal::Block("DUTY".to_string()),
            ],
            ic: None,
        },
        BlockInstance {
            name: "MOD_MAIN_GATE".to_string(),
            kind: BlockKind::Sig2Phys {
                domain: PhysicalDomain::Voltage,
            },
            inputs: vec![Signal::Block("MOD".to_string())],
            ic: None,
        },
    ]
}

fn gates() -> BTreeMap<String, GateBinding> {
    let mut gates = BTreeMap::new();
    gates.insert(
        "D1".to_string(),
        GateBinding::Block {
            ctrl: "MOD_MAIN_GATE".to_string(),
            v_gs_th: 0.5,
        },
    );
    gates
}

fn ideal_switches() -> BTreeMap<String, IdealSwitch> {
    let mut m = BTreeMap::new();
    m.insert(
        "D1".to_string(),
        IdealSwitch::new(0.1, IdealDiode::new(0.0, -100.0, 0.0, 0.7, 1.0)),
    );
    m
}

/// Timestamps of every transition (rising or falling) of the `MOD` block's own output.
/// Seeded with the block's own true initial condition (`phase=0`, `red_frac=DEAD_FRAC > 0`, so
/// `main` is OFF *before* any step ever runs) rather than `None` -- otherwise an edge landing
/// exactly on the very first accepted step (as the event clamp itself can legitimately produce)
/// would go uncounted, which is a test-counting artifact, not a missed edge.
fn edge_times(trace: &[TransientWithBlocksStep]) -> Vec<f64> {
    let mut times = Vec::new();
    let mut prev: Option<f64> = Some(0.0);
    for (t, _, outputs) in trace {
        let v = match outputs.get("MOD") {
            Some(SignalValue::Scalar(v)) => *v,
            _ => continue,
        };
        if let Some(p) = prev {
            if (v - p).abs() > 0.5 {
                times.push(*t);
            }
        }
        prev = Some(v);
    }
    times
}

fn count_edges(trace: &[TransientWithBlocksStep]) -> usize {
    edge_times(trace).len()
}

fn run(step: TimeStep) -> Vec<TransientWithBlocksStep> {
    simulate_transient_with_blocks(
        netlist(),
        Dialect::Ngspice,
        &BTreeMap::new(),
        &ideal_switches(),
        &blocks(),
        &gates(),
        0.1,
        None,
        T_FINAL,
        step,
    )
    .unwrap()
}

#[test]
fn adaptive_step_lands_exactly_on_pwm_edges_no_missed_edges() {
    // Fine fixed-step ground truth: 2000 points per switching period, far finer than the
    // dead-time fraction, so every rising/falling threshold is resolved precisely.
    let ground_truth = run(TimeStep::Fixed(PERIOD / 2000.0));
    let expected_edges = count_edges(&ground_truth);
    // Sanity: with duty=0.4 and dead time on both edges, MOD's own {main-on, main-off}
    // transitions happen twice per period (red_frac and duty thresholds) -- confirms the
    // ground truth run itself is behaving as designed, not just "some number of edges."
    assert_eq!(
        expected_edges,
        2 * NUM_PERIODS as usize,
        "ground-truth run's own MOD edge count should be exactly 2 per period"
    );

    // The same dt_max levels (as a fraction of the switching period) that an internal
    // phase-shift-PWM modulator experiment measured as 30/100, 45/100, and 57/100
    // missed edges under the *old*, unclamped adaptive controller.
    for dt_max_frac in [0.48, 0.9, 3.0] {
        let dt_max = dt_max_frac * PERIOD;
        let config = AdaptiveConfig {
            dt_init: PERIOD / 50.0,
            dt_min: PERIOD * 1e-6,
            dt_max,
            reltol: 1e-3,
            abstol: 1e-6,
        };
        let trace = run(TimeStep::Adaptive(config));
        let got_edges = count_edges(&trace);
        if got_edges != expected_edges {
            let gt = edge_times(&ground_truth);
            let ad = edge_times(&trace);
            eprintln!("ground truth edges ({}): {:?}", gt.len(), gt);
            eprintln!("adaptive edges ({}): {:?}", ad.len(), ad);
        }
        assert_eq!(
            got_edges,
            expected_edges,
            "dt_max={dt_max_frac}x period: expected {expected_edges} MOD edges (matching fine \
             fixed-step ground truth), got {got_edges} -- missed {}",
            expected_edges as i64 - got_edges as i64
        );

        // Bounded step count: a real bug (fixed alongside this test -- see
        // `next_pwm_edge_dt`'s own doc comment in block_graph.rs) made landing exactly on an
        // edge report that same edge as "0 dt away" on the very next call, stalling the
        // adaptive loop at a near-zero dt indefinitely -- correct edge COUNT eventually, given
        // enough (potentially billions of) steps, but each stalled step still grows the
        // in-memory trace, which is what actually exhausted memory on a real run. This bound
        // (100x the number of true edges, generous headroom over the ~1-2 steps/edge this event
        // clamp should normally need) catches that stall class directly, not just its eventual
        // correctness.
        assert!(
            trace.len() < 100 * expected_edges,
            "dt_max={dt_max_frac}x period: {} steps for {expected_edges} true edges is far more \
             than the event clamp should ever need -- looks like a near-zero-dt stall, not \
             normal LTE-driven refinement",
            trace.len()
        );
    }
}

/// A block's own sample period is honoured **exactly** under adaptive stepping, where the solver
/// is free to land on it.
///
/// **This test passes against the accumulate-and-reset scheduler too, and that is the finding
/// rather than a weakness.** #177 asserted that adaptive stepping suffered worse than a fixed
/// step, because `dt` varies there. It does not, and the reason is machinery that was already
/// here: `earliest_next_event_dt` clamps the trial `dt` to the next predicted block hit, so the
/// stepper **lands on** each hit instead of striding past it. Discarding the overshoot is
/// harmless when there is no overshoot — a hit that lands exactly on `k * ts` makes "one period
/// from here" and "the next multiple" the same instant.
///
/// So the defect is a fixed-step one, and
/// `a_period_that_is_not_a_multiple_of_the_step_still_averages_to_the_period` in
/// `discrete_blocks.rs` is the test that catches it; this one was written expecting to be a
/// second guard and was watched *passing* against the old code, which is what established the
/// above.
///
/// It is kept because the property is worth pinning regardless of which scheduler is in place:
/// the hits fall at `k * ts` to solver precision — not to within a step, *on* it — and a future
/// change to the event clamp that stopped landing on block hits would fail here and nowhere else.
/// The period is deliberately not a round multiple of anything the stepper would pick on its own,
/// and `dt_max` is coarse enough that an unclamped stepper would stride past several hits.
#[test]
fn a_blocks_sample_period_is_exact_under_adaptive_stepping() {
    const TS: f64 = 1.7e-5;

    let blocks = vec![
        BlockInstance {
            name: "U".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(1.0)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "COUNT".to_string(),
            kind: BlockKind::DiscreteStateSpace {
                ss: StateSpace::new(
                    vec![vec![1.0]],
                    vec![vec![1.0]],
                    vec![vec![1.0]],
                    vec![vec![0.0]],
                    None,
                )
                .unwrap(),
                sample_time: SampleTimeSpec::Periodic {
                    period: TS,
                    offset: 0.0,
                },
            },
            inputs: vec![Signal::Block("U".to_string())],
            ic: None,
        },
    ];

    let t_final = TS * 12.0;
    // A plain RC and no gates: this test is about the block clock, so nothing here should
    // depend on the switching fixture the rest of this file shares.
    let trace = simulate_transient_with_blocks(
        "V1 a 0 5
R1 a b 1k
C1 b 0 1u",
        Dialect::Ngspice,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &blocks,
        &BTreeMap::new(),
        0.1,
        None,
        t_final,
        TimeStep::Adaptive(AdaptiveConfig {
            dt_init: TS / 3.0,
            dt_min: TS * 1e-6,
            // Deliberately coarse: large enough that a stepper which did not clamp to the next
            // hit would stride straight past several of them.
            dt_max: TS * 0.9,
            reltol: 1e-3,
            abstol: 1e-6,
        }),
    )
    .unwrap();

    let mut hits: Vec<f64> = Vec::new();
    let mut previous = f64::NAN;
    for (t, _, outputs) in &trace {
        if let Some(SignalValue::Scalar(value)) = outputs.get("COUNT") {
            if previous.is_nan() || (value - previous).abs() > 1e-12 {
                hits.push(*t);
                previous = *value;
            }
        }
    }

    // The first hit is the always-due-first convention and lands on whatever the first step was;
    // every one after it must sit on a multiple of TS.
    assert!(
        hits.len() >= 10,
        "expected at least 10 hits in {t_final} s at ts={TS}, got {}: {hits:?}",
        hits.len()
    );
    for (k, hit) in hits.iter().enumerate().skip(1) {
        let ideal = TS * k as f64;
        assert!(
            (hit - ideal).abs() < TS * 1e-6,
            "hit {k} landed at {hit}, not on {ideal} (ts={TS}); all hits: {hits:?}"
        );
    }
}

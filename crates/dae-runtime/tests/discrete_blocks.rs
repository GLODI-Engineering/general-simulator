//! Discrete state-space/transfer-function/PID through the real block-graph evaluation loop --
//! confirms the mandatory `sample_time` zero-order-hold gating (a genuinely new parsing/runtime
//! rule shape -- see `book/dev-guide/src/discrete-time-blocks.md`) actually holds `dt`-driven
//! circuit steps between sample instants, and that `discrete_step`/`DiscretePid::step` are only
//! invoked when due, not just that the underlying math is right (already covered by
//! `continuous-blocks`'s own unit tests).

use std::collections::BTreeMap;

use continuous_blocks::{DiscreteIntegrationMethod, DiscretePid, StateSpace, TransferFunction};
use dae_runtime::{
    simulate_transient_with_blocks, BlockInstance, BlockKind, ConstValue, PidClamp, SampleTimeSpec,
    Signal, SignalValue, TimeStep,
};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

fn run(
    blocks: &[BlockInstance],
    t_final: f64,
    dt: f64,
) -> Vec<(f64, BTreeMap<String, SignalValue>)> {
    let netlist = "V1 a 0 5\nR1 a 0 1k";
    let ideal_switches: BTreeMap<String, IdealSwitch> = BTreeMap::new();
    let diodes: BTreeMap<String, IdealDiode> = BTreeMap::new();
    let gates = BTreeMap::new();
    simulate_transient_with_blocks(
        netlist,
        Dialect::Ngspice,
        &diodes,
        &ideal_switches,
        blocks,
        &gates,
        0.1,
        None,
        t_final,
        TimeStep::Fixed(dt),
    )
    .unwrap()
    .into_iter()
    .map(|(t, _, outputs)| (t, outputs))
    .collect()
}

fn value_at(trace: &[(f64, BTreeMap<String, SignalValue>)], t_target: f64, name: &str) -> f64 {
    trace
        .iter()
        .find(|(t, _)| (*t - t_target).abs() < 1e-9)
        .unwrap_or_else(|| panic!("no row at t={t_target}"))
        .1[name]
        .as_scalar()
        .unwrap()
}

#[test]
fn discretestatespace_only_advances_on_its_own_sample_period_holding_between_hits() {
    // x[i+1] = 0.5*x[i] + 2*u[i], u held at 1.0 throughout, ts=0.1, circuit dt=0.01. This
    // block's own `time_since_sample` starts at `period - offset` = 0.1 (see BlockState's own
    // init, matching kind=cscript's pre-existing "always due on the first evaluate_blocks call"
    // convention) -- so the *first* hit lands on the first circuit step (t=0.01:
    // x=0.5*0+2*1=2), and the ones after it land on the **multiples of the period**: t=0.10
    // (x=0.5*2+2=3) and t=0.20 (x=0.5*3+2=3.5), held flat between hits.
    //
    // Those instants changed in #177, and the previous expectation of 0.11 and 0.21 is worth
    // recording because it was the defect rather than the intent. The scheduler used to reset
    // its accumulator to zero on a hit, which re-anchored the whole schedule to whenever the
    // last hit happened to land, so every subsequent hit inherited the first one's one-step
    // lateness and kept it forever. `offset` is documented as putting the first hit at
    // `t = offset` (see BlockState's init), which only means anything if the schedule is
    // `offset + k*period` in absolute time -- so 0.10 and 0.20 are what this block was always
    // asking for, and 0.11 and 0.21 were the accumulator's reset showing through.
    let blocks = vec![
        BlockInstance {
            name: "U".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(1.0)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "SS".to_string(),
            kind: BlockKind::DiscreteStateSpace {
                ss: StateSpace::new(
                    vec![vec![0.5]],
                    vec![vec![2.0]],
                    vec![vec![1.0]],
                    vec![vec![0.0]],
                    None,
                )
                .unwrap(),
                sample_time: SampleTimeSpec::Periodic {
                    period: 0.1,
                    offset: 0.0,
                },
            },
            inputs: vec![Signal::Block("U".to_string())],
            ic: None,
        },
    ];
    let trace = run(&blocks, 0.25, 0.01);
    assert!((value_at(&trace, 0.01, "SS") - 2.0).abs() < 1e-9); // first hit: 0.5*0+2*1=2
    assert!((value_at(&trace, 0.05, "SS") - 2.0).abs() < 1e-9); // held, not yet due again
    assert!((value_at(&trace, 0.10, "SS") - 3.0).abs() < 1e-9); // due: 0.5*2+2*1=3
    assert!((value_at(&trace, 0.11, "SS") - 3.0).abs() < 1e-9); // held after that hit
    assert!((value_at(&trace, 0.20, "SS") - 3.5).abs() < 1e-9); // due: 0.5*3+2*1=3.5
    assert!((value_at(&trace, 0.21, "SS") - 3.5).abs() < 1e-9); // held after that hit
}

#[test]
fn discretetf_matches_the_equivalent_discretestatespace_realization() {
    // Y(z)/U(z) = 2/(z-0.5) -- the z-domain transfer function whose controllable-canonical-form
    // realization is exactly the state-space system used above, so both must agree step for step.
    let blocks = vec![
        BlockInstance {
            name: "U".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(1.0)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "TF".to_string(),
            kind: BlockKind::DiscreteTransferFunction {
                tf: TransferFunction::new(vec![2.0], vec![1.0, -0.5]).unwrap(),
                sample_time: SampleTimeSpec::Periodic {
                    period: 0.1,
                    offset: 0.0,
                },
            },
            inputs: vec![Signal::Block("U".to_string())],
            ic: None,
        },
    ];
    let trace = run(&blocks, 0.25, 0.01);
    // Hits land on the multiples of the period, as in the state-space test above and for the
    // same reason (#177): 0.01 (first step, by the always-due-first convention), then 0.10 and
    // 0.20. The equivalence with `DiscreteStateSpace` is the point of this test, so these have
    // to be the same instants as that one's.
    assert!((value_at(&trace, 0.01, "TF") - 2.0).abs() < 1e-9);
    assert!((value_at(&trace, 0.10, "TF") - 3.0).abs() < 1e-9);
    assert!((value_at(&trace, 0.11, "TF") - 3.0).abs() < 1e-9); // held after that hit
    assert!((value_at(&trace, 0.20, "TF") - 3.5).abs() < 1e-9);
    assert!((value_at(&trace, 0.21, "TF") - 3.5).abs() < 1e-9); // held after that hit
}

#[test]
fn discretepid_only_advances_on_its_own_sample_period() {
    // Pure integral action (Forward Euler), constant error=2.0, Ki=5, ts=0.1 -- same hand-derived
    // sequence as continuous_blocks::discrete_pid's own unit test, now checked through the real
    // evaluation loop with a much finer circuit dt underneath it.
    let blocks = vec![
        BlockInstance {
            name: "ERR".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(2.0)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "CTRL".to_string(),
            kind: BlockKind::DiscretePid {
                pid: DiscretePid {
                    kp: 0.0,
                    ki: 5.0,
                    kd: 0.0,
                    n: 1.0,
                    period: 0.1,
                    method: DiscreteIntegrationMethod::ForwardEuler,
                },
                clamp: PidClamp::Fixed(-100.0, 100.0),
                sample_time: SampleTimeSpec::Periodic {
                    period: 0.1,
                    offset: 0.0,
                },
            },
            inputs: vec![Signal::Block("ERR".to_string())],
            ic: None,
        },
    ];
    let trace = run(&blocks, 0.35, 0.01);
    // The hits are at 0.01 (always-due-first), then 0.10, 0.20, 0.30 -- the multiples of the
    // period, since #177. Pure integral action with Forward Euler has no feedthrough, so the
    // first hit still puts out 0, and each hit after it adds ki*ts*err = 5*0.1*2 = 1.
    assert_eq!(value_at(&trace, 0.05, "CTRL"), 0.0); // first hit put out 0; held since
    assert!((value_at(&trace, 0.10, "CTRL") - 1.0).abs() < 1e-9);
    assert!((value_at(&trace, 0.20, "CTRL") - 2.0).abs() < 1e-9);
    assert!((value_at(&trace, 0.30, "CTRL") - 3.0).abs() < 1e-9);
}

#[test]
fn discretepid_anti_windup_rejects_a_step_that_would_saturate_further() {
    // Ki large enough that the very first hit would blow straight past a tight clamp -- the
    // committed state must not advance past what the clamp allows, exactly like the continuous
    // Pid's own tentative-step/reject arm.
    let blocks = vec![
        BlockInstance {
            name: "ERR".to_string(),
            kind: BlockKind::Const(ConstValue::Scalar(2.0)),
            inputs: vec![],
            ic: None,
        },
        BlockInstance {
            name: "CTRL".to_string(),
            kind: BlockKind::DiscretePid {
                pid: DiscretePid {
                    kp: 0.0,
                    ki: 5.0,
                    kd: 0.0,
                    n: 1.0,
                    period: 0.1,
                    method: DiscreteIntegrationMethod::BackwardEuler, // feedthrough: reacts on hit 1
                },
                clamp: PidClamp::Fixed(-0.5, 0.5),
                sample_time: SampleTimeSpec::Periodic {
                    period: 0.1,
                    offset: 0.0,
                },
            },
            inputs: vec![Signal::Block("ERR".to_string())],
            ic: None,
        },
    ];
    let trace = run(&blocks, 0.25, 0.01);
    // Unclamped, BackwardEuler's first hit would be 5*0.1*2=1.0 -- clamp holds it to 0.5.
    assert!((value_at(&trace, 0.10, "CTRL") - 0.5).abs() < 1e-9);
    // Error is still positive at the next hit, output already at hi=0.5 -- anti-windup must
    // reject the further step, holding output at exactly 0.5 rather than integrating past it.
    assert!((value_at(&trace, 0.20, "CTRL") - 0.5).abs() < 1e-9);
}

/// A period that is **not** a multiple of the solver step, which is the case the accumulator's
/// reset got wrong and the only case that can tell the two schedulers apart.
///
/// `ts = 0.025` against `dt = 0.01` is 2.5 steps. The hits belong at the multiples of `ts` --
/// 0.025, 0.05, 0.075, 0.1, ... -- and a fixed step cannot land on the odd ones, so each is held
/// to the next step boundary: **0.03, 0.05, 0.08, 0.10, 0.13, 0.15, 0.18, 0.20**. The gaps
/// alternate 0.03 / 0.02 and average exactly 0.025, and the *k*-th hit never drifts more than one
/// step from `k * ts` however long the run goes on.
///
/// Against the accumulate-and-reset this replaced, every gap was `ceil(ts/dt) * dt` = 0.03 — a
/// clock **20% slow, in the same direction, forever**. That is what this test exists to keep out,
/// and it was watched failing against that code rather than assumed to: restoring the reset
/// produces
///
/// ```text
/// expected 9 hits, got 7: [0.01, 0.04, 0.07, 0.0999999, 0.1299999, 0.16, 0.1900000]
/// ```
///
/// Two fewer hits in 0.2 s is the 20% directly. The first instant the two disagree about is
/// **0.03**, where this scheduler fires and the old one is still holding 0.01's value.
#[test]
fn a_period_that_is_not_a_multiple_of_the_step_still_averages_to_the_period() {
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
                // x[i+1] = x[i] + 1, y = x: the output *is* the number of hits so far, so the
                // trace reads back the schedule directly rather than through an integrator whose
                // own arithmetic could hide a missing or doubled hit.
                ss: StateSpace::new(
                    vec![vec![1.0]],
                    vec![vec![1.0]],
                    vec![vec![1.0]],
                    vec![vec![0.0]],
                    None,
                )
                .unwrap(),
                sample_time: SampleTimeSpec::Periodic {
                    period: 0.025,
                    offset: 0.0,
                },
            },
            inputs: vec![Signal::Block("U".to_string())],
            ic: None,
        },
    ];
    let trace = run(&blocks, 0.2, 0.01);

    // Every instant the count changes, which is every hit.
    let mut hits: Vec<f64> = Vec::new();
    let mut previous = f64::NAN;
    for (t, signals) in &trace {
        if let Some(SignalValue::Scalar(value)) = signals.get("COUNT") {
            if previous.is_nan() || (value - previous).abs() > 1e-12 {
                hits.push(*t);
                previous = *value;
            }
        }
    }

    let expected = [0.01, 0.03, 0.05, 0.08, 0.10, 0.13, 0.15, 0.18, 0.20];
    assert_eq!(
        hits.len(),
        expected.len(),
        "expected {} hits, got {}: {hits:?}",
        expected.len(),
        hits.len()
    );
    for (got, want) in hits.iter().zip(expected.iter()) {
        assert!(
            (got - want).abs() < 1e-9,
            "hit instants differ: got {hits:?}, want {expected:?}"
        );
    }

    // The property the instants are there to protect: the k-th hit after the first stays within
    // one step of k * ts, so the error never accumulates. Stated separately because the list
    // above would also be satisfied by a schedule that happened to match for 0.2 s and then
    // drifted.
    for (k, hit) in hits.iter().enumerate().skip(1) {
        let ideal = 0.025 * k as f64;
        assert!(
            (hit - ideal).abs() <= 0.01 + 1e-9,
            "hit {k} at {hit} is more than one step from {ideal}"
        );
    }
}

/// A period **shorter** than the solver step: the block asks to run faster than the simulation
/// advances, and the most that can be done is to run it on every step.
///
/// What this checks is the visible behaviour: exactly one hit per step, arriving one at a time
/// rather than in bursts.
///
/// It does **not** catch the banked-remainder defect, and that was established by mutation rather
/// than assumed — removing the carry's upper clamp leaves this test passing, because at a fixed
/// step the block fires once per step either way and the debt never shows in the trace. The
/// invariant is tested directly instead, in `block_graph::sample_clock_tests::
/// the_sample_carry_never_exceeds_one_period`, which is where the clamp's own failure is visible.
/// Kept separately because this is the end-to-end shape a user would notice and that one is the
/// reason it holds.
#[test]
fn a_period_shorter_than_the_step_runs_every_step_without_banking_a_debt() {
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
                // One tenth of the step below.
                sample_time: SampleTimeSpec::Periodic {
                    period: 0.001,
                    offset: 0.0,
                },
            },
            inputs: vec![Signal::Block("U".to_string())],
            ic: None,
        },
    ];

    let dt = 0.01;
    let steps = 20;
    let trace = run(&blocks, dt * steps as f64, dt);

    // One hit per step, never more: the count after n steps is exactly n.
    let final_count = trace
        .last()
        .and_then(|(_, signals)| match signals.get("COUNT") {
            Some(SignalValue::Scalar(value)) => Some(*value),
            _ => None,
        })
        .expect("COUNT is in the trace");
    assert!(
        (final_count - steps as f64).abs() < 1e-9,
        "expected exactly one hit per step ({steps}), got {final_count} -- a banked remainder \
         would show up here as a count above the step number"
    );

    // And it advances on every step rather than in bursts: strictly +1 each time.
    let mut previous = 0.0;
    for (t, signals) in &trace {
        if let Some(SignalValue::Scalar(value)) = signals.get("COUNT") {
            assert!(
                (value - previous - 1.0).abs() < 1e-9,
                "at t={t} the count jumped from {previous} to {value}, which is a burst of \
                 catch-up hits rather than one hit per step"
            );
            previous = *value;
        }
    }
}

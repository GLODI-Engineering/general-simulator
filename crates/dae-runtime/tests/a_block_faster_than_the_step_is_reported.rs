//! A block whose sample period is below the solver's step is reported, once (#183).
//!
//! Since #182 a fixed step honours a block's period in the long run whenever `ts >= dt`. What it
//! cannot honour is `ts < dt`: the block asks to run faster than the simulation advances, and the
//! most that can happen is one run per step. A 1 us loop under a 10 us step runs ten times slow,
//! and before this nothing said so.
//!
//! The report travels on the channel a block's own reports already use -- the `on_report`
//! argument of `run_transient` (#65) -- so no entry point changed
//! shape to carry it. What is pinned here is the runtime's half: that the report exists, that it
//! names the block, that it is made once per block rather than once per step, that the run still
//! completes, and that under adaptive stepping it follows the step that was actually taken
//! rather than one predicted from `dt_init` or `dt_max`. The CLI's half -- the L4 record and the
//! stderr line -- is pinned in `general-simulator-cli/tests/sample_period_below_step_cli.rs`.

use std::collections::BTreeMap;

use continuous_blocks::TransferFunction;
use dae_runtime::{
    run_transient, AdaptiveConfig, BlockInstance, BlockKind, BlockReport, ConstValue,
    SampleTimeSpec, Signal, TimeStep, TransientCallbacks, TransientRun,
};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

/// The code the report carries as its `name`, and the L4 record's `code`. Spelled out rather
/// than imported so this test reads the same before and after the constant existed.
const CODE: &str = "sample-period-below-step";

/// A unit-gain first-order discrete filter clocked at `ts`, fed a constant.
fn filter(name: &str, ts: f64) -> BlockInstance {
    BlockInstance {
        name: name.to_string(),
        kind: BlockKind::DiscreteTransferFunction {
            tf: TransferFunction::new(vec![0.5], vec![1.0, -0.5]).unwrap(),
            sample_time: SampleTimeSpec::Periodic {
                period: ts,
                offset: 0.0,
            },
        },
        inputs: vec![Signal::Block("U".to_string())],
        ic: None,
    }
}

fn source() -> BlockInstance {
    BlockInstance {
        name: "U".to_string(),
        kind: BlockKind::Const(ConstValue::Scalar(1.0)),
        inputs: vec![],
        ic: None,
    }
}

/// Runs `blocks` to `t_final` and returns every report the run made, with the number of
/// accepted steps -- so a test can tell "reported once" from "reported once per step".
fn run(blocks: &[BlockInstance], t_final: f64, step: TimeStep) -> (Vec<BlockReport>, usize) {
    let diodes: BTreeMap<String, IdealDiode> = BTreeMap::new();
    let switches: BTreeMap<String, IdealSwitch> = BTreeMap::new();
    let mut reports = Vec::new();
    let mut steps = 0usize;
    run_transient(
        TransientRun::new("V1 a 0 5\nR1 a 0 1k", Dialect::Ngspice, t_final, step)
            .with_devices(&diodes, &switches)
            .with_blocks(blocks, &BTreeMap::new())
            .shared_r_on(0.1)
            .max_adaptive_steps(1_000_000),
        TransientCallbacks {
            on_report: |report| reports.push(report),
            on_step: |_, _, _| {
                steps += 1;
                Ok(())
            },
        },
    )
    .expect("a block clocked faster than the step is not a reason to refuse the run");
    (reports, steps)
}

fn below_step(reports: &[BlockReport]) -> Vec<&BlockReport> {
    reports.iter().filter(|r| r.name == CODE).collect()
}

#[test]
fn a_block_at_a_tenth_of_the_fixed_step_is_reported_once_naming_both_numbers() {
    let dt = 1e-5;
    let (reports, steps) = run(&[source(), filter("CTRL", 1e-6)], 1e-4, TimeStep::Fixed(dt));

    assert_eq!(steps, 10, "the run completes every step it was asked for");
    let found = below_step(&reports);
    assert_eq!(
        found.len(),
        1,
        "one report for the block, not one per step and not none: {reports:#?}"
    );
    let report = found[0];
    assert_eq!(report.block, "CTRL");
    // GSIM_WARNING: the run is usable, and a decision was made for the user.
    assert_eq!(report.severity, 1);
    // The sentence names the block and both numbers, so a person reading the log alone can act.
    for needle in ["CTRL", "1 us", "10 us", "10x slower"] {
        assert!(
            report.message.contains(needle),
            "the message should contain {needle:?}: {}",
            report.message
        );
    }
}

#[test]
fn every_offending_block_is_reported_and_an_honoured_one_is_not() {
    let dt = 1e-5;
    let (reports, _) = run(
        &[
            source(),
            filter("FAST", 1e-6),
            filter("FASTER", 1e-7),
            // Exactly the step, and two and a half steps: both honoured since #182, and a
            // report for either would be a false alarm on a correct deck.
            filter("EXACT", dt),
            filter("SLOW", 2.5 * dt),
        ],
        1e-4,
        TimeStep::Fixed(dt),
    );
    let mut named: Vec<&str> = below_step(&reports)
        .iter()
        .map(|r| r.block.as_str())
        .collect();
    named.sort_unstable();
    assert_eq!(named, ["FAST", "FASTER"], "{reports:#?}");
}

#[test]
fn under_adaptive_stepping_it_follows_the_step_taken_not_dt_max() {
    // `dt_max` and `dt_init` are both ten times the block's period, so a check predicted from
    // either would report. The adaptive loop clamps every step to the block's next hit, so the
    // block is in fact honoured on every step and nothing must be said.
    let ts = 1e-6;
    let (reports, steps) = run(
        &[source(), filter("CTRL", ts)],
        2e-5,
        TimeStep::Adaptive(AdaptiveConfig {
            dt_init: 10.0 * ts,
            dt_min: 1e-12,
            dt_max: 10.0 * ts,
            reltol: 1e-3,
            abstol: 1e-6,
        }),
    );
    // The premise: the loop really did step on the block's own clock rather than at `dt_max`.
    assert!(steps >= 20, "{steps} steps for 20 periods");
    assert!(below_step(&reports).is_empty(), "{reports:#?}");
}

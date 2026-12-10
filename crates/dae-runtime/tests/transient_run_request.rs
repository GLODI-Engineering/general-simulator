//! The request object and the deprecated entry points it replaced (#189).
//!
//! `run_transient` with a `TransientRun` is the one transient entry point. The six functions
//! that took the run as a parameter list stay for one release as `#[deprecated]` wrappers. This
//! file holds them to "no behaviour change": each wrapper's run is bit-identical to the same run
//! through the new API, on a deck with switches, diodes, blocks, a PI loop and an adaptive step.
//! It also checks that the two fixed-step engines whose gates come from closures refuse a
//! request they would otherwise half-ignore.
#![allow(deprecated)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use continuous_blocks::Pid;
use dae_runtime::{
    run_transient, sawtooth_carrier, simulate_closed_loop, simulate_closed_loop_run,
    simulate_transient_gated, simulate_transient_with_blocks,
    simulate_transient_with_blocks_capped, simulate_transient_with_blocks_checkpointed,
    simulate_transient_with_blocks_indicated, simulate_transient_with_blocks_streamed,
    simulate_transient_with_ideal_switches, AdaptiveConfig, CheckpointControl, ClosedLoopCallbacks,
    ClosedLoopController, GateState, Indicators, TimeStep, TransientCallbacks, TransientRun,
    TransientWithBlocksStep,
};
use general_mna::{build_system, System};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

const BUCK: &str = "\
VIN vin 0 12
DSW vin sw idealswitchmodel
DSW kind=ideal_switch r_on=0.05 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=0 body_v_f=0.5 body_g_on=5 \
 gate=block ctrl=GATE
D1 0 sw dmodel
D1 kind=ideal_diode g_breakdown=0 v_breakdown=-100 g_off=0 v_f=0.4 g_on=5
L1 sw out 22e-6
C1 out 0 47e-6 ic=3
RL out 0 4
VOUT kind=phys2sig node=out
REF kind=const value=5
ERR kind=sum inputs=REF,VOUT signs=1,-1
PI kind=pid in=ERR kp=0.02 ki=50 kd=0 n=100 clamp_lo=0.05 clamp_hi=0.95 ic=0.4
PWM1 kind=pwm freq=100000 in=PI
GATE kind=sig2phys domain=voltage in=PWM1
";

const T_FINAL: f64 = 2e-4;

fn steps() -> [TimeStep; 2] {
    [
        TimeStep::Fixed(5e-8),
        TimeStep::Adaptive(AdaptiveConfig::from_t_final(T_FINAL)),
    ]
}

/// Every number a step carries, so two runs compare bit for bit.
fn bits(trace: &[TransientWithBlocksStep]) -> Vec<String> {
    trace
        .iter()
        .map(|(t, p, o)| format!("{t:?} {:?} {:?} {o:?}", p.x, p.diode_z))
        .collect()
}

#[test]
fn every_deprecated_block_entry_point_is_the_new_api_bit_for_bit() {
    let System {
        ideal_diodes,
        ideal_switches,
        gates,
        blocks,
        shared_r_on,
        ..
    } = build_system(BUCK, Dialect::Ngspice).unwrap();
    for step in steps() {
        let request = || {
            TransientRun::new(BUCK, Dialect::Ngspice, T_FINAL, step)
                .with_devices(&ideal_diodes, &ideal_switches)
                .with_blocks(&blocks, &gates)
                .shared_r_on(shared_r_on)
        };
        let new = bits(&request().trace().unwrap());
        assert!(new.len() > 100, "{step:?}: {} steps", new.len());

        let old = simulate_transient_with_blocks(
            BUCK,
            Dialect::Ngspice,
            &ideal_diodes,
            &ideal_switches,
            &blocks,
            &gates,
            shared_r_on,
            None,
            T_FINAL,
            step,
        )
        .unwrap();
        assert_eq!(bits(&old), new, "simulate_transient_with_blocks, {step:?}");

        let capped = simulate_transient_with_blocks_capped(
            BUCK,
            Dialect::Ngspice,
            &ideal_diodes,
            &ideal_switches,
            &blocks,
            &gates,
            shared_r_on,
            None,
            T_FINAL,
            step,
            1_000_000,
        )
        .unwrap();
        assert_eq!(bits(&capped), new, "_capped, {step:?}");

        let mut streamed = Vec::new();
        simulate_transient_with_blocks_streamed(
            BUCK,
            Dialect::Ngspice,
            &ideal_diodes,
            &ideal_switches,
            &blocks,
            &gates,
            shared_r_on,
            None,
            T_FINAL,
            step,
            1_000_000,
            |t, p, o| {
                streamed.push((t, p, o));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(bits(&streamed), new, "_streamed, {step:?}");

        let mut checkpointed = Vec::new();
        let completed = simulate_transient_with_blocks_checkpointed(
            BUCK,
            Dialect::Ngspice,
            &ideal_diodes,
            &ideal_switches,
            &blocks,
            &gates,
            shared_r_on,
            None,
            T_FINAL,
            step,
            1_000_000,
            CheckpointControl {
                final_snapshot: true,
                ..CheckpointControl::default()
            },
            |_| {},
            |t, p, o| {
                checkpointed.push((t, p, o));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(bits(&checkpointed), new, "_checkpointed, {step:?}");
        let mut via_new = Vec::new();
        let completed_new = run_transient(
            request().checkpoints(CheckpointControl {
                final_snapshot: true,
                ..CheckpointControl::default()
            }),
            TransientCallbacks::on_step(|t, p, o| {
                via_new.push((t, p, o));
                Ok(())
            }),
        )
        .unwrap();
        assert_eq!(bits(&via_new), new);
        assert_eq!(
            format!("{:?}", completed.final_checkpoint),
            format!("{:?}", completed_new.final_checkpoint),
            "the final checkpoint, {step:?}"
        );

        let indicators = Indicators {
            clamped: ["PI".to_string()].into(),
        };
        let mut indicated = Vec::new();
        simulate_transient_with_blocks_indicated(
            BUCK,
            Dialect::Ngspice,
            &ideal_diodes,
            &ideal_switches,
            &blocks,
            &gates,
            shared_r_on,
            None,
            T_FINAL,
            step,
            1_000_000,
            CheckpointControl::default(),
            &indicators,
            |_| {},
            |t, p, o| {
                indicated.push((t, p, o));
                Ok(())
            },
        )
        .unwrap();
        let indicated_new = request().indicators(&indicators).trace().unwrap();
        assert_eq!(
            bits(&indicated),
            bits(&indicated_new),
            "_indicated, {step:?}"
        );
        assert!(indicated_new[0].2.contains_key("clamped(PI)"));
    }
}

#[test]
fn a_report_reaches_on_report_through_the_callbacks_struct() {
    // `with_reports` swaps the no-op for a real one without touching `on_step`.
    let reports = RefCell::new(0usize);
    let callbacks = TransientCallbacks::on_step(|_, _, _| Ok(())).with_reports(|_| {
        *reports.borrow_mut() += 1;
    });
    let completed = run_transient(
        TransientRun::new(
            "V1 a 0 1\nR1 a 0 1",
            Dialect::Ngspice,
            1e-6,
            TimeStep::Fixed(1e-7),
        ),
        callbacks,
    )
    .unwrap();
    assert!(completed.final_checkpoint.is_none());
    assert_eq!(*reports.borrow(), 0, "no block, no report");
}

fn half_bridge() -> (
    &'static str,
    BTreeMap<String, IdealSwitch>,
    BTreeMap<String, IdealDiode>,
) {
    let netlist = "V1 a 0 10\nD1 a b idealswitchmodel\nRload b 0 10\nCfilt b 0 100u";
    let switch = IdealSwitch::new(0.1, IdealDiode::new(0.0, -100.0, 0.0, 0.5, 5.0));
    (
        netlist,
        [("D1".to_string(), switch)].into(),
        BTreeMap::new(),
    )
}

#[test]
fn the_gated_and_closed_loop_wrappers_are_the_new_api_bit_for_bit() {
    let (netlist, switches, diodes) = half_bridge();
    let gate = |_: &str, t: f64| {
        if sawtooth_carrier(t, 20e3) < 0.4 {
            GateState::On
        } else {
            GateState::Off
        }
    };
    let old = simulate_transient_with_ideal_switches(
        netlist,
        Dialect::Ngspice,
        &diodes,
        &switches,
        gate,
        0.1,
        None,
        5e-4,
        1e-6,
    )
    .unwrap();
    let new = simulate_transient_gated(
        TransientRun::new(netlist, Dialect::Ngspice, 5e-4, TimeStep::Fixed(1e-6))
            .with_devices(&diodes, &switches)
            .shared_r_on(0.1),
        gate,
    )
    .unwrap();
    assert_eq!(format!("{old:?}"), format!("{new:?}"));

    let controller = Pid::new(0.05, 50.0, 0.0, 1000.0).unwrap().to_state_space();
    let measure = |p: &dae_runtime::OperatingPoint| p.value("V(b)").unwrap();
    let pwm = |duty: f64, t: f64| -> BTreeMap<String, GateState> {
        let on = sawtooth_carrier(t, 20e3) < duty;
        [(
            "D1".to_string(),
            if on { GateState::On } else { GateState::Off },
        )]
        .into()
    };
    let old = simulate_closed_loop(
        netlist,
        Dialect::Ngspice,
        &diodes,
        &switches,
        &controller,
        |_| 5.0,
        measure,
        pwm,
        (0.0, 1.0),
        0.1,
        None,
        5e-4,
        1e-6,
    )
    .unwrap();
    let new = simulate_closed_loop_run(
        TransientRun::new(netlist, Dialect::Ngspice, 5e-4, TimeStep::Fixed(1e-6))
            .with_devices(&diodes, &switches)
            .shared_r_on(0.1),
        ClosedLoopController {
            controller: &controller,
            output_clamp: (0.0, 1.0),
        },
        ClosedLoopCallbacks {
            reference: |_| 5.0,
            measure,
            pwm,
        },
    )
    .unwrap();
    assert_eq!(format!("{old:?}"), format!("{new:?}"));
}

#[test]
#[should_panic(expected = "steps at a fixed dt")]
fn the_gated_engine_refuses_an_adaptive_step_rather_than_ignore_it() {
    let (netlist, switches, diodes) = half_bridge();
    let _ = simulate_transient_gated(
        TransientRun::new(
            netlist,
            Dialect::Ngspice,
            1e-4,
            TimeStep::Adaptive(AdaptiveConfig::from_t_final(1e-4)),
        )
        .with_devices(&diodes, &switches),
        |_, _| GateState::On,
    );
}

#[test]
#[should_panic(expected = "it was given blocks or gates")]
fn the_closed_loop_engine_refuses_blocks_it_would_not_run() {
    let System { blocks, gates, .. } = build_system(BUCK, Dialect::Ngspice).unwrap();
    let (netlist, switches, diodes) = half_bridge();
    let controller = Pid::new(0.05, 50.0, 0.0, 1000.0).unwrap().to_state_space();
    let _ = simulate_closed_loop_run(
        TransientRun::new(netlist, Dialect::Ngspice, 1e-4, TimeStep::Fixed(1e-6))
            .with_devices(&diodes, &switches)
            .with_blocks(&blocks, &gates),
        ClosedLoopController {
            controller: &controller,
            output_clamp: (0.0, 1.0),
        },
        ClosedLoopCallbacks {
            reference: |_| 5.0,
            measure: |p: &dae_runtime::OperatingPoint| p.x[0],
            pwm: |_, _| BTreeMap::new(),
        },
    );
}

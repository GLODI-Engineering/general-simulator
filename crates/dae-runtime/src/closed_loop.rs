//! Wires a `continuous_blocks::StateSpace` controller (typically a compiled [`Pid`
//! ](continuous_blocks::Pid)) into a closed loop around a circuit's ideal switch(s), replacing
//! Xyce/SPICE's `tanh`-smoothed comparator workaround (documented in an internal gotcha note
//! on Xyce PID-timestep collapse needing a smoothed comparator)
//! with an ordinary PWM comparator — no smoothing hack needed, since gate switching is just
//! another LCP-resolved mode here, not a Newton-Raphson convergence hazard. See
//! `docs/architecture.md`.
//!
//! This is deliberately a **sampled-data co-simulation**, not a fully implicit unified system:
//! the controller reads the circuit's measured output from the *previous* timestep, steps its
//! own dynamics forward with its own RK4 integrator, and the result (compared against a PWM
//! carrier) decides this step's gate states before the circuit step is solved. This is not a
//! shortcut — it is literally how a real digital PID+PWM controller in an actual converter
//! works: it samples state, computes, and updates PWM at discrete instants. Fully folding a
//! controller's `(A, K, B)` into the circuit's own global descriptor system (implicit,
//! zero-sample-delay coupling) remains a possible future refinement, not a correctness gap in
//! what's implemented here.

use std::collections::BTreeMap;

use continuous_blocks::StateSpace;
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

use crate::linsolve::SystemCaches;
use crate::step_context::{StepContext, NO_BLOCK_OUTPUTS};

use crate::{
    classify_segments, step_with_fallback, DaeError, GateState, OperatingPoint, Segment, TimeStep,
    TransientRun,
};

/// A free-running sawtooth PWM carrier in `[0, 1)` at frequency `freq_hz`. Compare a duty
/// command (also `[0, 1]`) against this to decide gate state: on while the carrier is below
/// the duty command, off otherwise (a standard trailing-edge PWM comparator).
pub fn sawtooth_carrier(t: f64, freq_hz: f64) -> f64 {
    let phase = t * freq_hz;
    phase - phase.floor()
}

/// Runs a closed-loop transient: at each timestep, `measure` reads a scalar from the
/// *previous* step's [`OperatingPoint`] (e.g. an output node voltage), `controller` (its own
/// state carried forward internally) is stepped with `reference(t) - measured` as its input
/// via RK4, and `pwm(controller_output, t)` decides every ideal switch's gate state for this step
/// from that controller output. Everything else matches
/// [`crate::simulate_transient_gated`] (system rebuilt per step, trapezoidal with
/// backward-Euler fallback on any diode-segment or gate-state change).
///
/// `reference` is a function of time rather than a fixed value so a reference-step robustness
/// test (settle at one setpoint, then step to another mid-run) is just `move |t| if t < t_step
/// { v1 } else { v2 }` — no separate code path needed. Pass `move |_| v` for a fixed setpoint.
///
/// `output_clamp = (lo, hi)` is the controller output's valid (unsaturated) range — typically
/// `(0.0, 1.0)` for a duty command. **Two-sided conditional-integration anti-windup** is
/// applied against it: if a tentative controller step would push the output further past
/// `lo` or `hi` while the current error is still driving it that direction, the controller's
/// internal state is *not* advanced that step (frozen at its previous value) rather than
/// integrating further into a saturation it may struggle to recover from. This directly
/// addresses a documented real failure mode this project validated against: an internal
/// Xyce/ngspice closed-loop boost-PI benchmark (its own gotcha note on nonlinear
/// integrator-windup failure) used *one-sided*
/// anti-windup and, per that benchmark's own conclusion, never actually achieved working
/// closed-loop regulation — the integrator wound down past the point of recovery during
/// startup overshoot, the PWM output floored at zero, and the converter stopped switching for
/// the rest of the run, with the misleadingly-plausible final voltage reading being nothing
/// more than the output capacitor passively discharging through the load. Symmetric
/// (two-sided) anti-windup is the standard, well-known fix for exactly this failure mode.
///
/// Returns, per step: `(t, OperatingPoint, controller_output)`.
///
/// The run is a [`TransientRun`] (#189), shared with [`crate::run_transient`]; the controller
/// and its clamp are a [`ClosedLoopController`], and `reference`, `measure` and `pwm` are
/// [`ClosedLoopCallbacks`].
///
/// # Panics
///
/// If `run.step` is not [`TimeStep::Fixed`], or `run` names blocks, gates, checkpoints or
/// indicators; see [`crate::simulate_transient_gated`].
pub fn simulate_closed_loop_run<Ref, Meas, Pwm>(
    run: TransientRun<'_>,
    controller: ClosedLoopController<'_>,
    callbacks: ClosedLoopCallbacks<Ref, Meas, Pwm>,
) -> Result<Vec<(f64, OperatingPoint, f64)>, DaeError>
where
    Ref: Fn(f64) -> f64,
    Meas: Fn(&OperatingPoint) -> f64,
    Pwm: Fn(f64, f64) -> BTreeMap<String, GateState>,
{
    let dt = crate::fixed_step_only(&run, "simulate_closed_loop_run");
    let TransientRun {
        source,
        dialect,
        diodes,
        ideal_switches,
        shared_r_on,
        x_initial,
        t_final,
        ..
    } = run;
    let ClosedLoopController {
        controller,
        output_clamp,
    } = controller;
    let ClosedLoopCallbacks {
        reference,
        measure,
        pwm,
    } = callbacks;
    let statements =
        general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;

    // A zero initial gate assignment (no measurement exists yet) just to learn `order` for the
    // default x_initial and to get a first OperatingPoint to seed `measure`/the loop with.
    let initial_states: BTreeMap<String, (IdealSwitch, GateState)> = ideal_switches
        .iter()
        .map(|(name, m)| (name.clone(), (*m, GateState::Off)))
        .collect();
    let (system0, all_diodes0) = crate::build_with_ideal_switches(
        &statements,
        dialect,
        diodes,
        &initial_states,
        shared_r_on,
    )?;
    // `system0`'s own caches, for the priming step only. The loop below builds its own systems,
    // and each one gets its own caches in the same slot (#190).
    let mut caches0 = SystemCaches::for_system(&system0);
    let mut x_prev = crate::resolve_initial_state(&system0, &all_diodes0, x_initial)?;
    let (mut point_prev, _) = step_with_fallback(
        &mut StepContext::without_history(
            &system0,
            &statements,
            &all_diodes0,
            &x_prev,
            &mut caches0,
        ),
        dt,
        true,
        0.0,
    )?;
    let mut x_prev_prev: Option<Vec<f64>> =
        Some(std::mem::replace(&mut x_prev, point_prev.x.clone()));
    let mut x_prev3: Option<Vec<f64>> = None;

    let mut controller_x = vec![0.0; controller.states()];
    let mut prev_diode_raw_ioff: BTreeMap<String, f64> = BTreeMap::new();
    let mut prev_segments: Option<Vec<Segment>> = None;
    let mut prev_gate_states: Option<BTreeMap<String, GateState>> = None;
    let mut ringing_cooldown: u32 = 0;
    // The assembled system and its caches, kept across steps and replaced together (#190).
    //
    // `SystemCaches` must not outlive the system it was made for: `EvaluationCache` validates
    // against the symbols it was told to watch, so a system whose `A` reads a symbol outside
    // that list would get the previous system's conductances back with nothing erroring. Until
    // #190 this loop built one `caches` for `system0` and handed it to a system rebuilt every
    // step. That was benign only by coincidence: a gated-off switch's `{name}_G` is present
    // when it is off and absent when it is on, so the gate edge happened to invalidate the
    // entry. Holding the system and its caches in one slot, as
    // `simulate_transient_with_ideal_switches` and the block-graph loop do, makes replacing one
    // replace the other. And between gate edges the build is not repeated, since its only
    // time-varying input is the gate states (#176).
    let mut built: Option<(
        general_mna::MnaSystem,
        BTreeMap<String, crate::IdealDiode>,
        SystemCaches,
    )> = None;

    let steps = (t_final / dt).round() as usize;
    let mut trace = Vec::with_capacity(steps);
    let mut t = 0.0;
    for step_index in 0..steps {
        t += dt;

        let measured = measure(&point_prev);
        let error = [reference(t) - measured];

        let (lo, hi) = output_clamp;
        let tentative_x = controller.rk4_step(&controller_x, &error, dt);
        let tentative_output = controller.output(&tentative_x, &error)[0];
        let saturating_further = (tentative_output >= hi && error[0] > 0.0)
            || (tentative_output <= lo && error[0] < 0.0);
        let controller_output = if saturating_further {
            // Freeze: don't advance the controller's state further into a saturation the
            // current error is still driving it toward (two-sided conditional-integration
            // anti-windup -- see this function's doc comment for why one-sided isn't enough).
            controller.output(&controller_x, &error)[0].clamp(lo, hi)
        } else {
            controller_x = tentative_x;
            tentative_output
        };

        let gate_states = pwm(controller_output, t);
        let states: BTreeMap<String, (IdealSwitch, GateState)> = ideal_switches
            .iter()
            .map(|(name, m)| {
                (
                    name.clone(),
                    (*m, *gate_states.get(name).unwrap_or(&GateState::Off)),
                )
            })
            .collect();
        // A genuine mid-run transition: on the very first step there is no previous gate
        // state to have changed from, and `step_index == 0` already forces that step.
        let gate_changed = prev_gate_states
            .as_ref()
            .is_some_and(|previous| previous != &gate_states);
        let fresh_reason = step_index == 0 || gate_changed;
        let forced = fresh_reason || ringing_cooldown > 0;

        if built.is_none() || gate_changed {
            let (fresh_system, fresh_all_diodes) = crate::build_with_ideal_switches(
                &statements,
                dialect,
                diodes,
                &states,
                shared_r_on,
            )
            .map_err(|error| error.at_step(crate::SolveLocation::at(step_index, t)))?;
            let fresh_caches = SystemCaches::for_system(&fresh_system);
            built = Some((fresh_system, fresh_all_diodes, fresh_caches));
        }
        let (system, all_diodes, caches) = built
            .as_mut()
            .expect("built on the first step and on a gate change");
        let system = &*system;
        let all_diodes = &*all_diodes;

        // Checked, not trusted, as in `simulate_transient_with_ideal_switches`: in a debug build
        // the system is rebuilt and compared, so an input that varies without moving a gate is
        // caught here rather than in somebody's results.
        debug_assert!(
            {
                let (fresh, fresh_diodes) = crate::build_with_ideal_switches(
                    &statements,
                    dialect,
                    diodes,
                    &states,
                    shared_r_on,
                )
                .expect("the same build that succeeded above");
                &fresh == system && &fresh_diodes == all_diodes
            },
            "the cached MNA system differs from a freshly built one at t = {t}: something \
             other than the gate states feeds the build"
        );

        let (point, used_backward_euler) = step_with_fallback(
            &mut StepContext {
                step: Some(step_index),
                system,
                statements: &statements,
                diodes: all_diodes,
                x_prev: &x_prev,
                x_prev_prev: x_prev_prev.as_deref(),
                x_prev3: x_prev3.as_deref(),
                prev_diode_raw_ioff: &prev_diode_raw_ioff,
                prev_segments: &prev_segments,
                extra_values: &NO_BLOCK_OUTPUTS,
                extra_values_prev: &NO_BLOCK_OUTPUTS,
                gates: &gate_states,
                caches,
            },
            dt,
            forced,
            t,
        )?;
        ringing_cooldown =
            crate::next_ringing_cooldown(ringing_cooldown, used_backward_euler, fresh_reason);

        prev_segments = Some(classify_segments(&point));
        prev_gate_states = Some(gate_states);
        prev_diode_raw_ioff = point
            .diode_names
            .iter()
            .cloned()
            .zip(point.diode_raw_ioff.iter().copied())
            .collect();
        x_prev3 = x_prev_prev.replace(std::mem::replace(&mut x_prev, point.x.clone()));
        point_prev = point.clone();
        trace.push((t, point, controller_output));
    }
    Ok(trace)
}

/// The controller a closed loop runs, and the range its output is clamped to. See
/// [`simulate_closed_loop_run`].
#[derive(Clone, Copy)]
pub struct ClosedLoopController<'a> {
    pub controller: &'a StateSpace,
    /// `(lo, hi)`: the controller output's unsaturated range, against which two-sided
    /// conditional-integration anti-windup is applied.
    pub output_clamp: (f64, f64),
}

/// What a closed loop calls each step. See [`simulate_closed_loop_run`].
pub struct ClosedLoopCallbacks<Ref, Meas, Pwm> {
    /// The setpoint at time `t`.
    pub reference: Ref,
    /// The measured value, read from the previous step's operating point.
    pub measure: Meas,
    /// Every switch's gate state for this step, from the controller output and `t`.
    pub pwm: Pwm,
}

/// [`simulate_closed_loop_run`] with the run as a parameter list.
#[deprecated(
    since = "0.18.0",
    note = "use `simulate_closed_loop_run(TransientRun, ClosedLoopController, \
            ClosedLoopCallbacks)` (#189)"
)]
#[allow(clippy::too_many_arguments)]
pub fn simulate_closed_loop(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, IdealSwitch>,
    controller: &StateSpace,
    reference: impl Fn(f64) -> f64,
    measure: impl Fn(&OperatingPoint) -> f64,
    pwm: impl Fn(f64, f64) -> BTreeMap<String, GateState>,
    output_clamp: (f64, f64),
    shared_r_on: f64,
    x_initial: Option<&[f64]>,
    t_final: f64,
    dt: f64,
) -> Result<Vec<(f64, OperatingPoint, f64)>, DaeError> {
    simulate_closed_loop_run(
        TransientRun::new(source, dialect, t_final, TimeStep::Fixed(dt))
            .with_devices(diodes, ideal_switches)
            .shared_r_on(shared_r_on)
            .x_initial(x_initial),
        ClosedLoopController {
            controller,
            output_clamp,
        },
        ClosedLoopCallbacks {
            reference,
            measure,
            pwm,
        },
    )
}

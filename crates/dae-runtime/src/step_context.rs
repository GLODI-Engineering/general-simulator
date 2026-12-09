//! What one solved timestep reads about the run it belongs to: the build it is solved against,
//! the steps behind it, and the work kept across steps.
//!
//! All of it used to travel as a parameter list — `fold_and_solve` took eight arguments,
//! [`crate::step_with_fallback`] fourteen and [`crate::step_control::lte_attempt`] fifteen, each
//! with its own `#[allow(clippy::too_many_arguments)]` and each call site repeating the same
//! eleven expressions in the same order. The arguments were never independent of one another:
//!
//! - `system`, `statements` and `diodes` are three views of **one** assembled build, and a
//!   caller that paired one build's `system` with another build's `diodes` would get plausible
//!   numbers for a circuit nobody drew rather than an error;
//! - `x_prev`, `x_prev_prev` and `x_prev3` are one history, newest first;
//! - `extra_values` and `extra_values_prev` are the same block-output map one step apart.
//!
//! So the step's context is one value. A new piece of per-run state is then a field here rather
//! than an argument threaded through every signature in `lib.rs`, `step_control.rs`,
//! `block_graph.rs` and `closed_loop.rs` — #178's factorisation cache touched ten call sites to
//! add one parameter, which is what this exists to stop happening again (#180).
//!
//! What stays an argument is what varies *within* a step rather than describing it: the `dt`
//! being tried (the adaptive loop tries several against one context), the integration
//! [`crate::Scheme`], the time the step lands on, and whether the caller already knows the step
//! must be backward Euler.

use std::collections::BTreeMap;

use general_mna::MnaSystem;
use general_spice_core::ast::Statement;
use pwl_devices::IdealDiode;

use crate::linsolve::SystemCaches;
use crate::solve_location::SwitchConfiguration;
use crate::{GateState, Segment};

/// The block outputs a run with no block graph has: none. Such a step substitutes nothing
/// beyond the netlist's own sources.
pub(crate) static NO_BLOCK_OUTPUTS: BTreeMap<String, f64> = BTreeMap::new();

/// The diode currents a step with nothing before it inherits: none, so no trapezoidal history
/// term is added for any device.
static NO_DIODE_HISTORY: BTreeMap<String, f64> = BTreeMap::new();

/// The segments a step with nothing before it compares against. `None`, not an empty `Vec`:
/// "no previous classification exists" is what the first step's segment check reads.
static NO_SEGMENTS: Option<Vec<Segment>> = None;

/// The gate commands a run with no ideal switch in it has: none. Every piecewise-linear device
/// such a step holds is an ordinary diode, whose state no gate decides.
pub(crate) static NO_GATES: BTreeMap<String, GateState> = BTreeMap::new();

/// One step's context — see this module's own doc comment for why it is one value.
pub(crate) struct StepContext<'a> {
    /// This step's index in the run, counting from zero — the run's own counter, which is also
    /// what the checkpoint stores and what the adaptive controller counts. Carried so that a
    /// failure can say which step it was: see [`crate::SolveLocation`].
    ///
    /// `None` for a solve that is not a step of a run at all: a single operating point. A
    /// failure there is given no instant rather than instant zero, which is the same rule 3
    /// discipline the record itself follows — `t = 0, step = 0` would be indistinguishable from
    /// a run that failed on its first step.
    pub step: Option<usize>,
    /// The assembled MNA system this step is solved against.
    pub system: &'a MnaSystem,
    /// The flattened netlist `system` was assembled from. Read for the diode terminals, which
    /// the system itself does not carry.
    pub statements: &'a [Statement],
    /// Every piecewise-linear device folded into the LCP, keyed by element name — including the
    /// body diodes standing in for gated-off ideal switches, which is why this is a property of
    /// the *build* and not of the caller's own `diodes` argument.
    pub diodes: &'a BTreeMap<String, IdealDiode>,
    /// The previous accepted state: what every scheme but [`crate::Scheme::Dc`] integrates from.
    pub x_prev: &'a [f64],
    /// The state two accepted steps back, `None` for the first two steps of a run.
    pub x_prev_prev: Option<&'a [f64]>,
    /// The state three accepted steps back, `None` for the first three steps of a run. With the
    /// two above, this is the whole window [`crate::is_ringing`] needs.
    pub x_prev3: Option<&'a [f64]>,
    /// Each diode's true resolved current at the previous accepted step, keyed by element name
    /// — the trapezoidal history term. Empty when there is no step before this one.
    pub prev_diode_raw_ioff: &'a BTreeMap<String, f64>,
    /// Which segment each diode was in at the previous accepted step, in `diodes` order. A
    /// change against this step's own classification is a mode change, and mode changes are
    /// what backward Euler exists for here.
    pub prev_segments: &'a Option<Vec<Segment>>,
    /// This step's block-graph output map, substituted into the netlist's own expressions.
    /// Empty for every caller with no block graph at all.
    pub extra_values: &'a BTreeMap<String, f64>,
    /// The *previous* step's block-graph output map. A block-driven source has no analytic form
    /// to re-evaluate at `t - dt`, only the sample already used last step, so trapezoidal's
    /// `u_n` reads this where it reads a transient function elsewhere.
    pub extra_values_prev: &'a BTreeMap<String, f64>,
    /// Each ideal switch's gate command at this step, as `system` was built with it: a closed
    /// switch is stamped as its on-resistance and an open one as the body diode standing in for
    /// it. Empty for every run with no ideal switch.
    ///
    /// Read only when a step fails, to say which switches were conducting in the configuration
    /// that failed — the exogenous, exactly-known half of a [`SwitchConfiguration`].
    pub gates: &'a BTreeMap<String, GateState>,
    /// The factorisations, evaluations and active set kept across steps of **this** build. Lives
    /// exactly as long as `system` does — see [`SystemCaches`] for what goes wrong when it
    /// outlives it.
    pub caches: &'a mut SystemCaches,
}

impl<'a> StepContext<'a> {
    /// A step with nothing behind it: the first step of a run, or a caller driving one scheme by
    /// hand. `x_prev` is the state it integrates from; everything a previous step would have
    /// left behind — the diode currents it resolved, the segments it landed in, the block
    /// outputs it published — is empty, which is what each of them means here.
    pub(crate) fn without_history(
        system: &'a MnaSystem,
        statements: &'a [Statement],
        diodes: &'a BTreeMap<String, IdealDiode>,
        x_prev: &'a [f64],
        caches: &'a mut SystemCaches,
    ) -> Self {
        StepContext {
            step: Some(0),
            system,
            statements,
            diodes,
            x_prev,
            x_prev_prev: None,
            x_prev3: None,
            prev_diode_raw_ioff: &NO_DIODE_HISTORY,
            prev_segments: &NO_SEGMENTS,
            extra_values: &NO_BLOCK_OUTPUTS,
            extra_values_prev: &NO_BLOCK_OUTPUTS,
            gates: &NO_GATES,
            caches,
        }
    }

    /// A single [`crate::Scheme::Dc`] solve: one operating point, with no step before it and
    /// none after it. `Scheme::Dc` is the one scheme that reads no history at all, which is why
    /// there is no state to integrate from here.
    pub(crate) fn dc(
        system: &'a MnaSystem,
        statements: &'a [Statement],
        diodes: &'a BTreeMap<String, IdealDiode>,
        caches: &'a mut SystemCaches,
    ) -> Self {
        StepContext {
            // An operating point is not step zero of anything. There is no next step, no
            // previous one and no instant, so a failure here reports none.
            step: None,
            ..Self::without_history(system, statements, diodes, &[], caches)
        }
    }

    /// Which piecewise-linear devices were conducting and which were blocking in the
    /// configuration this step is being solved in.
    ///
    /// Built only when a step fails — it allocates a name per device — and from the three
    /// things a step already holds: the gate commands its build used, the devices folded into
    /// its complementarity problem, and the segments the previous accepted step resolved. See
    /// [`SwitchConfiguration::of`] for how certain each half is.
    pub(crate) fn switch_configuration(&self) -> SwitchConfiguration {
        SwitchConfiguration::of(
            self.gates,
            self.diodes,
            self.prev_segments,
            self.prev_diode_raw_ioff,
        )
    }
}

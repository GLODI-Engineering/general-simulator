//! Assembles a circuit's linear MNA system (via `general-mna`, including its `'D'` stamp) with
//! PWL device segments (via `pwl-devices`) into one Linear Complementarity Problem, solves it
//! (via `lcp-solver`), and reports the resolved DC operating point. No Newton-Raphson, no
//! voltage limiting, anywhere in this crate — see this repository's `docs/architecture.md`.
//!
//! ## The generic Thevenin/LCP fold
//!
//! `general-mna` stamps each diode `k` as a *fixed* conductance `{k}_G` plus a per-instance
//! current-source symbol `{k}_Ioff`. Fixing `{k}_G` at the diode's canonical reference slope
//! `g_off` (see `pwl_devices::IdealDiode::canonical`) makes the whole linear system `A0` genuinely
//! fixed — independent of which segment every diode ends up in — with every segment's actual
//! nonlinearity pushed entirely into the `{k}_Ioff` terms via each diode's canonical
//! `max(0, ...)` (`z`) decomposition. Since the system is linear in those `Ioff` terms, each
//! diode's terminal voltage is an affine function of every diode's `z` variables:
//!
//! ```text
//! x(z)   = x0 + sum_j w_j * raw_Ioff_j                  (raw_Ioff_j = delta_on_j*z2_j - delta_br_j*z1_j)
//! V_k(z) = v0_k + sum_j gamma_kj * raw_Ioff_j            (gamma_kj = w_j[p_k] - w_j[n_k])
//! ```
//!
//! where `x0 = solve(A0, u0)` is the baseline operating point with every diode's `Ioff = 0`,
//! and `w_j = solve(A0, B[:, diode j's input column])` is how much a unit "raw Ioff" on diode
//! `j` moves every unknown. Substituting `V_k(z)` into each diode's guard equations
//! (`w1_k = V_k - v_breakdown_k + z1_k`, `w2_k = v_f_k - V_k + z2_k`) gives exactly the LCP
//! `(M, q)` this crate builds and hands to `lcp_solver::solve`.

mod block_graph;
pub mod build_record;
pub mod checkpoint;
mod closed_loop;
/// The L4 diagnostics half of the output contract: a failure as a record a tool can read, beside
/// the sentence a person reads. See the module's own doc comment.
pub mod diagnostic;
pub mod element_currents;
pub mod element_powers;
mod linsolve;
/// Where in a run a solve-stage failure happened — the step, the instant and the switch
/// configuration. See the module's own doc comment.
mod seconds;
pub mod solve_location;
mod step_context;
mod step_control;
mod topology;

pub use block_graph::{
    block_sample_period, clamped_indicator, file_source_windows, reject_diode_declaration_mismatch,
    reject_sig2phys_wired_into_circuit, run_transient, BlockInstance, BlockKind, BlockReport,
    CheckpointControl, CheckpointSink, CompletedRun, ConstValue, FileSourceWindow, GainValue,
    GateBinding, Indicators, Phys2SigTarget, PhysicalDomain, PidClamp, SampleTimeSpec, Signal,
    SignalValue, TransientCallbacks, TransientRun, TransientWithBlocksStep, WaveAfter, WaveInterp,
    ADAPTIVE_STEP_HARD_CAP, OCT_FUNCTION_NAME_DIFFERS, SAMPLE_PERIOD_BELOW_STEP,
};
// The entry points #189 replaced with `run_transient`, kept one release so a caller has time to
// move. Re-exported under `allow(deprecated)` so the re-export itself does not warn; a use of
// any of them still does.
#[allow(deprecated)]
pub use block_graph::{
    simulate_transient_with_blocks, simulate_transient_with_blocks_capped,
    simulate_transient_with_blocks_checkpointed, simulate_transient_with_blocks_indicated,
    simulate_transient_with_blocks_streamed,
};
#[allow(deprecated)]
pub use closed_loop::simulate_closed_loop;
pub use closed_loop::{
    sawtooth_carrier, simulate_closed_loop_run, ClosedLoopCallbacks, ClosedLoopController,
};
pub use seconds::{Seconds, Si};
pub use solve_location::{DeviceState, SolveLocation, SwitchConfiguration};
pub use step_control::{AdaptiveConfig, TimeStep};

use std::collections::BTreeMap;
use std::sync::Arc;

use general_mna::{
    BuildError, BuildOptions, EvaluationError, Expression, InitialStateError, MnaBuilder, MnaSystem,
};
use general_spice_core::ast::Statement;
use general_spice_core::Dialect;
use lcp_solver::LcpError;
use linsolve::{FactorFailure, NonFiniteEntry, SingularMatrix, SystemCaches};
use pwl_devices::{IdealDiode, IdealSwitch};
use step_context::{StepContext, NO_BLOCK_OUTPUTS, NO_GATES};

pub use general_mna::SwitchState as GateState;
pub use general_mna::TransientFunction;

#[derive(Debug, Clone, PartialEq)]
pub struct OperatingPoint {
    /// The system's unknowns, in `x`'s order. Shared by every operating point of a run against
    /// one built system (#192): cloning a point copies a pointer, not the list.
    pub unknowns: Arc<[String]>,
    pub x: Vec<f64>,
    /// Resolved `(z1, z2)` for each diode, in the same iteration order as the `diodes` map
    /// passed to [`solve_dc`] (a `BTreeMap`, so alphabetical by name) — useful for reporting
    /// which segment each diode ended up in.
    ///
    /// Shared like `unknowns` (#192).
    pub diode_names: Arc<[String]>,
    pub diode_z: Vec<(f64, f64)>,
    /// Each diode's true (unscaled) resolved current `delta_on*z2 - delta_br*z1`, same order
    /// as `diode_names`/`diode_z`. Needed as history by [`simulate_transient`]'s trapezoidal
    /// step (see its doc comment); exposed here rather than recomputed by every caller.
    pub diode_raw_ioff: Vec<f64>,
    /// The integration formula, and the step it was applied over, that produced this point
    /// (#291). A capacitor's current is not an unknown of the system: it is the integrator's own
    /// discretisation of $C\,dv/dt$, so reporting it consistently with the charge balance needs
    /// to know which discretisation this step used — see [`element_currents`]. [`Scheme::Dc`]
    /// for an operating point that is not the result of a time step.
    pub scheme: Scheme,
}

impl OperatingPoint {
    pub fn value(&self, unknown: &str) -> Option<f64> {
        self.unknowns
            .iter()
            .position(|name| name == unknown)
            .map(|index| self.x[index])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DaeError {
    /// Parsing/hierarchy-flattening the netlist itself failed — see
    /// [`general_mna::parse_and_flatten`]; a `.subckt`/`X` structural error (undefined
    /// subcircuit, node-count mismatch, a recursive instantiation, ...) surfaces here, distinct
    /// from [`DaeError::Build`]'s "parsed fine, but this statement has no valid electrical
    /// stamp" class of error.
    ///
    /// Typed (#194): the line a syntax error is on is a number beside the sentence, which the
    /// L4 record carries as `where.netlist_line`. `Display` is unchanged.
    Parse(general_mna::NetlistError),
    /// A streaming `on_step` callback's own I/O failed (writing a CSV/raw row straight to a
    /// file/stream as it's produced — see [`run_transient`]).
    /// Carries the formatted underlying `std::io::Error` as a string rather than the error type
    /// itself, since `DaeError` derives `PartialEq` and `io::Error` doesn't implement it.
    Io(String),
    /// A streaming `on_step` callback asked the run to end here, and not because anything
    /// failed.
    ///
    /// The loop treats it as the end of the run rather than as an error: it finishes the
    /// current step, leaves the loop normally and still builds the final checkpoint, so a run
    /// a rule stopped can be resumed from exactly where it stopped once the rule is adjusted.
    /// Returning any other error aborts, which loses that state -- correctly, since a genuine
    /// failure leaves state nobody should continue from.
    StopRequested,
    Build(BuildError),
    /// The netlist declares `ic=` initial conditions that could not be assigned — see
    /// [`general_mna::MnaSystem::initial_state`], whose own error explains the two ways that
    /// fails: conditions that contradict each other (a loop of `ic`-bearing capacitors whose
    /// declared voltages do not sum to zero), and an assignment that violates one of the
    /// circuit's own algebraic equations in which every unknown is already fixed by an `ic=`
    /// (an `ic` on a capacitor across an ideal voltage source; series inductors declaring
    /// different currents).
    InitialCondition(InitialStateError),
    Evaluate(EvaluationError),
    Linear(SingularMatrix),
    /// The circuit matrix holds a `NaN` or infinite entry, met by the pivot search in
    /// `column`, so it was refused rather than factored (#220, general-mna#110).
    ///
    /// Not [`DaeError::Linear`], because the matrix is not singular and none of that sentence's
    /// causes apply: an entry is not a number. The usual source is an infinite admittance, a
    /// conducting zero-valued resistance stamped as $1/R = +\infty$ -- an ideal switch with
    /// `r_on = 0`, or a zero-ohm resistor (GOTCHA-007). This is the factorisation catching
    /// what [`DaeError::NonFiniteState`] otherwise caught after the fact: before
    /// `general-mna` refused such a pivot, the series form of that mistake completed the
    /// elimination on a `NaN` pivot and returned a `NaN` state.
    ///
    /// `unknown` is the deck's own name for the unknown `column` belongs to; `row` is the row
    /// of the working matrix, after the elimination's earlier row swaps, the entry sat in.
    /// Located by [`DaeError::AtStep`] like every other solve failure.
    NonFiniteMatrix {
        column: usize,
        row: usize,
        unknown: String,
    },
    Lcp(LcpError),
    /// A `kind=ideal_diode` card names a device the netlist has no `D` element for (#270).
    /// `line` is the card's netlist line when the check that found it knew it.
    UnknownDiodeInput {
        name: String,
        line: Option<usize>,
    },
    /// A `D` element with no `kind=ideal_diode` (or `kind=ideal_switch`) card naming it, so it
    /// has no piecewise-linear parameters (#270). `line` is the element's netlist line.
    DiodeWithoutParameters {
        element: String,
        line: Option<usize>,
    },
    /// A [`block_graph::BlockInstance`]'s input, or a [`block_graph::GateBinding`], names a
    /// block that doesn't exist anywhere in the graph (a typo, or a genuinely undeclared name)
    /// — declaration *position* is no longer a possible cause: [`block_graph::topological_order`]
    /// derives each step's evaluation order from the `Signal::Block` dependency graph itself, so
    /// a block may reference another declared anywhere in the same slice, before or after it.
    UnknownBlockInput(String),
    /// The `Signal::Block` dependency graph among a [`block_graph::BlockInstance`] slice
    /// contains a genuine same-step cycle — computed once, upfront, by
    /// [`block_graph::topological_order`] (a DFS-based topological sort; a cycle shows up as a
    /// back-edge into a node still on the current recursion path) before any step is solved.
    /// `cycle` is the exact closing path, block names in dependency order with the first name
    /// repeated at the end to show the loop closing (e.g. `["A", "B", "C", "A"]`); a
    /// self-referencing block reports `["A", "A"]`. Fix by inserting a `Signal::BlockPrev`
    /// somewhere in the cycle — the one-sample delay that turns a same-step algebraic loop into
    /// a legitimate sampled-data feedback path.
    AlgebraicLoop {
        cycle: Vec<String>,
    },
    /// Loading or resolving symbols in a [`block_graph::BlockKind::CScript`]'s shared library
    /// failed — see [`cscript_ffi::CScriptError`].
    CScript(cscript_ffi::CScriptError),
    /// A netlist declares a [`block_graph::BlockKind::CScript`] block whose library doesn't
    /// export `cscript_clone`, but the run was requested with [`TimeStep::Adaptive`], which
    /// needs to clone every block's state before each trial step — see `cscript_ffi`'s own
    /// module doc comment, "Adaptive step-size control and instance cloning." Pass a fixed
    /// `TimeStep::Fixed` instead, or add `cscript_clone` to the library.
    CScriptRequiresCloneForAdaptiveStep {
        block_name: String,
    },
    /// A netlist declares a [`block_graph::BlockKind::CScript`] block with `ts=variable`
    /// (`block_graph::SampleTimeSpec::Variable`), but its library doesn't export
    /// `cscript_next_sample_hit` — the required function for a block that computes its own
    /// schedule; see `cscript_ffi`'s own module doc comment, "The optional block-controlled
    /// sample time." Checked once, up front, the same "checked once, up front" discipline
    /// `CScriptRequiresCloneForAdaptiveStep` already uses.
    CScriptRequiresNextSampleHitForVariableSampleTime {
        block_name: String,
    },
    /// A `cscript` library exported `cscript_arity` and what it declared does not match the
    /// port counts the netlist declares for this block.
    ///
    /// Only possible when the library opts in. Without the symbol, `in_len`/`out_len` are
    /// whatever the netlist said and a disagreement is an out-of-bounds C array access — a
    /// silent corruption rather than an error, which is the whole reason the symbol exists.
    CScriptArityMismatch {
        block_name: String,
        /// `None` for a side the library declined to declare (it wrote a negative value).
        declared_inputs: Option<usize>,
        declared_outputs: Option<usize>,
        netlist_inputs: usize,
        netlist_outputs: usize,
    },
    /// A `cscript` block states with `expect=` the defines its library was built with, and the
    /// build record beside the artifact disagrees, or there is none (#155).
    ///
    /// Refused before the first step. A deck that states a claim is asking for it to be
    /// checked, so a missing record is a refusal too, not silence. A record that exists but
    /// cannot be read is **not** this error: it is reported as a warning and the run goes on,
    /// because a record format this engine does not understand must never turn a diagnostic into
    /// an outage. See [`crate::build_record`].
    CScriptBuildRecordDisagrees {
        block_name: String,
        /// The artifact that loaded, whose record was read.
        artifact: std::path::PathBuf,
        /// Every disagreement, in the order `expect=` states its defines, or that there is no
        /// record.
        reason: String,
    },
    /// The `PyBlock` counterpart to [`Self::CScriptRequiresNextSampleHitForVariableSampleTime`]
    /// — a `.py` file declared `ts=variable` but doesn't define `next_sample_hit`.
    #[cfg(feature = "python")]
    PyBlockRequiresNextSampleHitForVariableSampleTime {
        block_name: String,
    },
    /// Loading, calling into, or cloning a [`block_graph::BlockKind::PyBlock`]'s own `.py` file
    /// failed — see [`pyblock_ffi::PyBlockError`]. Unlike [`Self::CScriptRequiresCloneForAdaptiveStep`],
    /// there is no separate "doesn't support adaptive stepping" variant for `PyBlock`: cloning
    /// uses Python's own generic `copy.deepcopy`, which needs no author opt-in, so a `PyBlock`
    /// is always eligible — a genuine failure to deep-copy its own state instead surfaces here,
    /// as an ordinary [`pyblock_ffi::PyBlockError::Exception`].
    #[cfg(feature = "python")]
    PyBlock(pyblock_ffi::PyBlockError),
    /// A netlist declares a [`block_graph::BlockKind::PyBlock`]/[`block_graph::BlockKind::
    /// PyFunction`] block, but this build of `dae-runtime` was compiled without the optional
    /// `python` feature (which pulls in `pyblock-ffi`, and through it a build-time dependency
    /// on a discoverable Python/libpython) — unconditional, unlike the two variants above,
    /// specifically so a build without that feature can still report a clear, actionable error
    /// instead of failing to compile at all or panicking.
    PythonSupportNotCompiledIn {
        block_name: String,
    },
    /// Spawning the shared `octave-cli` subprocess, adding a [`block_graph::BlockKind::OctFunc`]
    /// block's own `.m` file directory to its path, or calling into it failed — see
    /// [`octave_ffi::OctaveError`]'s own three cases (not found on `PATH`, the process died, or
    /// an ordinary Octave-side runtime error the session survives). Unlike
    /// [`Self::PythonSupportNotCompiledIn`], there is no "not compiled in" counterpart for this
    /// variant — `octave-ffi` is an unconditional dependency of this crate (a pure subprocess
    /// manager, never linking against Octave itself), so `kind=octfunc` is always available to
    /// parse and construct; only an actually-missing `octave-cli` binary on `PATH` at runtime
    /// surfaces here, as [`octave_ffi::OctaveError::NotFound`].
    Octave(octave_ffi::OctaveError),
    /// A [`block_graph::BlockKind::OctBlock`]'s own `path=` directory is missing one of the
    /// `.m` files its declared contract requires (see that variant's own doc comment for the
    /// full file-per-function table) — checked once, up front at construction, the same
    /// "checked once, up front" discipline [`Self::CScriptRequiresCloneForAdaptiveStep`]
    /// already uses, and deliberately *before* ever spawning `octave-cli` for this block, since
    /// the filesystem already has the answer without needing a round trip through Octave's own
    /// "undefined function" error.
    OctBlockMissingRequiredFile {
        block_name: String,
        expected_path: std::path::PathBuf,
    },
    /// An [`block_graph::BlockKind::OctFunction`] block's `function=` resolves to a file other
    /// than its own `path=` (#123).
    ///
    /// Octave resolves a name against its whole search path, and the **current working
    /// directory comes first**, so `path=` never selected the file that runs: it only added one
    /// more directory where the name might be found. A netlist naming
    /// `path=./other/dbl2.m function=dbl2` ran `./dbl2.m` when one existed, produced a complete
    /// waveform and exited 0 — the worst class of failure this engine has, because every other
    /// code-block failure is loud and this one hands back plausible numbers computed by a file
    /// the netlist never mentioned.
    ///
    /// Checked once at construction, by asking Octave `which(<function>)` after the `addpath`.
    /// That answer is authoritative: it is the same resolution the call itself will use.
    OctFunctionResolvesToAnotherFile {
        block_name: String,
        /// What the netlist named, canonicalised.
        declared: std::path::PathBuf,
        /// What Octave will actually run. Empty is impossible here: a name that resolves to
        /// nothing fails later with Octave's own "undefined function", which names it better.
        resolved: String,
    },
    /// An [`block_graph::BlockKind::OctFunction`] block's `path=` does not exist (#123).
    ///
    /// Previously not an error at all: a path typo succeeded whenever the *name* happened to be
    /// reachable from somewhere else on Octave's path, which is the same silent wrong answer
    /// wearing a friendlier face. The filesystem has this answer without a round trip, so it is
    /// checked the same way [`Self::OctBlockMissingRequiredFile`] is.
    OctFunctionFileMissing {
        block_name: String,
        path: std::path::PathBuf,
    },
    /// A netlist declares a [`block_graph::BlockKind::OctBlock`] block with `ts=variable`
    /// (`block_graph::SampleTimeSpec::Variable`), but `<function>_next_sample_hit.m` doesn't
    /// exist in its own `path=` directory — the `OctBlock` counterpart to
    /// [`Self::CScriptRequiresNextSampleHitForVariableSampleTime`]/
    /// [`Self::PyBlockRequiresNextSampleHitForVariableSampleTime`].
    OctBlockRequiresNextSampleHitForVariableSampleTime {
        block_name: String,
    },
    /// A netlist declares a [`block_graph::BlockKind::OctBlock`] block, but the run was
    /// requested with [`TimeStep::Adaptive`], which clones the whole `block_states` vector
    /// before every trial step and simply discards a rejected trial's clone (see
    /// [`Self::CScriptRequiresCloneForAdaptiveStep`]'s own doc comment). That protocol depends
    /// on a block's own state living entirely inside the cloned Rust value -- true for
    /// `CScript`/`PyBlock` (an owned, independently-cloned native/Python state), but **not**
    /// true for `OctBlock`: its own opaque per-instance state lives inside the one shared
    /// `octave-cli` session itself (see [`block_graph::BlockState::OctBlock`]'s own doc
    /// comment), which is never cloned, so a rejected trial's own state-mutating calls
    /// (`output`/`output_xc`/`update`) would silently persist in the real Octave-side state
    /// with no way to roll them back. Unlike `CScriptRequiresCloneForAdaptiveStep` (opt-in,
    /// satisfiable by exporting `cscript_clone`), this restriction is unconditional -- there is
    /// no `.m`-file convention that could make Octave's own shared global-struct state
    /// trial-cloneable. Use a fixed `TimeStep::Fixed` for any netlist using `kind=octblock`.
    OctBlockDoesNotSupportAdaptiveStep {
        block_name: String,
    },
    /// [`TimeStep::Adaptive`] took more than [`ADAPTIVE_STEP_HARD_CAP`] accepted steps without
    /// reaching `t_final` — a hard safety ceiling, not a normal error a well-behaved run should
    /// ever hit. Exists because the adaptive loop accumulates one row per accepted step into an
    /// in-memory trace with no other bound, and a genuinely stalled step controller (e.g. a
    /// near-zero-`dt` loop that never makes real forward progress — the exact class of bug
    /// `next_pwm_edge_dt`'s own `THETA_EPS` guards against, see its doc comment) would otherwise
    /// grow that trace without limit until the process — and, on the real run that first hit
    /// this, the whole machine — ran out of memory. `steps_taken` is how many were accepted
    /// before the cap tripped; `t_reached`/`t_final` show how far the run actually got.
    AdaptiveStepStalled {
        steps_taken: usize,
        t_reached: f64,
        t_final: f64,
    },
    /// A [`block_graph::GateBinding`] names a block that exists but isn't a `domain=voltage`
    /// [`block_graph::BlockKind::Sig2Phys`] — the enforced physical/signal-domain boundary:
    /// an ideal switch's gate is itself a voltage, so any signal driving it must first pass through
    /// the same `domain=voltage` `Sig2Phys` converter a `V`-source's own magnitude uses, never a
    /// raw `Pid`/`Vco`/`Hysteresis`/etc. block directly, and never a `domain=current` `Sig2Phys`
    /// either. `gate` is the ideal switch this binding belongs to; `block` and `found_kind` name
    /// the offending target and (for a human-readable message) what it actually is.
    GateTargetNotSig2Voltage {
        gate: String,
        block: String,
        found_kind: &'static str,
    },
    /// An independent `V`/`I` source's own literal value in the netlist is a bare symbol that
    /// names a declared block, but that block isn't a [`block_graph::BlockKind::Sig2Phys`] of
    /// the matching domain (`V` needs `domain=voltage`, `I` needs `domain=current`) — the
    /// enforced Signal-to-PS boundary for driving a source's own magnitude from the block graph.
    SourceNotSig2PhysicalConverter {
        source: String,
        block: String,
        expected_kind: &'static str,
        found_kind: &'static str,
    },
    /// A [`block_graph::BlockKind::Sig2Phys`] converter's own name is also used as an ordinary
    /// circuit node on an element line — i.e. the converter was *wired into* the physical
    /// network instead of being *referenced by name* from the one place that can consume it.
    ///
    /// A `kind=sig2phys` block has no terminals and stamps nothing into the MNA system; it is
    /// purely a named Signal-to-PS value another statement substitutes. So a net that happens to
    /// share its name is just an ordinary, otherwise-undriven node: its KCL row is solved
    /// consistently at `0` (a resistor to ground is a perfectly non-singular
    /// `G·v = 0`) and the run silently reports `V(<name>) = 0` next to the block's own,
    /// correct, non-zero output column. That silent wrong answer is exactly what this variant
    /// exists to turn into a build-time error, before any step is solved.
    ///
    /// The two legitimate ways to consume a `Sig2Phys` are both by name, never by wire:
    /// an independent `V`/`I` source's own value field (`V1 a 0 VDRV`, see
    /// [`DaeError::SourceNotSig2PhysicalConverter`]) and an ideal switch's `gate=`/`ctrl=` field
    /// (see [`DaeError::GateTargetNotSig2Voltage`]).
    ///
    /// `block` is the converter as declared, `element` the first element line that wires it, and
    /// `node` that element's node token as written. Node names are matched case-insensitively,
    /// matching how the netlist grammar itself treats them (`A` and `a` are one node).
    Sig2PhysUsedAsCircuitNode {
        block: String,
        element: String,
        node: String,
    },
    /// Two blocks in the same slice resolve to the same name — either two
    /// [`block_graph::BlockInstance`]s declared with the same `.name`, or one block's own
    /// extra `output_names` entry (a [`block_graph::BlockKind::CScript`]/`CoordinateTransform`/
    /// `Pmsm`/`Pwm`/`PhaseShiftPwm`'s secondary output alias) colliding with another block's
    /// name. Without this check, `block_index_by_name`'s `BTreeMap::insert` would silently let
    /// the later one win, so a `Signal::Block(name)` reference would silently resolve to the
    /// wrong block instead of failing loudly.
    DuplicateBlockName(String),
    /// A `kind=filewave` block declared `after=error` whose capture ends before the run does.
    ///
    /// Raised **before the first step**, not mid-run: past its last sample a file-backed source
    /// holds a constant, so a run that outlasts its data is driven by a flat line for the rest
    /// of its length and the waveform looks perfectly plausible. `after=error` exists for the
    /// user who would rather be told, and telling them costs nothing if it happens up front --
    /// so this names both numbers and is checked once, at setup.
    WaveCaptureTooShort {
        /// The `kind=filewave` block.
        block: String,
        /// The file it read.
        source: String,
        /// The last sample time in it, in seconds.
        covered: f64,
        /// The run's own end time, in seconds.
        t_final: f64,
    },
    /// A checkpoint file is not one, or is a version this build does not read — see
    /// `checkpoint`'s own module doc comment for the format.
    CheckpointFormat(String),
    /// Reading or writing a checkpoint file failed.
    CheckpointIo {
        path: std::path::PathBuf,
        message: String,
    },
    /// A checkpoint was loaded into a deck it was not taken from: a different netlist, block
    /// list, device model, or unknown ordering. `unknowns_in_checkpoint` versus the deck's own
    /// unknowns is reported to make the usual cause (an edited netlist) visible at a glance.
    CheckpointDeckMismatch {
        unknowns_in_checkpoint: Vec<String>,
        unknowns_in_deck: Vec<String>,
    },
    /// A block whose state this crate cannot read is in a run being checkpointed: a `cscript`
    /// whose library exports none of the `cscript_state_size`/`_write`/`_read` triple (its
    /// state is an opaque C heap object only that library can lay out). Refused whole, never
    /// written partially. See `checkpoint`'s own module doc comment.
    CheckpointUnsupportedBlock {
        block: String,
        kind: &'static str,
    },
    /// A hand-built [`block_graph::BlockInstance`] carries an `ic` whose length is not its
    /// block's own state count. Unreachable from a netlist — `general-mna` checks the same thing
    /// at parse time, with a line number — so this only guards callers that construct blocks
    /// directly.
    BlockInitialConditionLength {
        block: String,
        expected: usize,
        got: usize,
    },
    /// A [`block_graph::BlockKind`] that requires a `SignalValue::Scalar` input (or a specific
    /// operand shape, e.g. `Sum`/`Product`'s "all-scalar or all-vector, never mixed" rule, or a
    /// matrix `Gain`'s own required vector length) received a `SignalValue::Vector` it can't
    /// accept — the default, fail-closed rule for any block kind without an elementwise/
    /// broadcast rule of its own. See `book/dev-guide/src/vector-signals.md` for exactly which
    /// block kinds accept a `Vector` and under what rule.
    VectorSignalNotSupported {
        block: String,
    },
    /// Two (or more) `SignalValue::Vector`s feeding the same block disagree in length (e.g.
    /// `Sum`'s own inputs, `MathFn2`'s two operands), or a `Vector`'s own length doesn't match
    /// a fixed arity the block itself declares (a matrix `Gain`'s own column count, a
    /// `StateSpace`'s own declared input count).
    VectorSignalSizeMismatch {
        block: String,
        expected: usize,
        got: usize,
    },
    /// A step solved, and the state it solved for is not finite: `unknowns` are the ones that
    /// came out `NaN` or infinite, by the deck's own names, in unknown order.
    ///
    /// # Why this is a failure the engine raises, rather than a value it returns
    ///
    /// The linear solve does not always refuse a matrix it cannot honestly solve. A zero-ohm
    /// branch is stamped as the conductance $1/R = +\infty$, and two of them in series make the
    /// elimination compute $\infty - \infty = \text{NaN}$; a `NaN` pivot is not caught by a
    /// magnitude test, because every comparison against `NaN` is false (GOTCHA-007). The fold
    /// then completed and returned `NaN` for every unknown, and a transient run wrote that as its
    /// waveform. Which of a singular matrix or a `NaN` state a user got was decided by their
    /// topology, not by their mistake.
    ///
    /// Raised at the end of the fold, so it is located by [`DaeError::AtStep`] like every other
    /// solve failure: the step, the instant and the switch configuration come with it
    /// (general-simulator#199).
    ///
    /// Since `general-mna` refuses a non-finite pivot (general-mna#110), the zero-ohm decks
    /// above fail earlier, as [`DaeError::NonFiniteMatrix`] (#220). This check stays as the
    /// backstop for what the factorisation cannot see: a matrix it accepted whose solve still
    /// overflowed, such as a large source across a large resistance.
    NonFiniteState {
        unknowns: Vec<String>,
    },
    /// A `kind=sig2phys` converter, the one way a block drives a source's value or a switch's
    /// gate, was handed a value that is not finite (#273).
    ///
    /// Raised before the circuit is solved, so the solve is never blamed for it. Before this
    /// the `NaN` reached the matrix and the run stopped as [`DaeError::NonFiniteState`], whose
    /// sentence says a source or a gain overflowed -- while the cause was a block's arithmetic
    /// (a division by zero in a script, `ln` of zero) that the run would have named had the
    /// same output fed only other blocks. `input` is the signal the converter reads as the deck
    /// writes it (`CTL`, or `prev:CTL`); `converter` is the `sig2phys` block.
    NonFiniteDrive {
        converter: String,
        input: String,
    },
    /// Another failure, with the step of the transient run it happened on attached: the step
    /// index, the solver time, and which piecewise-linear devices were conducting or blocking
    /// in the configuration that failed.
    ///
    /// # Why a wrapper and not a field on each variant
    ///
    /// Of the variants above, exactly one — [`DaeError::AdaptiveStepStalled`] — knew its own
    /// instant, which is why it was the only one whose L4 record carried a populated `when`.
    /// The rest are raised by code that is handed a matrix, a tableau or a block and has no
    /// business knowing which step of which run it is serving; a `step` and a `time` field on
    /// each of them would be thirty-six fields to thread through and thirty-six chances to
    /// leave one unset.
    ///
    /// The step is attached instead at the one place that knows it — see
    /// [`SolveLocation`] — so every failure raised while a step was being solved carries the
    /// instant, including a failure from a code path that does not exist yet.
    ///
    /// Nothing about `inner` changes: its `code`, its `where` and its sentence are unchanged,
    /// and `message` is this one's sentence with the instant appended. `code` is deliberately
    /// **not** a code of its own — a consumer still branches on `lcp` or `linear`, and reads
    /// the instant out of `when` (general-simulator#187).
    AtStep {
        /// Boxed: this is the error variant of a `Result` on the hottest signatures in the
        /// crate, and a location that only exists on failure should not widen every `Ok`.
        at: Box<SolveLocation>,
        inner: Box<DaeError>,
    },
}

/// Where a code block's failure happened, in one shape for all three languages.
///
/// The three extensibility FFI crates each failed in their own vocabulary, and a caller wanted
/// one thing from all of them: *which file, which line*. Octave was the richest and accidentally
/// so, Python reported neither at runtime, and C has no runtime error channel at all. Three
/// vocabularies for one question was the defect; the missing Python line was only its worst
/// symptom.
///
/// This is the single shape at the boundary a front end actually reads. The per-language structs
/// stay where they are -- `octave_ffi::OctaveLocation` and `pyblock_ffi::PyLocation` -- because
/// those crates have no common dependency and inventing one to share three small structs would
/// cost more than it saves; this type is what unifies them, and [`DaeError::code_location`] is
/// the one call a caller makes.
///
/// **A C block's runtime failure has no location, by construction, and will not get one.**
/// `cscript_output` returns `void`: there is no channel for a block to report a failure through,
/// let alone a position. That is a property of the ABI rather than an oversight. A C block's
/// *build* failure does have a file and a line, and it belongs to whoever ran the compiler --
/// not here. A C block's *load* failure (a missing library, a missing symbol, an arity
/// disagreement) names the library and the block, which is the whole of what is knowable, and
/// this returns `None` for it rather than inventing a line in a file that was never read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CodeLocation {
    pub file: Option<std::path::PathBuf>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    /// The innermost frame's own name, where the language has one. Python does; Octave does not.
    pub function: Option<String>,
}

impl DaeError {
    /// Where in a user's own code this failure happened, when that is knowable.
    ///
    /// `None` is a real answer and the commonest one: a singular matrix, an algebraic loop, a
    /// checkpoint mismatch and every C-block failure have no position in a `.py` or `.m` file.
    /// A caller that wants to show *something* for those should attach its diagnostic to the
    /// document rather than drop it -- which is what `None` is telling it to do.
    ///
    /// See [`CodeLocation`] for why a C block's runtime failure will never have one.
    pub fn code_location(&self) -> Option<CodeLocation> {
        match self {
            DaeError::Octave(octave_ffi::OctaveError::Runtime {
                location: Some(location),
                ..
            }) => Some(CodeLocation {
                file: location.file.as_ref().map(std::path::PathBuf::from),
                line: location.line,
                column: location.column,
                function: None,
            }),
            #[cfg(feature = "python")]
            DaeError::PyBlock(
                pyblock_ffi::PyBlockError::Exception {
                    location: Some(location),
                    ..
                }
                | pyblock_ffi::PyBlockError::Load {
                    location: Some(location),
                    ..
                },
            ) => Some(CodeLocation {
                file: location.file.as_ref().map(std::path::PathBuf::from),
                line: location.line,
                // CPython's tracebacks carry no column for a frame, and a `SyntaxError`'s
                // `offset` is a byte offset into the line rather than a column a reader would
                // recognise, so this is deliberately left unset rather than guessed.
                column: None,
                function: location.function.clone(),
            }),
            // The step a block failed on says nothing about where in the block's own file it
            // failed, and this is the call that answers the second question: a located Python
            // traceback must survive being given a step.
            DaeError::AtStep { inner, .. } => inner.code_location(),
            _ => None,
        }
    }

    /// This failure with any step location peeled off: the variant that actually failed.
    ///
    /// A caller that branches on `DaeError`'s variants should branch on this, because the same
    /// failure arrives wrapped in [`DaeError::AtStep`] when it was raised while a step was
    /// being solved and bare when it was not — a block that refuses a vector signal refuses it
    /// at a step, and the same refusal from [`solve_dc`] has no step to name.
    ///
    /// Nothing is lost by matching on it: the location is still readable through
    /// [`DaeError::location`], and the sentence, the `code` and the record all come from the
    /// whole error rather than from this.
    pub fn unlocated(&self) -> &DaeError {
        match self {
            DaeError::AtStep { inner, .. } => inner.unlocated(),
            other => other,
        }
    }

    /// Which step of a transient run this failure happened on, when it happened on one.
    ///
    /// `None` for a failure raised outside any step: a netlist that would not parse, a build
    /// that never ran a step, a single [`solve_dc`] operating point.
    pub fn location(&self) -> Option<&SolveLocation> {
        match self {
            DaeError::AtStep { at, .. } => Some(at),
            _ => None,
        }
    }

    /// The same failure, with the step of a transient run it happened on attached.
    ///
    /// Two deliberate no-ops, both so that a caller may apply this without asking first:
    ///
    /// * [`DaeError::StopRequested`] is returned unchanged. It is not a failure — a rule asked
    ///   the run to end and it ended cleanly — and every loop in this crate recognises it *by
    ///   variant* in order to leave normally and still write its final checkpoint. Wrapping it
    ///   would turn a clean stop into an abort.
    /// * An already-located failure is returned unchanged, so the **innermost** location wins.
    ///   That is the step that actually failed, rather than the loop that propagated it: an
    ///   adaptive run's failing attempt is at a trial `dt` the accepted-step loop knows nothing
    ///   about.
    pub fn at_step(self, at: SolveLocation) -> DaeError {
        match self {
            DaeError::StopRequested | DaeError::AtStep { .. } => self,
            inner => DaeError::AtStep {
                at: Box::new(at),
                inner: Box::new(inner),
            },
        }
    }
}

/// A `DaeError` as a sentence a user can act on.
///
/// Every variant has its own arm and the match has no wildcard, so adding a variant is a
/// compile error until its sentence is written. That is the guard; `tests/
/// errors_read_as_sentences.rs` only checks that the sentences read as sentences.
///
/// This exists because every front end -- the CLI, the VS Code extension's output channel,
/// anything that reads a failed run -- starts from this string. A `Debug` derive reaching a
/// user shows them a Rust struct literal, which cannot be read by someone who does not write
/// Rust and cannot be parsed into a file and a line by anything that wants to put the failure
/// next to the code it is about.
/// The sentence a person reads: the statement of what happened, then, where there is one, what
/// to do about it. The L4 record carries the two apart, as `message` ([`DaeError::fact`]) and
/// `hint` ([`DaeError::hint`]) (#196), and this is exactly those two joined, so a terminal shows
/// what it showed before.
impl std::fmt::Display for DaeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.write_fact(f)?;
        match self.hint() {
            Some(hint) => write!(f, ". {hint}"),
            None => Ok(()),
        }
    }
}

impl DaeError {
    /// What happened, with no advice: the L4 record's `message` (#196). [`Display`] is this
    /// followed by [`hint`](Self::hint).
    ///
    /// [`Display`]: std::fmt::Display
    pub fn fact(&self) -> String {
        struct Fact<'a>(&'a DaeError);
        impl std::fmt::Display for Fact<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.write_fact(f)
            }
        }
        Fact(self).to_string()
    }

    /// What to do about it, when this engine has something to say: the L4 record's `hint`
    /// (#196). `None` -- never an empty string -- where it does not.
    ///
    /// Only this crate's own sentences are split. A wrapped error (`Build`, `CScript`, `PyBlock`,
    /// `Octave`, `Evaluate`) is another crate's sentence, carried whole as the fact. A failure
    /// located at a step ([`DaeError::AtStep`]) has its inner error's hint.
    pub fn hint(&self) -> Option<String> {
        Some(match self {
            DaeError::NonFiniteMatrix { .. } => {
                "Give that resistance a small finite value instead".to_string()
            }
            DaeError::AlgebraicLoop { .. } => {
                "Insert a one-sample delay somewhere in the loop (read the upstream block's \
                 previous output instead of its current one) to turn the algebraic loop into a \
                 sampled feedback path"
                    .to_string()
            }
            DaeError::CScriptRequiresCloneForAdaptiveStep { .. } => {
                "Run with a fixed step (`--dt`), or add `cscript_clone` to the library".to_string()
            }
            DaeError::PythonSupportNotCompiledIn { .. } => {
                "Build one that can with `cargo build --release -p general-simulator-cli \
                 --features python`, which needs a discoverable Python with its shared library"
                    .to_string()
            }
            DaeError::OctBlockDoesNotSupportAdaptiveStep { .. } => {
                "Run with a fixed step (`--dt`)".to_string()
            }
            DaeError::AdaptiveStepStalled { .. } => {
                "Run with a fixed step (`--dt`), or loosen `--reltol`/`--abstol`".to_string()
            }
            DaeError::GateTargetNotSig2Voltage { .. } => {
                "A gate must name a `sig2phys` converter in voltage mode".to_string()
            }
            DaeError::SourceNotSig2PhysicalConverter { expected_kind, .. } => {
                format!("A source driven by a block must name a `{expected_kind}` converter")
            }
            DaeError::Sig2PhysUsedAsCircuitNode { block, .. } => format!(
                "A converter is consumed by name, never by a wire: name it in an independent \
                 source's own value field (e.g. `V1 a 0 {block}`) or in an ideal switch's \
                 gate=/ctrl= field"
            ),
            DaeError::WaveCaptureTooShort { covered, .. } => format!(
                "Shorten the run to {covered}, capture more data, or choose \
                 `after=hold`/`repeat`/`zero` if a held, repeated or zero tail is what you meant",
                covered = Seconds::exact(*covered)
            ),
            DaeError::CheckpointDeckMismatch { .. } => {
                "Resume from a checkpoint taken from this same netlist".to_string()
            }
            DaeError::CScriptBuildRecordDisagrees { .. } => {
                "Rebuild the library from the deck's current parameters, or correct `expect=` \
                 if the deck is what is out of date"
                    .to_string()
            }
            DaeError::NonFiniteDrive { input, .. } => format!(
                "Look at what `{input}` computes at this instant: a division by zero, `ln` or \
                 `sqrt` of a value out of range, or a script returning NaN",
                input = input.strip_prefix("prev:").unwrap_or(input)
            ),
            DaeError::AtStep { inner, .. } => return inner.hint(),
            _ => return None,
        })
    }

    /// The statement half of [`Display`](std::fmt::Display): see [`fact`](Self::fact).
    fn write_fact(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DaeError::Parse(message) => write!(f, "could not read the netlist: {message}"),
            DaeError::Io(message) => write!(f, "writing this run's output failed: {message}"),
            DaeError::StopRequested => {
                write!(f, "the run was stopped on request, before `tfinal`")
            }
            DaeError::Build(inner) => write!(f, "{inner}"),
            DaeError::InitialCondition(inner) => {
                write!(
                    f,
                    "the netlist's `ic=` conditions could not be met: {inner}"
                )
            }
            DaeError::Evaluate(inner) => write!(f, "evaluating an expression failed: {inner}"),
            DaeError::Linear(SingularMatrix { pivot_column }) => write!(
                f,
                "the circuit matrix is singular at column {pivot_column}: some node or branch \
                 is not determined by the netlist (a floating node, a shorted voltage source, \
                 or two inductors in series with no path to ground)"
            ),
            DaeError::NonFiniteMatrix {
                column, unknown, ..
            } => write!(
                f,
                "the circuit matrix holds a non-finite entry (NaN or infinity) at column \
                 {column}, the unknown `{unknown}`: an infinite conductance reached it, usually \
                 a conducting zero-valued resistance (an ideal switch with `r_on = 0`, or a \
                 zero-ohm resistor)"
            ),
            // The three sentences differ in what a reader should do next, which is why the
            // pivot count and the before/after of a ray termination are in the sentence and
            // not only in the record: a ray reached from the starting configuration is a
            // complaint about the deck, and one reached after the path had moved is a
            // complaint about this instant.
            DaeError::Lcp(inner) => match inner {
                LcpError::RayTermination {
                    pivots,
                    configuration_changed: false,
                } => write!(
                    f,
                    "the switch/diode mode solver ran off to infinity instead of finding a \
                     consistent set of conducting devices (a ray termination) after \
                     {pivots} pivot(s), without any device having left the all-blocking \
                     configuration it starts from -- so it is that configuration, rather than \
                     one this step moved into, that has no solution"
                ),
                LcpError::RayTermination {
                    pivots,
                    configuration_changed: true,
                } => write!(
                    f,
                    "the switch/diode mode solver ran off to infinity instead of finding a \
                     consistent set of conducting devices (a ray termination) after \
                     {pivots} pivot(s), having already moved at least one device out of the \
                     all-blocking configuration it starts from"
                ),
                LcpError::MaxIterationsExceeded { pivots } => write!(
                    f,
                    "the switch/diode mode solver hit its pivot cap, at {pivots} pivot(s), \
                     without settling on a consistent set of conducting devices"
                ),
                LcpError::NonFiniteInput => write!(
                    f,
                    "the switch/diode mode solver was handed a non-finite value, so the \
                     state it was solving from had already diverged"
                ),
            },
            DaeError::UnknownDiodeInput { name, .. } => write!(
                f,
                "a `kind=ideal_diode` card gives parameters for `{name}`, and the netlist has no \
                 diode element of that name"
            ),
            DaeError::DiodeWithoutParameters { element, .. } => write!(
                f,
                "diode `{element}` has no piecewise-linear parameters: add a card \
                 `{element} kind=ideal_diode g_on=<S> g_off=<S> v_f=<V> v_breakdown=<V> \
                 g_breakdown=<S>` naming it"
            ),
            DaeError::UnknownBlockInput(name) => write!(
                f,
                "a block input names `{name}`, which is not a block or a signal in this netlist"
            ),
            DaeError::AlgebraicLoop { cycle } => write!(
                f,
                "these blocks depend on each other within one timestep: {}",
                cycle.join(" -> ")
            ),
            DaeError::CScript(inner) => write!(f, "{inner}"),
            DaeError::CScriptRequiresCloneForAdaptiveStep { block_name } => write!(
                f,
                "block `{block_name}` is a C-script library that does not export \
                 `cscript_clone`, which an adaptive-step run needs in order to retry a step"
            ),
            DaeError::CScriptRequiresNextSampleHitForVariableSampleTime { block_name } => write!(
                f,
                "block `{block_name}` declares `ts=variable`, so its C-script library must \
                 export `cscript_next_sample_hit` to say when it next wants to be sampled"
            ),
            DaeError::CScriptBuildRecordDisagrees {
                block_name,
                artifact,
                reason,
            } => write!(
                f,
                "block `{block_name}` states with `expect=` the defines `{}` was built with, \
                 and {reason}",
                artifact.display()
            ),
            DaeError::CScriptArityMismatch {
                block_name,
                declared_inputs,
                declared_outputs,
                netlist_inputs,
                netlist_outputs,
            } => {
                fn side(declared: &Option<usize>) -> String {
                    match declared {
                        Some(n) => n.to_string(),
                        None => "(not declared)".to_string(),
                    }
                }
                write!(
                    f,
                    "block `{block_name}`'s C-script library declares {} input(s) and {} \
                     output(s) through `cscript_arity`, but the netlist wires \
                     {netlist_inputs} input(s) and {netlist_outputs} output(s) to it",
                    side(declared_inputs),
                    side(declared_outputs)
                )
            }
            #[cfg(feature = "python")]
            DaeError::PyBlockRequiresNextSampleHitForVariableSampleTime { block_name } => write!(
                f,
                "block `{block_name}` declares `ts=variable`, so its `.py` file must define \
                 `next_sample_hit` to say when it next wants to be sampled"
            ),
            #[cfg(feature = "python")]
            DaeError::PyBlock(inner) => write!(f, "{inner}"),
            DaeError::PythonSupportNotCompiledIn { block_name } => write!(
                f,
                "block `{block_name}` is a Python block, and this build of general-simulator \
                 cannot run one: it was compiled without the optional `python` feature"
            ),
            DaeError::Octave(inner) => write!(f, "{inner}"),
            DaeError::OctBlockMissingRequiredFile {
                block_name,
                expected_path,
            } => write!(
                f,
                "block `{block_name}` needs the file {}, which does not exist",
                expected_path.display()
            ),
            DaeError::OctFunctionResolvesToAnotherFile {
                block_name,
                declared,
                resolved,
            } => write!(
                f,
                "block `{block_name}` names {}, but Octave resolves that function to {resolved}. \
                 Octave searches its whole path and the working directory comes first, so a \
                 `path=` is not a choice of file unless they agree -- refusing rather than \
                 running a file this netlist does not name",
                declared.display()
            ),
            DaeError::OctFunctionFileMissing { block_name, path } => write!(
                f,
                "block `{block_name}` names the file {}, which does not exist. It is refused \
                 rather than run: the function name alone may well resolve somewhere else on \
                 Octave's path, and the run would then compute a complete answer from a file \
                 this netlist never mentioned",
                path.display()
            ),
            DaeError::OctBlockRequiresNextSampleHitForVariableSampleTime { block_name } => write!(
                f,
                "block `{block_name}` declares `ts=variable`, so its own directory must hold a \
                 `<function>_next_sample_hit.m` to say when it next wants to be sampled"
            ),
            DaeError::OctBlockDoesNotSupportAdaptiveStep { block_name } => write!(
                f,
                "block `{block_name}` is an Octave block, whose state lives inside the shared \
                 octave-cli session and cannot be rolled back when an adaptive step is \
                 rejected"
            ),
            DaeError::AdaptiveStepStalled {
                steps_taken,
                t_reached,
                t_final,
            } => write!(
                f,
                "the adaptive step size collapsed: {steps_taken} steps reached only \
                 {t_reached} of the {t_final} asked for",
                t_reached = Seconds::exact(*t_reached),
                t_final = Seconds::exact(*t_final)
            ),
            DaeError::GateTargetNotSig2Voltage {
                gate,
                block,
                found_kind,
            } => write!(
                f,
                "a switch's `gate={gate}` names block `{block}`, which is a `{found_kind}`"
            ),
            DaeError::SourceNotSig2PhysicalConverter {
                source,
                block,
                found_kind,
                ..
            } => write!(
                f,
                "source `{source}` takes its value from block `{block}`, which is a \
                 `{found_kind}`"
            ),
            DaeError::Sig2PhysUsedAsCircuitNode {
                block,
                element,
                node,
            } => write!(
                f,
                "element '{element}' wires node '{node}', but '{block}' is a kind=sig2phys \
                 converter, not a device with terminals -- it has no pins and stamps nothing \
                 into the circuit, so that node would be undriven and silently solve to \
                 V({node}) = 0"
            ),
            DaeError::DuplicateBlockName(name) => {
                write!(f, "two blocks in this netlist are both named `{name}`")
            }
            DaeError::WaveCaptureTooShort {
                block,
                source,
                covered,
                t_final,
            } => write!(
                f,
                "block `{block}` reads `{source}`, which ends at {covered}, but the run \
                 goes to {t_final}. Past its last sample a capture holds its final value, \
                 so the rest of the run would be driven by a flat line -- which is what \
                 `after=error` exists to refuse",
                covered = Seconds::exact(*covered),
                t_final = Seconds::exact(*t_final)
            ),
            DaeError::CheckpointFormat(message) => {
                write!(f, "this checkpoint cannot be read: {message}")
            }
            DaeError::CheckpointIo { path, message } => {
                write!(f, "checkpoint {}: {message}", path.display())
            }
            DaeError::CheckpointDeckMismatch {
                unknowns_in_checkpoint,
                unknowns_in_deck,
            } => write!(
                f,
                "this checkpoint was taken from a different netlist: it holds {} unknown(s) \
                 and this deck has {}",
                unknowns_in_checkpoint.len(),
                unknowns_in_deck.len()
            ),
            DaeError::CheckpointUnsupportedBlock { block, kind } => write!(
                f,
                "block `{block}` is a `{kind}`, whose state this checkpoint format cannot \
                 carry, so this run cannot be resumed"
            ),
            DaeError::BlockInitialConditionLength {
                block,
                expected,
                got,
            } => write!(
                f,
                "block `{block}` holds {expected} state(s), but its `ic=` lists {got}"
            ),
            DaeError::VectorSignalNotSupported { block } => write!(
                f,
                "block `{block}` was handed a vector signal, and it only reads scalars"
            ),
            DaeError::VectorSignalSizeMismatch {
                block,
                expected,
                got,
            } => write!(
                f,
                // `expected: N, got: M` is kept verbatim because that is how the component
                // reference documents this error, generated from `general-mna`'s own
                // `BlockKind` doc comments -- a read-only sibling repository here.
                "block `{block}` was handed a vector signal of the wrong length -- \
                 expected: {expected}, got: {got}"
            ),
            DaeError::NonFiniteDrive { converter, input } => write!(
                f,
                "'{input}' is not a finite number, and it drives the circuit through the \
                 converter `{converter}`, so the run was stopped before solving with it"
            ),
            DaeError::NonFiniteState { unknowns } => {
                let names: Vec<&str> = unknowns.iter().map(String::as_str).collect();
                write!(
                    f,
                    "the solved state is not finite: {} -- the circuit matrix was accepted, \
                     so the solve itself overflowed, usually because a source or a gain is \
                     large enough that an unknown exceeds the floating-point range",
                    were(&names, "NaN or infinite")
                )
            }
            // The inner sentence first, unchanged, then the instant: the failure is still the
            // headline and the location qualifies it. The time is printed to a fixed six
            // significant figures rather than exactly, because a loop's `t` has accumulated
            // one rounding error per step and `0.0005000000000000421` is not an instant anyone
            // can put a marker on. `when.time` on the L4 record carries the full `f64`.
            DaeError::AtStep { at, inner } => {
                let time = Seconds::significant(at.time, 7);
                inner.write_fact(f)?;
                write!(f, " -- at t = {time}, step {}", at.step)?;
                if !at.switches.is_empty() {
                    write!(
                        f,
                        ", {} and {}",
                        were(&at.switches.conducting(), "conducting"),
                        were(&at.switches.blocking(), "blocking")
                    )?;
                }
                Ok(())
            }
        }
    }
}

/// `DSW1 and DSW2 were conducting`, `D1, D2 and D3 were blocking`, `nothing was blocking`.
///
/// Only ever called for a configuration that is not empty, so "nothing" means the producer
/// looked and that side of it was empty — which is itself worth reading, since "nothing was
/// blocking" beside a shorted source is the whole diagnosis.
fn were(names: &[&str], doing: &str) -> String {
    match names {
        [] => format!("nothing was {doing}"),
        [one] => format!("{one} was {doing}"),
        [rest @ .., last] => format!("{} and {last} were {doing}", rest.join(", ")),
    }
}

impl std::error::Error for DaeError {}

#[cfg(test)]
mod located_sentence_tests {
    //! The sentence a located failure reads as. `were` and `Display` are private, and the
    //! configurations below cannot be built from outside this crate, so this is the only place
    //! the three list shapes can be checked.

    use super::*;

    fn configuration(
        gates: &[(&str, GateState)],
        diodes: &[(&str, Segment)],
    ) -> SwitchConfiguration {
        let device = IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0);
        let folded: BTreeMap<String, IdealDiode> = diodes
            .iter()
            .map(|(name, _)| (name.to_string(), device))
            .collect();
        let previous: BTreeMap<String, f64> = diodes
            .iter()
            .map(|(name, _)| (name.to_string(), 0.0))
            .collect();
        let segments = Some(diodes.iter().map(|(_, segment)| *segment).collect());
        SwitchConfiguration::of(
            &gates
                .iter()
                .map(|(name, state)| (name.to_string(), *state))
                .collect(),
            &folded,
            &segments,
            &previous,
        )
    }

    fn sentence(switches: SwitchConfiguration) -> String {
        DaeError::Linear(SingularMatrix { pivot_column: 1 })
            .at_step(SolveLocation::in_configuration(4999, 5e-4, switches))
            .to_string()
    }

    #[test]
    fn one_device_on_a_side_reads_as_one_device() {
        let line = sentence(configuration(
            &[("DSW1", GateState::On)],
            &[("D1", Segment::Leakage)],
        ));
        assert!(
            line.ends_with(
                "at t = 500 us, step 4999, DSW1 was conducting and D1 was \
                            blocking"
            ),
            "{line}"
        );
    }

    #[test]
    fn three_devices_on_a_side_read_as_a_list() {
        let line = sentence(configuration(
            &[("DSW1", GateState::On)],
            &[
                ("D1", Segment::Leakage),
                ("D2", Segment::Leakage),
                ("D3", Segment::Breakdown),
            ],
        ));
        // Breakdown is conduction, in the direction a reader will not expect, so `D3` belongs
        // on the conducting side -- which is exactly why it is worth seeing in a failure.
        assert!(
            line.ends_with("step 4999, D3 and DSW1 were conducting and D1 and D2 were blocking"),
            "{line}"
        );
    }

    #[test]
    fn an_unknown_configuration_ends_the_sentence_at_the_instant() {
        let line = sentence(SwitchConfiguration::unknown());
        assert!(line.ends_with("at t = 500 us, step 4999"), "{line}");
    }
}

/// Solves the DC operating point of a netlist containing linear devices plus any number of
/// `D` (diode) elements, whose piecewise-linear parameters are supplied in `diodes` (keyed by
/// element name) rather than parsed from the netlist — SPICE's `.model` syntax has no notion
/// of this crate's breakdown/leakage/forward segments.
pub fn solve_dc(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
) -> Result<OperatingPoint, DaeError> {
    let statements =
        general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;
    let system = MnaBuilder::new(dialect)
        .build_statements(&statements)
        .map_err(DaeError::Build)?;
    // A single operating point has nothing to reuse.
    let mut caches = SystemCaches::for_system(&system);
    fold_and_solve(
        &mut StepContext::dc(&system, &statements, diodes, &mut caches),
        Scheme::Dc,
        0.0,
    )
}

/// Which implicit integration formula a given step of [`simulate_transient`] uses. Both
/// reduce a descriptor DAE `A x + K dx/dt = B u` to the same linear-solve shape [`solve_dc`]
/// already uses (an effective matrix/RHS folded into the diode LCP unchanged) — see
/// `docs/architecture.md` and each variant's own derivation below.
///
/// Which formula, and the `dt` it is applied over — nothing else. The history each one
/// integrates from (`x_prev`, and the previous step's own diode currents) is the step's, not the
/// formula's, and lives in the [`StepContext`] the scheme is solved against: carrying it here
/// too meant two answers to the same question travelling side by side into `fold_and_solve`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scheme {
    /// `A x = B u` directly (no time derivative at all) — an ordinary DC operating point.
    Dc,
    /// `dx/dt ~= (x_{n+1} - x_n) / dt`, giving `(A + K/dt) x_{n+1} = B u_{n+1} + (K/dt) x_n`.
    /// First-order accurate, but tolerant of an inconsistent `x_prev` (doesn't need `x_prev`
    /// to already satisfy the circuit's algebraic constraints exactly) — this is what makes
    /// it the right choice for the very first transient step, and immediately after a
    /// LCP-resolved mode change (see `Trapezoidal`'s doc comment for why trapezoidal is *not*
    /// safe in either of those cases).
    BackwardEuler { dt: f64 },
    /// Second-order accurate. Derived by summing the DAE at both `t_n` and `t_{n+1}` and using
    /// the trapezoidal relation `x'_n + x'_{n+1} = (2/dt)(x_{n+1} - x_n)` to eliminate the
    /// derivatives entirely:
    ///
    /// ```text
    /// (A/2)(x_n + x_{n+1}) + (K/dt)(x_{n+1} - x_n) = (B/2)(u_n + u_{n+1})
    /// => (A/2 + K/dt) x_{n+1} = (B/2)(u_n + u_{n+1}) + (K/dt - A/2) x_n
    /// ```
    ///
    /// Crucially, `B u` includes each diode's *nonlinear* current, not just the netlist's own
    /// (constant, in this crate's scope) sources — true trapezoidal accuracy requires
    /// averaging that too, not just the linear part. Since the new step's diode current
    /// contributes `(B/2) * raw_Ioff_{n+1}` rather than the full `B * raw_Ioff_{n+1}`, the
    /// LCP fold's per-diode coupling coefficients are scaled by `0.5` for this scheme (see
    /// `fold_and_solve`'s `coupling_scale`) — while the *previous* step's already-known
    /// current contributes its own `(B/2) * raw_Ioff_n` term directly to the effective RHS,
    /// via `prev_diode_raw_ioff`.
    ///
    /// This derivation assumes `x_n` already satisfies the circuit's algebraic constraints
    /// exactly (so that summing the DAE at `t_n` contributes nothing extra beyond
    /// `B u_n - A x_n = 0`) — true right after a [`Scheme::BackwardEuler`] or [`Scheme::Dc`]
    /// step, not true in general starting from an arbitrary `x_initial`. This is the DAE
    /// analog of "trapezoidal needs consistent initial conditions," and is why
    /// [`simulate_transient`] always starts with backward Euler and falls back to it whenever
    /// a diode's resolved segment changes between consecutive steps.
    ///
    /// That "constant, in this crate's scope" assumption about the netlist's own linear
    /// sources held until [`TransientFunction`](general_mna::TransientFunction) support was
    /// added: for a genuinely time-varying `V`/`I` source, `u_n != u_{n+1}` for that source's
    /// own column too, not just for diode currents — `fold_and_solve` evaluates `numeric0.u`
    /// (i.e. `B u_{n+1}`) a second time at `t_n = t_{n+1} - dt` and averages the two, exactly
    /// mirroring the diode-current averaging already described above, rather than silently
    /// reusing the same "constant source" shortcut for a source that no longer is one.
    Trapezoidal { dt: f64 },
}

/// Runs a transient simulation of a netlist containing linear devices (including storage —
/// `C`, `L`) plus any number of `D` diodes, from `t = 0` to `t_final`, starting from
/// `x_initial` (all zero if `None` — the usual "circuit at rest, then a step/DC source turns
/// on at `t = 0`" case used by this crate's own tests). `step` picks fixed or adaptive timing
/// — see [`TimeStep`]/[`AdaptiveConfig`]; `TimeStep::Fixed(dt)` reproduces exactly the fixed-`dt`
/// behavior this function had before `TimeStep` existed.
///
/// Uses [`Scheme::Trapezoidal`] (second-order accurate, matching Xyce/SPICE's own default) for
/// most steps, but falls back to [`Scheme::BackwardEuler`] for the very first step (an
/// arbitrary `x_initial` is not guaranteed to satisfy the circuit's algebraic constraints —
/// trapezoidal needs that) and for any step where a diode's resolved segment (breakdown /
/// leakage / forward) differs from the *previous* step's — the architecture's own sanctioned
/// policy for staying robust across an LCP-resolved mode change (see `docs/architecture.md`).
/// This is a lagging, not predictive, policy: it reacts to the mode change already observed in
/// the previous step's result, rather than trying to foresee this step's mode before solving
/// it — simpler, and sufficient for the well-behaved circuits this crate targets so far.
///
/// No ideal switch/PWM support yet in the transient loop — see this crate's journal for why.
/// The `x` a transient run starts from, in `system.unknowns` order.
///
/// An explicit `x_initial` from the caller always wins — it is the more specific instruction,
/// and several of this crate's own tests hand-build one. Failing that, the netlist's own `ic=`
/// values are honored via [`general_mna::MnaSystem::initial_state`], which *assigns* the
/// declared states — an `ic`-bearing inductor's own branch current, an `ic`-bearing capacitor's
/// node-voltage difference — and leaves every other unknown at rest, without touching the
/// circuit's equations. Failing *that* — the overwhelmingly common case of a netlist with no
/// `ic=` anywhere — the circuit starts from rest, exactly as before.
///
/// A seeded vector is therefore **not** a consistent operating point: the other node voltages
/// and every source's branch current start at zero even where the circuit's algebraic
/// constraints say otherwise. That is fine here, and worth saying out loud rather than leaving
/// for the next reader to rediscover: [`simulate_transient`] already takes its first step with
/// backward Euler precisely because an arbitrary `x_initial` need not satisfy those constraints,
/// and that first step is what re-imposes them. The one thing an inconsistent seed must not do
/// is pass silently, and it does not — `initial_state` reports an assignment that contradicts an
/// equation nothing is left free to satisfy, as [`DaeError::InitialCondition`].
///
/// `values` is built at `t = 0` with every diode at its own off-segment reference slope and zero
/// Norton current, matching how the first real step's `base_values` is built in `solve_step`, so
/// that the consistency check `initial_state` runs sees the same circuit the first step will.
pub(crate) fn resolve_initial_state(
    system: &MnaSystem,
    diodes: &BTreeMap<String, IdealDiode>,
    x_initial: Option<&[f64]>,
) -> Result<Vec<f64>, DaeError> {
    if let Some(x) = x_initial {
        return Ok(x.to_vec());
    }
    let mut values = BTreeMap::new();
    for (name, diode) in diodes {
        values.insert(format!("{name}_G"), diode.g_off);
        values.insert(format!("{name}_Ioff"), 0.0);
    }
    for (name, transient_fn) in system.transient_sources() {
        values.insert(name.clone(), transient_fn.value_at(0.0));
    }
    match system
        .initial_state(&values, general_mna::DEFAULT_INITIAL_STATE_TOLERANCE)
        .map_err(DaeError::InitialCondition)?
    {
        Some(x) => Ok(x),
        None => Ok(vec![0.0; system.order()]),
    }
}

/// Every accepted step of a transient run, collected.
///
/// A thin wrapper over [`simulate_transient_streamed`]. Prefer that one unless
/// the whole run is genuinely needed at once -- see its doc comment for what
/// this one costs on a long run.
pub fn simulate_transient(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    x_initial: Option<&[f64]>,
    t_final: f64,
    step: TimeStep,
) -> Result<Vec<(f64, OperatingPoint)>, DaeError> {
    let mut trace = Vec::new();
    simulate_transient_streamed(
        source,
        dialect,
        diodes,
        x_initial,
        t_final,
        step,
        |t, point| {
            trace.push((t, point.clone()));
            Ok(())
        },
    )?;
    Ok(trace)
}

/// [`simulate_transient`] without the trace: each accepted step is handed to
/// `on_step` and then dropped.
///
/// The collecting form is a thin wrapper over this one and exists for callers
/// that genuinely want the whole run in memory -- tests, and anything that has
/// to look backwards. Nothing that writes a run to a file should:
/// `Vec<(f64, OperatingPoint)>` is the entire simulation plus an allocation per
/// step, so a two-million-step run of a four-unknown deck peaked at 1.36 GB
/// where streaming the same run peaks at 4 MB. What that removes is not a
/// theoretical limit: it is the difference between a long sweep of a plain
/// linear deck running at all and the process dying (#106).
///
/// `on_step` takes the step's time and operating point by reference and may
/// return an error to abort the run. The error propagates unchanged, so a
/// writer's I/O failure stops the simulation instead of being discovered after
/// it has finished.
pub fn simulate_transient_streamed(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    x_initial: Option<&[f64]>,
    t_final: f64,
    step: TimeStep,
    mut on_step: impl FnMut(f64, &OperatingPoint) -> Result<(), DaeError>,
) -> Result<(), DaeError> {
    let statements =
        general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;
    let system = MnaBuilder::new(dialect)
        .build_statements(&statements)
        .map_err(DaeError::Build)?;

    let mut x_prev = resolve_initial_state(&system, diodes, x_initial)?;
    let mut x_prev_prev: Option<Vec<f64>> = None;
    let mut x_prev3: Option<Vec<f64>> = None;
    let mut prev_diode_raw_ioff: BTreeMap<String, f64> = BTreeMap::new();
    let mut prev_segments: Option<Vec<Segment>> = None;
    let mut ringing_cooldown: u32 = 0;
    // Held for as long as this built system is. `a_eff` is the same matrix on most steps and
    // `A`/`K` are the same on all of them; see `SystemCaches` for why both are validated rather
    // than keyed, and why a rebuild must replace this rather than keep it.
    let mut caches = SystemCaches::for_system(&system);

    let mut t = 0.0;

    match step {
        TimeStep::Fixed(dt) => {
            let steps = (t_final / dt).round() as usize;
            for step_index in 0..steps {
                t += dt;
                let fresh_reason = step_index == 0;
                let forced = fresh_reason || ringing_cooldown > 0;
                let (point, used_backward_euler) = step_with_fallback(
                    &mut StepContext {
                        step: Some(step_index),
                        system: &system,
                        statements: &statements,
                        diodes,
                        x_prev: &x_prev,
                        x_prev_prev: x_prev_prev.as_deref(),
                        x_prev3: x_prev3.as_deref(),
                        prev_diode_raw_ioff: &prev_diode_raw_ioff,
                        prev_segments: &prev_segments,
                        extra_values: &NO_BLOCK_OUTPUTS,
                        extra_values_prev: &NO_BLOCK_OUTPUTS,
                        gates: &NO_GATES,
                        caches: &mut caches,
                    },
                    dt,
                    forced,
                    t,
                )?;
                ringing_cooldown =
                    next_ringing_cooldown(ringing_cooldown, used_backward_euler, fresh_reason);

                prev_segments = Some(classify_segments(&point));
                prev_diode_raw_ioff = point
                    .diode_names
                    .iter()
                    .cloned()
                    .zip(point.diode_raw_ioff.iter().copied())
                    .collect();
                x_prev3 = x_prev_prev.replace(std::mem::replace(&mut x_prev, point.x.clone()));
                on_step(t, &point)?;
            }
        }
        TimeStep::Adaptive(config) => {
            let mut dt_next = config.dt_init;
            let mut step_index = 0usize;
            while t < t_final {
                let dt_trial = dt_next.min(t_final - t);
                let fresh_reason = step_index == 0;
                let forced = fresh_reason || ringing_cooldown > 0;
                let (point, used_backward_euler, dt_used, next_dt) = step_control::adaptive_step(
                    &mut StepContext {
                        step: Some(step_index),
                        system: &system,
                        statements: &statements,
                        diodes,
                        x_prev: &x_prev,
                        x_prev_prev: x_prev_prev.as_deref(),
                        x_prev3: x_prev3.as_deref(),
                        prev_diode_raw_ioff: &prev_diode_raw_ioff,
                        prev_segments: &prev_segments,
                        extra_values: &NO_BLOCK_OUTPUTS,
                        extra_values_prev: &NO_BLOCK_OUTPUTS,
                        gates: &NO_GATES,
                        caches: &mut caches,
                    },
                    dt_trial,
                    forced,
                    &config,
                    t,
                )?;
                ringing_cooldown =
                    next_ringing_cooldown(ringing_cooldown, used_backward_euler, fresh_reason);

                t += dt_used;
                dt_next = next_dt;
                prev_segments = Some(classify_segments(&point));
                prev_diode_raw_ioff = point
                    .diode_names
                    .iter()
                    .cloned()
                    .zip(point.diode_raw_ioff.iter().copied())
                    .collect();
                x_prev3 = x_prev_prev.replace(std::mem::replace(&mut x_prev, point.x.clone()));
                on_step(t, &point)?;
                step_index += 1;
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Segment {
    Breakdown,
    Leakage,
    Forward,
}

fn classify_segments(point: &OperatingPoint) -> Vec<Segment> {
    point
        .diode_z
        .iter()
        .map(|&(z1, z2)| {
            if z1 > 1e-9 {
                Segment::Breakdown
            } else if z2 > 1e-9 {
                Segment::Forward
            } else {
                Segment::Leakage
            }
        })
        .collect()
}

/// Detects trapezoidal "ringing": trapezoidal integration is A-stable (bounded) but not
/// L-stable, so a very lightly damped mode (e.g. a switch node left nearly floating during
/// ideal switch dead time, with only tiny leakage conductance) doesn't decay under it — it
/// oscillates at the Nyquist frequency (flipping direction every single step) with roughly
/// constant amplitude instead. Found and root-caused via `general-simulator`'s LLC validation
/// (`crates/dae-runtime/examples/llc_validation.rs`): the switching node's voltage oscillated
/// between roughly +/-3000V for the entire ~200ns ideal switch dead-time window every period, while
/// every other tracked quantity (notably the actual circuit output) stayed smooth and
/// physically reasonable throughout — falling back to backward Euler (which has no such
/// weakness) the instant this is detected fixes it, consistent with backward Euler already
/// being this crate's answer to every other kind of transient stiffness.
///
/// Takes the three most recent accepted states and the trapezoidal trial, and delegates each
/// unknown to [`unknown_is_ringing`]; `None` for either older state (the first two steps of a
/// run) means there is not yet enough history to ask, and the existing unconditional
/// backward-Euler first step plus its cooldown covers that window.
/// Records a ringing catch where something can count it: the `PROBE` line's `ringing=` in a
/// `probe_phases` build, and [`ringing_log`] in this crate's tests. Nothing otherwise.
#[cfg_attr(not(test), allow(unused_variables))]
pub(crate) fn note_ringing(ringing: bool, t: f64) {
    #[cfg(feature = "probe_phases")]
    if ringing {
        probe::RINGING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(test)]
    if ringing {
        ringing_log::push(t);
    }
}

/// The times at which the ringing detector fired on this thread, for this crate's tests.
#[cfg(test)]
pub(crate) mod ringing_log {
    use std::cell::RefCell;
    thread_local!(static TIMES: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) });
    pub fn push(t: f64) {
        TIMES.with(|times| times.borrow_mut().push(t));
    }
    pub fn take() -> Vec<f64> {
        TIMES.with(|times| std::mem::take(&mut *times.borrow_mut()))
    }
}

fn is_ringing(
    x_prev3: Option<&[f64]>,
    x_prev_prev: Option<&[f64]>,
    x_prev: &[f64],
    trial: &[f64],
) -> bool {
    let (Some(x_prev3), Some(x_prev_prev)) = (x_prev3, x_prev_prev) else {
        return false;
    };
    #[cfg(feature = "probe_phases")]
    let _start = std::time::Instant::now();
    let ringing = is_ringing_given_history(x_prev3, x_prev_prev, x_prev, trial);
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::RING_TEST, _start.elapsed());
    ringing
}

fn is_ringing_given_history(
    x_prev3: &[f64],
    x_prev_prev: &[f64],
    x_prev: &[f64],
    trial: &[f64],
) -> bool {
    // The largest unknown anywhere in the four states, computed only once some unknown has
    // passed every other condition: almost every step never needs it.
    let system_scale = std::cell::OnceCell::new();
    let system_scale = || {
        *system_scale.get_or_init(|| {
            [x_prev3, x_prev_prev, x_prev, trial]
                .iter()
                .flat_map(|x| x.iter())
                .fold(0.0f64, |m, v| m.max(v.abs()))
        })
    };
    x_prev3
        .iter()
        .zip(x_prev_prev)
        .zip(x_prev)
        .zip(trial)
        .any(|(((&w, &a), &b), &c)| unknown_is_ringing(w, a, b, c, system_scale))
}

/// One unknown's ringing test, on four consecutive samples `w`, `a`, `b`, `c` (oldest first).
///
/// The signature is on the *increments* $d_1 = a - w$, $d_2 = b - a$, $d_3 = c - b$ rather
/// than on the samples themselves, which is what makes it independent of any DC offset the
/// unknown sits on. Until #116 the test was on the sign of each raw sample, so it only ever
/// saw an oscillation that straddled zero: a switching node ringing $\pm50\text{V}$ about a
/// $400\text{V}$ rail gives three positive samples and was invisible to it however badly it
/// oscillated — and in a converter most nodes sit on a rail, so the floating dead-time node
/// the detector was first written against was the special case, not the general one.
///
/// Three conditions, each ruling out one specific thing that is not ringing:
///
/// - **Two consecutive sign alternations of the increments.** This is why four samples are
///   needed rather than three. A Nyquist mode reverses direction on *every* step, so it
///   alternates for as many increments as one cares to look at; an ordinary turning point of
///   a smooth waveform reverses once and then does not. Three samples give only one
///   alternation and cannot tell the two apart — at a smooth maximum the two increments are
///   also opposed and also nearly equal in magnitude, so no magnitude ratio separates them
///   either, and a three-sample test on increments falls back at every extremum of every
///   oscillating quantity. Measured on the lossless tank in
///   `tests/ringing_about_a_rail.rs`, that costs 69% of the waveform's amplitude over five
///   cycles and reduces the run's convergence order to zero.
/// - **The increments are not shrinking** (each at least 90% of the one before, a tolerance
///   rather than a strict inequality so floating-point noise alone does not reject a
///   borderline case). A physically decaying oscillation also reverses direction every step
///   near its end, but with a shrinking amplitude; not decaying is the entire pathology.
/// - **The oscillation is large relative to the unknown's own scale** (`RELATIVE_FLOOR` of
///   the largest of the four samples). This replaces the absolute `NOISE_FLOOR = 1e-9` the
///   test used before, which was applied to a vector whose rows are volts in one place and
///   amps in another: it discarded a current legitimately living at $10^{-10}\text{A}$ for no
///   reason other than its unit, while doing nothing at all about round-off wobble on a
///   $400\text{V}$ rail — which, being offset-free in the increments, is exactly what the new
///   signature *would* fire on. Relative is the form that excludes the second without
///   excluding the first. $10^{-6}$ sits a long way above a linear solve's own relative
///   error (nearer $10^{-12}$) and a long way below any oscillation worth a fallback.
///
/// - **The oscillation is above what the solve resolves** (`SYSTEM_FLOOR` of the largest
///   unknown anywhere in the four states, `system_scale`). The relative floor above has
///   nothing to stand on when an unknown sits at zero: its own scale is then round-off
///   too, and round-off passes all three conditions. A linear solve's error in any one
///   unknown is bounded relative to the whole solution, not to that unknown, so an
///   oscillation below $10^{-10}\,\lVert x\rVert_\infty$ cannot be told from solve error
///   whatever its unit. #262 measured it on the 304-unknown shielded line: an unknown at
///   $10^{-23}$ alternating in its last bits fired the fallback 7 times on the dense fold and
///   22 times on the sparse one, which rounds differently, so the two runs took different
///   schemes and ended $1.6\times10^{-3}$ apart on a 1 V scale.
///   $10^{-10}$ sits two orders above the $10^{-12}$ relative error of the solve quoted
///   above, and is no limit on real ringing: an oscillation that small next to the largest
///   unknown changes nothing a trapezoidal step gets wrong.
///
/// All three thresholds are dimensionless ratios, so, unlike the floor they replace, none
/// depends on the unknown's unit or on $\Delta t$.
fn unknown_is_ringing(w: f64, a: f64, b: f64, c: f64, system_scale: impl Fn() -> f64) -> bool {
    const RELATIVE_FLOOR: f64 = 1e-6;
    const SYSTEM_FLOOR: f64 = 1e-10;
    let (d1, d2, d3) = (a - w, b - a, c - b);
    if d1 == 0.0 || d2 == 0.0 || d3 == 0.0 {
        return false;
    }
    let alternating = (d1 > 0.0) != (d2 > 0.0) && (d2 > 0.0) != (d3 > 0.0);
    let sustained = d2.abs() >= d1.abs() * 0.9 && d3.abs() >= d2.abs() * 0.9;
    let scale = w.abs().max(a.abs()).max(b.abs()).max(c.abs());
    alternating
        && sustained
        && d2.abs() >= scale * RELATIVE_FLOOR
        && d2.abs() >= system_scale() * SYSTEM_FLOOR
}

/// How many additional steps to keep using backward Euler after a ringing catch, before
/// trusting trapezoidal again. A single corrective backward-Euler step pulls the ringing
/// mode's *value* back to something reasonable, but doesn't fully re-establish it as "settled"
/// in the sense trapezoidal's own derivation needs (see [`Scheme::Trapezoidal`]'s doc comment
/// on consistent initial conditions) — resuming trapezoidal immediately was observed to let a
/// smaller residual oscillation resume and drift to a stale-but-stable wrong plateau, rather
/// than fully recovering. A short cooldown of plain, unconditionally-stable backward-Euler
/// steps lets the correction actually settle first.
const RINGING_COOLDOWN_STEPS: u32 = 3;

/// Applies the [`RINGING_COOLDOWN_STEPS`] policy, in one place because all five transient
/// loops in this crate have to apply it identically (and all five silently did not).
///
/// A backward-Euler step restarts the cooldown unless the only thing that put it on backward
/// Euler was the cooldown itself — which would never let the cooldown end. `fresh_reason` is a
/// reason known *before* solving that is not the cooldown: the first step of a run, or a gate
/// state that just changed. A diode segment change and detected ringing are discovered only
/// after the trapezoidal trial, so they arrive here as `used_backward_euler` with
/// `fresh_reason` false and the cooldown already at zero.
///
/// Restarting the cooldown after a *gate* change, and after the first step, is the correction
/// for the clamp-overshoot bug. Either used to get exactly one backward-Euler step, after
/// which trapezoidal resumed on a switching node whose stiff $R_{on} C_{node}$ mode was not
/// yet settled; being A-stable but not L-stable, trapezoidal then rang on that mode at the
/// Nyquist frequency about the node's own rail — tens of volts past the clamp its conducting
/// body diode is supposed to hold it to, and worse at a smaller step, because the smaller the
/// step the less of that mode the one corrective step removes. The first step is the same
/// situation for the same reason: `x_initial` need not satisfy the circuit's algebraic
/// constraints (see [`Scheme::Trapezoidal`]), and one backward-Euler step does not make it
/// consistent in the stiff modes, only in the slow ones. See `tests/body_diode_clamp.rs`.
pub(crate) fn next_ringing_cooldown(
    cooldown: u32,
    used_backward_euler: bool,
    fresh_reason: bool,
) -> u32 {
    if used_backward_euler && (fresh_reason || cooldown == 0) {
        RINGING_COOLDOWN_STEPS
    } else {
        cooldown.saturating_sub(1)
    }
}

/// Solves one timestep, choosing between [`Scheme::Trapezoidal`] and [`Scheme::BackwardEuler`]
/// the same lagging way [`simulate_transient`] and [`simulate_transient_gated`] both
/// need: `force_backward_euler` covers reasons known *before* solving (the very first step, a
/// gate state that just changed, or an active [`RINGING_COOLDOWN_STEPS`] cooldown); a diode
/// segment change and trapezoidal ringing (see [`is_ringing`]) are only detectable *after*
/// trying trapezoidal, so either one redoes the step with backward Euler. `x_prev_prev` (the
/// state two steps back) is `None` for the first two steps of a run, when ringing can't yet be
/// detected — the existing `force_backward_euler` on the very first step, plus ringing needing
/// at least one full oscillation to show its signature, means this is never a gap in practice.
///
/// Returns `(point, used_backward_euler)` — callers pass the flag to
/// [`next_ringing_cooldown`], which drives a [`RINGING_COOLDOWN_STEPS`]-step cooldown after any
/// backward-Euler fallback (not just a ringing-triggered one — a segment or gate change
/// deserves the same settling courtesy, and not giving a gate change one was a bug).
fn step_with_fallback(
    ctx: &mut StepContext,
    dt: f64,
    force_backward_euler: bool,
    t: f64,
) -> Result<(OperatingPoint, bool), DaeError> {
    if force_backward_euler {
        return fold_and_solve(ctx, Scheme::BackwardEuler { dt }, t).map(|point| (point, true));
    }
    let trial = fold_and_solve(ctx, Scheme::Trapezoidal { dt }, t)?;
    let trial_segments = classify_segments(&trial);
    let segments_changed = Some(&trial_segments) != ctx.prev_segments.as_ref();
    let ringing = is_ringing(ctx.x_prev3, ctx.x_prev_prev, ctx.x_prev, &trial.x);
    note_ringing(ringing, t);
    if segments_changed || ringing {
        fold_and_solve(ctx, Scheme::BackwardEuler { dt }, t).map(|point| (point, true))
    } else {
        Ok((trial, false))
    }
}

/// Solves the DC operating point of a netlist containing linear devices, ordinary `D` diodes
/// (`diodes`), and any number of `IdealSwitch` instances (`ideal_switches`), each with its own known gate
/// state (see [`GateState`], a re-export of `general_mna::SwitchState` — the same concept: an
/// exogenous, externally-decided mode, not something the LCP resolves).
///
/// A gated-on ideal switch is stamped as a plain `r_on` switch (reusing `general-mna`'s existing
/// switch mechanism — every gated-on ideal switch in one call shares `shared_r_on`, matching that
/// mechanism's own single-shared-resistance design; per-instance `Ron` is a possible future
/// extension, not needed yet). A gated-off ideal switch is folded into the LCP exactly like an
/// ordinary diode, using [`IdealSwitch::body_diode_for_drain_source_stamping`] (not `body_diode`
/// directly) — see that method's own doc comment for why: the netlist declares an ideal switch's two
/// terminals in plain SPICE-conventional `(drain, source)` order, and the mirrored curve is
/// what makes evaluating it against those nodes as-declared give the physically correct
/// result. Each ideal switch element must still use device letter `'D'` in the netlist text (not
/// `'M'`) — see this crate's `docs`/journal for why.
pub fn solve_dc_with_ideal_switches(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, (IdealSwitch, GateState)>,
    shared_r_on: f64,
) -> Result<OperatingPoint, DaeError> {
    let statements =
        general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;
    let (system, all_diodes) =
        build_with_ideal_switches(&statements, dialect, diodes, ideal_switches, shared_r_on)?;
    // A single operating point has nothing to reuse.
    let mut caches = SystemCaches::for_system(&system);
    fold_and_solve(
        &mut StepContext::dc(&system, &statements, &all_diodes, &mut caches),
        Scheme::Dc,
        0.0,
    )
}

/// Runs a transient simulation of a netlist containing linear devices, ordinary `D` diodes,
/// and any number of `IdealSwitch` instances whose gate state can vary over time — a PWM driver,
/// unlike [`solve_dc_with_ideal_switches`]'s fixed per-call state. `gate_signal(name, t)` is called
/// once per ideal switch per timestep to get that instance's [`GateState`] at time `t`; the caller
/// owns the PWM logic entirely (duty cycle, frequency, phase — this crate has no opinion).
///
/// Because a gate state change means the *symbolic* `general-mna` system itself must be
/// rebuilt (a switch and a `'D'`-stamped diode are structurally different stamps, not just
/// different numeric values — see `docs/architecture.md`), this rebuilds the system every
/// timestep, unlike [`simulate_transient`]'s single build reused throughout. A documented
/// scope choice, not an oversight: fine for the small circuits this crate targets so far: see
/// this crate's journal for the reasoning and what a future optimization would look like.
///
/// Uses the same trapezoidal-with-backward-Euler-fallback policy as [`simulate_transient`],
/// extended to also force backward Euler on any step where *any* ideal switch's gate state just
/// changed from the previous step — a gate transition is exactly the kind of topology change
/// the architecture's "backward Euler after a mode change" policy exists for, arguably more so
/// than a diode's segment change, since it's a real switching event a PWM converter circuit
/// will trigger constantly.
///
/// The run is a [`TransientRun`] (#189), as for [`run_transient`]; its blocks, gates and
/// optional behaviours do not apply here, since `gate_signal` is what drives the switches.
///
/// # Panics
///
/// If `run.step` is not [`TimeStep::Fixed`], or `run` names blocks, gates, checkpoints or
/// indicators. This engine steps at one fixed `dt` and its gates come from `gate_signal`, so
/// either would be silently ignored, and a run that ignores what its caller asked for is worse
/// than one that refuses it.
pub fn simulate_transient_gated(
    run: TransientRun<'_>,
    gate_signal: impl Fn(&str, f64) -> GateState,
) -> Result<Vec<(f64, OperatingPoint)>, DaeError> {
    let dt = fixed_step_only(&run, "simulate_transient_gated");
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
    let states_at = |t: f64| -> BTreeMap<String, (IdealSwitch, GateState)> {
        ideal_switches
            .iter()
            .map(|(name, m)| (name.clone(), (*m, gate_signal(name, t))))
            .collect()
    };

    let statements =
        general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;
    let (system0, _) =
        build_with_ideal_switches(&statements, dialect, diodes, &states_at(0.0), shared_r_on)?;
    let mut x_prev = resolve_initial_state(&system0, diodes, x_initial)?;
    let mut x_prev_prev: Option<Vec<f64>> = None;
    let mut x_prev3: Option<Vec<f64>> = None;
    let mut prev_diode_raw_ioff: BTreeMap<String, f64> = BTreeMap::new();
    let mut prev_segments: Option<Vec<Segment>> = None;
    let mut prev_gate_states: Option<BTreeMap<String, GateState>> = None;
    let mut ringing_cooldown: u32 = 0;
    // The assembled system, kept across steps.
    //
    // `build_with_ideal_switches` parses nothing -- `statements` is already flattened -- but it
    // re-stamps every element into a fresh `Matrix<Expression>` of order n, and its only input
    // that varies with time is the `GateState` half of `states`. Between two gate edges it
    // therefore produced a system equal to the one before it, hundreds of times over on a PWM
    // run, and that work was thrown away each step.
    // The per-system caches live in this same slot, so replacing the system cannot leave them
    // behind: a stale `EvaluationCache` would serve the previous gate configuration's
    // conductances without erroring. See `SystemCaches`.
    let mut built: Option<(MnaSystem, BTreeMap<String, IdealDiode>, SystemCaches)> = None;

    let steps = (t_final / dt).round() as usize;
    let mut trace = Vec::with_capacity(steps);
    let mut t = 0.0;
    for step_index in 0..steps {
        t += dt;
        let states = states_at(t);
        let gate_states: BTreeMap<String, GateState> = states
            .iter()
            .map(|(name, (_, state))| (name.clone(), *state))
            .collect();
        // A genuine mid-run transition: on the very first step there is no previous gate
        // state to have changed from, and `step_index == 0` already forces that step.
        let gate_changed = prev_gate_states
            .as_ref()
            .is_some_and(|previous| previous != &gate_states);
        let fresh_reason = step_index == 0 || gate_changed;
        let forced = fresh_reason || ringing_cooldown > 0;

        if built.is_none() || gate_changed {
            let (fresh_system, fresh_all_diodes) =
                build_with_ideal_switches(&statements, dialect, diodes, &states, shared_r_on)
                    .map_err(|error| error.at_step(SolveLocation::at(step_index, t)))?;
            let fresh_caches = SystemCaches::for_system(&fresh_system);
            built = Some((fresh_system, fresh_all_diodes, fresh_caches));
        }
        let (system, all_diodes, caches) = built
            .as_mut()
            .expect("built on the first step and on a gate change");
        let system = &*system;
        let all_diodes = &*all_diodes;

        // The cache is checked, not trusted. A stale system does not fail loudly -- it produces
        // a plausible waveform for a circuit the user did not draw, which is the worst failure
        // this crate has. In a debug build the system is rebuilt and compared, so a future
        // input that varies with time without moving a gate is caught here rather than in
        // somebody's results.
        debug_assert!(
            {
                let (fresh, fresh_diodes) =
                    build_with_ideal_switches(&statements, dialect, diodes, &states, shared_r_on)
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
            next_ringing_cooldown(ringing_cooldown, used_backward_euler, fresh_reason);

        prev_segments = Some(classify_segments(&point));
        prev_gate_states = Some(gate_states);
        prev_diode_raw_ioff = point
            .diode_names
            .iter()
            .cloned()
            .zip(point.diode_raw_ioff.iter().copied())
            .collect();
        x_prev3 = x_prev_prev.replace(std::mem::replace(&mut x_prev, point.x.clone()));
        trace.push((t, point));
    }
    Ok(trace)
}

/// [`simulate_transient_gated`] with the run as a parameter list.
#[deprecated(
    since = "0.18.0",
    note = "use `simulate_transient_gated(TransientRun::new(..).with_devices(..), gate_signal)` \
            (#189)"
)]
#[allow(clippy::too_many_arguments)]
pub fn simulate_transient_with_ideal_switches(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, IdealSwitch>,
    gate_signal: impl Fn(&str, f64) -> GateState,
    shared_r_on: f64,
    x_initial: Option<&[f64]>,
    t_final: f64,
    dt: f64,
) -> Result<Vec<(f64, OperatingPoint)>, DaeError> {
    simulate_transient_gated(
        TransientRun::new(source, dialect, t_final, TimeStep::Fixed(dt))
            .with_devices(diodes, ideal_switches)
            .shared_r_on(shared_r_on)
            .x_initial(x_initial),
        gate_signal,
    )
}

/// The fixed `dt` of a run handed to one of the two fixed-step engines whose gates come from a
/// closure, [`simulate_transient_gated`] and [`simulate_closed_loop_run`]. Panics, naming
/// `engine`, on anything in `run` that engine would otherwise ignore.
pub(crate) fn fixed_step_only(run: &TransientRun<'_>, engine: &str) -> f64 {
    let TimeStep::Fixed(dt) = run.step else {
        panic!("{engine} steps at a fixed dt; it was given {:?}", run.step);
    };
    assert!(
        run.blocks.is_empty() && run.gates.is_empty(),
        "{engine} drives its switches from a closure; it was given blocks or gates, which only \
         `run_transient` reads"
    );
    assert!(
        run.checkpoints.resume.is_none()
            && run.checkpoints.every.is_none()
            && !run.checkpoints.final_snapshot
            && run.indicators.clamped.is_empty(),
        "{engine} has no checkpoints and no indicators; only `run_transient` does"
    );
    dt
}

fn build_with_ideal_switches(
    statements: &[Statement],
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, (IdealSwitch, GateState)>,
    shared_r_on: f64,
) -> Result<(MnaSystem, BTreeMap<String, IdealDiode>), DaeError> {
    let mut options = BuildOptions {
        on_resistance: Expression::Constant(shared_r_on),
        ..BuildOptions::default()
    };

    let mut all_diodes = diodes.clone();
    for (name, (switch, state)) in ideal_switches {
        match state {
            GateState::On => options.set_switch(name, GateState::On),
            GateState::Off => {
                all_diodes.insert(name.clone(), switch.body_diode_for_drain_source_stamping());
            }
        }
    }

    let system = MnaBuilder::with_options(dialect, options)
        .build_statements(statements)
        .map_err(DaeError::Build)?;
    Ok((system, all_diodes))
}

#[cfg(feature = "probe_phases")]
pub mod probe {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub static EVAL: AtomicU64 = AtomicU64::new(0);
    pub static FACTOR: AtomicU64 = AtomicU64::new(0);
    pub static SOLVE: AtomicU64 = AtomicU64::new(0);
    pub static SUBST: AtomicU64 = AtomicU64::new(0);
    pub static LOOKUP: AtomicU64 = AtomicU64::new(0);
    pub static X0: AtomicU64 = AtomicU64::new(0);
    pub static MBUILD: AtomicU64 = AtomicU64::new(0);
    pub static LCP: AtomicU64 = AtomicU64::new(0);
    pub static AEFF: AtomicU64 = AtomicU64::new(0);
    /// The non-finite-state check at the end of the fold (#199), outside `SOLVE`.
    pub static FINITE: AtomicU64 = AtomicU64::new(0);
    /// The per-accepted-step check for a block sampled faster than the step (#183). Outside
    /// the fold, so outside `TOTAL`.
    pub static PERIOD: AtomicU64 = AtomicU64::new(0);
    /// The CLI's per-accepted-step watch for a duty outside [0, 1] or a table read outside its
    /// points (general-simulator#63). Outside the fold, so outside `TOTAL`.
    pub static RANGE: AtomicU64 = AtomicU64::new(0);
    /// One evaluation of the block graph on the fixed-step path, which is where a block's
    /// `clamped(NAME)` indicator is computed (general-simulator#63). Outside the fold, so
    /// outside `TOTAL`.
    pub static BLOCKS: AtomicU64 = AtomicU64::new(0);
    pub static TOTAL: AtomicU64 = AtomicU64::new(0);
    /// Ringing catches: a count, not a time.
    pub static RINGING: AtomicU64 = AtomicU64::new(0);
    /// Time in the ringing test itself.
    pub static RING_TEST: AtomicU64 = AtomicU64::new(0);
    /// `GSIM_PROBE_FORCE_DENSE=1` keeps a system above general-mna's crossover on the dense
    /// fold, so one probe binary can time both paths on one deck (general-mna#83).
    pub fn force_dense() -> bool {
        static FORCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *FORCE.get_or_init(|| std::env::var_os("GSIM_PROBE_FORCE_DENSE").is_some())
    }

    pub fn add(c: &AtomicU64, d: std::time::Duration) {
        c.fetch_add(d.as_nanos() as u64, Ordering::Relaxed);
    }
    pub fn report() {
        let g = |c: &AtomicU64| c.load(Ordering::Relaxed) as f64 / 1e9;
        eprintln!(
            "PROBE eval={:.2} aeff={:.2} factor={:.2} subst={:.2} lookup={:.2} x0={:.2} mbuild={:.2} lcp={:.2} finite={:.4} period={:.4} range={:.4} blocks={:.4} ring_test={:.4} ringing={} | solve_region={:.2} fold={:.2}",
            g(&EVAL),
            g(&AEFF),
            g(&FACTOR),
            g(&SUBST),
            g(&LOOKUP),
            g(&X0),
            g(&MBUILD),
            g(&LCP),
            g(&FINITE),
            g(&PERIOD),
            g(&RANGE),
            g(&BLOCKS),
            g(&RING_TEST),
            RINGING.load(Ordering::Relaxed),
            g(&SOLVE),
            g(&TOTAL)
        );
    }
}

/// Solves one `scheme` of one step of `ctx`, at time `t`, and locates any failure at that step.
///
/// # Why the location is attached here
///
/// This is the one function in the crate that knows, at once, every part of the answer to
/// *where did the solver give up*: the step index and the gate commands from [`StepContext`],
/// the instant from its own `t`, and the devices and their last resolved segments from the
/// build it is folding. The failures themselves are raised a layer down, by code that is
/// handed a matrix or a tableau and should not know which run it is serving — so each of them
/// is wrapped once, here, by [`DaeError::at_step`].
///
/// Wrapping the call rather than each `?` inside it is deliberate: a failure from a code path
/// added later is located too, without anybody remembering to locate it. The configuration is
/// built only on the error path.
/// The step matrix a fold factors: dense below general-mna's crossover order, sparse from it.
enum StepMatrix {
    Dense(general_mna::Matrix<f64>),
    Sparse(general_mna::SparseMatrix),
}

/// The factorisation the fold substitutes through, whichever path produced it.
enum Solver<'a> {
    Dense(&'a general_mna::Factored),
    Sparse(&'a general_mna::StepFactor),
}

impl Solver<'_> {
    fn solve(&self, b: &[f64]) -> Option<Vec<f64>> {
        match self {
            Solver::Dense(f) => f.solve(b),
            Solver::Sparse(f) => f.solve(b),
        }
    }

    /// Every column of `rhs`, solved: `Factored::solve_matrix` on the dense fold, one
    /// substitution per column on the sparse one.
    fn solve_columns(&self, rhs: &general_mna::Matrix<f64>) -> Option<general_mna::Matrix<f64>> {
        match self {
            Solver::Dense(f) => f.solve_matrix(rhs),
            Solver::Sparse(f) => {
                let n = f.order();
                let mut out = general_mna::Matrix::filled(n, rhs.cols(), 0.0);
                let (mut column, mut solved) = (vec![0.0; n], vec![0.0; n]);
                for col in 0..rhs.cols() {
                    for row in 0..n {
                        column[row] = rhs[(row, col)];
                    }
                    f.solve_into(&column, &mut solved)?;
                    for row in 0..n {
                        out[(row, col)] = solved[row];
                    }
                }
                Some(out)
            }
        }
    }
}

/// The sparse fold's step matrix and the part of its right-hand side that does not depend on
/// this step's diode currents (general-mna#83): what the dense arms of `fold_and_solve` build,
/// through general-mna's sparse matrix type rather than all `n^2` cells.
///
/// `A` and `K` are read out of the evaluation cache's held dense matrices, which are evaluated
/// once and validated every step, so a step pays `O(nnz)` here and re-evaluates nothing. Each
/// entry of the step matrix is the dense arm's own expression for that cell (`a + k/dt`,
/// `a/2 + k/dt`), so the matrix is the dense one, entry for entry. The products with `x_prev`
/// are summed by column rather than by row, which rounds differently; above the crossover no
/// bit-identity is promised (GOTCHA-003 in general-mna).
///
/// Nothing here knows how the matrix is stored or factored: that is general-mna's, behind
/// `factor_step`, so a different factorisation can replace its own without touching this.
fn sparse_step(
    pattern: &mut Option<std::sync::Arc<general_mna::SparsePattern>>,
    system: &general_mna::MnaSystem,
    numeric: &general_mna::NumericView<'_>,
    scheme: Scheme,
    x_prev: &[f64],
    u_prev: &[f64],
) -> (StepMatrix, Vec<f64>, f64) {
    use general_mna::SparseMatrix;
    if !pattern.as_ref().is_some_and(|p| p.is_for(system)) {
        *pattern = Some(general_mna::SparsePattern::of(system));
    }
    let pattern = pattern.as_ref().expect("built above");
    let a = SparseMatrix::gather(std::sync::Arc::clone(pattern), numeric.a);
    let k = SparseMatrix::gather(std::sync::Arc::clone(pattern), numeric.k);
    let (a_eff, u_eff, coupling_scale) = match scheme {
        Scheme::Dc => (a, numeric.u.to_vec(), 1.0),
        Scheme::BackwardEuler { dt } => {
            let k_x = k.mul_vec(x_prev);
            let u_eff = numeric
                .u
                .iter()
                .zip(&k_x)
                .map(|(u, kx)| u + kx / dt)
                .collect();
            (
                SparseMatrix::zip_with(&a, &k, |a, k| a + k / dt),
                u_eff,
                1.0,
            )
        }
        Scheme::Trapezoidal { dt } => {
            let (k_x, a_x) = (k.mul_vec(x_prev), a.mul_vec(x_prev));
            let u_eff = (0..numeric.u.len())
                .map(|row| (numeric.u[row] + u_prev[row]) / 2.0 + k_x[row] / dt - a_x[row] / 2.0)
                .collect();
            (
                SparseMatrix::zip_with(&a, &k, |a, k| a / 2.0 + k / dt),
                u_eff,
                0.5,
            )
        }
    };
    (StepMatrix::Sparse(a_eff), u_eff, coupling_scale)
}

fn fold_and_solve(
    ctx: &mut StepContext,
    scheme: Scheme,
    t: f64,
) -> Result<OperatingPoint, DaeError> {
    match fold_and_solve_unlocated(ctx, scheme, t) {
        Ok(point) => Ok(point),
        // No step, no location: a single operating point has no instant to report, and
        // `t = 0, step = 0` would be a fabricated one a consumer could not tell from a run
        // that failed on its first step.
        Err(error) => match ctx.step {
            None => Err(error),
            Some(step) => {
                let at = SolveLocation::in_configuration(step, t, ctx.switch_configuration());
                Err(error.at_step(at))
            }
        },
    }
}

/// The fold itself: see [`fold_and_solve`], which is this with the failing step attached.
///
/// The step's whole context arrives as [`StepContext`] rather than as the eight arguments this
/// took before #180 — see that type's own module for why. The names below are the context's own
/// fields, read out once here so that the fold itself reads the same as it always has.
fn fold_and_solve_unlocated(
    ctx: &mut StepContext,
    scheme: Scheme,
    t: f64,
) -> Result<OperatingPoint, DaeError> {
    let system = ctx.system;
    let statements = ctx.statements;
    let diodes = ctx.diodes;
    let x_prev = ctx.x_prev;
    let prev_diode_raw_ioff = ctx.prev_diode_raw_ioff;
    let extra_values = ctx.extra_values;
    let extra_values_prev = ctx.extra_values_prev;
    let caches = &mut *ctx.caches;
    #[cfg(feature = "probe_phases")]
    let _fold_start = std::time::Instant::now();
    // Each device's input column and terminal unknowns, derived on the first fold against this
    // system and read from here on every fold after it. Before #179 all of it — including a
    // whole `diode_nodes` `BTreeMap`, rebuilt from the statement list on every fold and twice
    // per adaptive attempt — was re-derived from strings per step, to learn the same integers
    // the step before had learnt. The table is a field of the caches and validates itself
    // against the system and device set it is handed, so a rebuilt system gets a rebuilt table
    // whether or not the caller remembered to reset its caches (see `SystemCaches` and
    // `DeviceTable`).
    #[cfg(feature = "probe_phases")]
    let _lookup_start = std::time::Instant::now();
    let topology::Devices {
        entries: devices,
        unknowns: unknown_names,
        names: device_names,
    } = caches
        .devices
        .get_or_build(system, statements, diodes)
        .map_err(
            |topology::UnknownDiodeInput(name)| DaeError::UnknownDiodeInput { name, line: None },
        )?;
    // `probe::LOOKUP` still times index derivation, but it now times all of it rather than the
    // two `node_index` scans alone, and it is a hit on every fold but the first per system.
    // A run's `lookup=` is therefore what the whole table cost for the whole run.
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::LOOKUP, _lookup_start.elapsed());
    let order = system.order();

    // Fix every diode's conductance at its canonical reference slope and its Norton current at
    // zero: this is the "A0"/"u0" the whole LCP fold above is built on. Also supply every
    // time-varying V/I source's own current value at `t` -- `system.transient_sources` is
    // empty for a netlist with no `SIN`/`PULSE`/`EXP`/`PWL`/`SFFM` source, so this is a no-op
    // for every existing (plain, static-source) netlist. `t=0.0` for `Scheme::Dc` matches
    // standard SPICE convention (a DC operating point uses a transient source's own value at
    // time zero, not its DC-only fallback, when no separate `DC` value was given). `extra_values`
    // is this step's full block-graph output map (empty for every caller with no block graph at
    // all) -- `system.evaluate` only ever substitutes a symbol actually present in an
    // expression tree, so passing every block's output here unconditionally is harmless; the
    // *only* symbols that can legitimately appear this way are a `BlockKind::Sig2Phys`
    // converter's own name, since `run_transient` already
    // rejects any other block name appearing as a bare V/I source literal before any step runs
    // (see `DaeError::SourceNotSig2PhysicalConverter`).
    let mut base_values = BTreeMap::new();
    for (name, diode) in diodes {
        base_values.insert(format!("{name}_G"), diode.g_off);
        base_values.insert(format!("{name}_Ioff"), 0.0);
    }
    for (name, transient_fn) in system.transient_sources() {
        base_values.insert(name.clone(), transient_fn.value_at(t));
    }
    for (name, value) in extra_values {
        base_values.insert(name.clone(), *value);
    }
    // A trapezoidal step's sources at `t - dt`, evaluated *before* this step's own system: the
    // view `evaluate_cached_view` returns below borrows `caches.evaluations` until the fold is
    // done with it, so nothing after it can use that cache (general-mna#117).
    //
    // Needed only when something moves between steps: a time-varying source (its value at
    // `t - dt`) or a block graph (the previous step's sampled outputs, zero-order held). With
    // neither, u_n == u_{n+1} and `numeric0.u` is used for both, below.
    //
    // `evaluate_u`, not `evaluate`: only `u` is read, and `evaluate` would also walk both
    // `order x order` expression matrices to build an `A` and a `K` that are discarded. That
    // second full evaluation once measured as the largest single phase of a transient run.
    // Timed under `aeff`, where it was before it moved here, so that phase stays comparable.
    #[cfg(feature = "probe_phases")]
    let _uprev_start = std::time::Instant::now();
    let u_prev_needed = matches!(scheme, Scheme::Trapezoidal { .. })
        && !(system.transient_sources().is_empty() && extra_values_prev.is_empty());
    if let (true, Scheme::Trapezoidal { dt }) = (u_prev_needed, scheme) {
        let mut base_values_prev = base_values.clone();
        for (name, transient_fn) in system.transient_sources() {
            base_values_prev.insert(name.clone(), transient_fn.value_at(t - dt));
        }
        for (name, value) in extra_values_prev {
            base_values_prev.insert(name.clone(), *value);
        }
        system
            .evaluate_u_cached_into(
                &base_values_prev,
                &mut caches.evaluations,
                &mut caches.u_prev,
            )
            .map_err(DaeError::Evaluate)?;
    }
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::AEFF, _uprev_start.elapsed());
    #[cfg(feature = "probe_phases")]
    let _eval_start = std::time::Instant::now();
    // `A` and `K` are conductances: component values and the diodes' pinned reference slopes.
    // Nothing in them moves between steps, while the sources move every step, so re-evaluating
    // them walked two `order x order` fields of expression trees per step to reproduce exactly
    // what the step before produced. The cache validates against the symbols those two matrices
    // actually read rather than assuming which inputs vary.
    //
    // Borrowed from the cache rather than copied out of it (general-mna#117): on a step the
    // cache answers, `evaluate_cached_into` copied the held `A` and `K` into a buffer of ours
    // (#223) and compared the names; this copies nothing and allocates nothing.
    let numeric0 = system
        .evaluate_cached_view(&base_values, &mut caches.evaluations)
        .map_err(DaeError::Evaluate)?;
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::EVAL, _eval_start.elapsed());
    #[cfg(feature = "probe_phases")]
    let _aeff_start = std::time::Instant::now();

    // a_eff/u_eff_base: the effective matrix and the part of the effective RHS that doesn't
    // depend on this step's own diode currents (those are added per-diode below, since
    // Trapezoidal's history term needs each diode's own B column). coupling_scale multiplies
    // how much *this* step's resolved diode current contributes to x/V — see Scheme::Trapezoidal.
    // From general-mna's measured crossover on, the step matrix is assembled and factored
    // sparse (general-mna#83); below it, everything from here to the factorisation is the
    // dense code it always was, so a deck of today's sizes produces the same bits.
    let sparse_path = order >= general_mna::SPARSE_CROSSOVER_ORDER && !caches.sparse.force_dense;
    let (a_eff, u_eff_base, coupling_scale): (StepMatrix, Vec<f64>, f64) = if sparse_path {
        let u_prev: &[f64] = if u_prev_needed {
            &caches.u_prev
        } else {
            numeric0.u
        };
        sparse_step(
            &mut caches.sparse.pattern,
            system,
            &numeric0,
            scheme,
            x_prev,
            u_prev,
        )
    } else {
        let (a_eff, u_eff_base, coupling_scale): (general_mna::Matrix<f64>, Vec<f64>, f64) =
            match scheme {
                Scheme::Dc => (numeric0.a.clone(), numeric0.u.to_vec(), 1.0),
                Scheme::BackwardEuler { dt } => {
                    // Written over the flat row-major slices rather than with `[(row, col)]`.
                    // `Matrix`'s `Index` asserts both subscripts on every access, so the subscripted
                    // form paid two comparisons and a branch per element and could not vectorise --
                    // and this is `order^2` elements on every step of the run.
                    //
                    // The division stays per element rather than being hoisted into one reciprocal
                    // and a multiply. Hoisting it measured as nothing here and is not the same
                    // arithmetic: `k * (1/dt)` rounds twice where `k / dt` rounds once, so it would
                    // move results in the last bits for no gain.
                    let mut a_eff = numeric0.a.clone();
                    for (a, k) in a_eff
                        .as_mut_slice()
                        .iter_mut()
                        .zip(numeric0.k.as_slice().iter())
                    {
                        *a += k / dt;
                    }
                    let k_rows = numeric0.k.as_slice();
                    let u_eff: Vec<f64> = (0..order)
                        .map(|row| {
                            let k_row = &k_rows[row * order..row * order + order];
                            let k_x: f64 =
                                k_row.iter().zip(x_prev.iter()).map(|(k, x)| k * x).sum();
                            numeric0.u[row] + k_x / dt
                        })
                        .collect();
                    (a_eff, u_eff, 1.0)
                }
                Scheme::Trapezoidal { dt } => {
                    // Flat slices, per-element division, for the reasons in the backward-Euler
                    // arm above.
                    let mut a_eff = numeric0.a.clone();
                    for (a, k) in a_eff
                        .as_mut_slice()
                        .iter_mut()
                        .zip(numeric0.k.as_slice().iter())
                    {
                        *a = *a / 2.0 + k / dt;
                    }
                    // True trapezoidal RHS uses (B/2)*(u_n + u_{n+1}), not B*u_{n+1} alone (see
                    // Scheme::Trapezoidal's own doc comment) -- correct as-is only because every
                    // netlist source was constant (u_n == u_{n+1}) until time-varying sources
                    // existed. `u_prev`, evaluated above before this step's own system, holds the
                    // netlist's own linear sources at `t - dt` for a `TransientFunction` source (an
                    // analytic, re-evaluatable function of time), with `extra_values_prev` (the
                    // *previous* step's already-computed block outputs -- a block-driven source has
                    // no analytic form to re-evaluate, only the discrete sample already used last
                    // step, zero-order-held for that step, exactly the sampled-data convention this
                    // whole block graph uses) for a `Sig2Phys`-driven one. With neither,
                    // `numeric0.u` stands for both, since u_n == u_{n+1} trivially and a second
                    // evaluation would be pure overhead.
                    let u_prev: &[f64] = if u_prev_needed {
                        &caches.u_prev
                    } else {
                        numeric0.u
                    };
                    // Row slices rather than `[(row, col)]`, as in the backward-Euler arm: two
                    // `order x order` passes per step, each a dot product against `x_prev`.
                    let k_rows = numeric0.k.as_slice();
                    let a_rows = numeric0.a.as_slice();
                    let u_eff: Vec<f64> = (0..order)
                        .map(|row| {
                            let span = row * order..row * order + order;
                            let k_x: f64 = k_rows[span.clone()]
                                .iter()
                                .zip(x_prev.iter())
                                .map(|(k, x)| k * x)
                                .sum();
                            let a_x: f64 = a_rows[span]
                                .iter()
                                .zip(x_prev.iter())
                                .map(|(a, x)| a * x)
                                .sum();
                            (numeric0.u[row] + u_prev[row]) / 2.0 + k_x / dt - a_x / 2.0
                        })
                        .collect();
                    (a_eff, u_eff, 0.5)
                }
            };
        (StepMatrix::Dense(a_eff), u_eff_base, coupling_scale)
    };

    struct DiodeInfo {
        canonical: pwl_devices::IdealDiodeCanonical,
        p: Option<usize>,
        n: Option<usize>,
        w: Vec<f64>,
    }

    let mut u_eff = u_eff_base;
    let mut infos = Vec::with_capacity(diodes.len());
    // One elimination for the whole fold. `a_eff` is built above and never touched again, and
    // every column below is solved against it: `d` of them, one per piecewise-linear device,
    // plus the operating point at the end. Eliminating per column rediscovered the same pivots
    // and multipliers `d + 1` times for a matrix that had not changed between them.
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::AEFF, _aeff_start.elapsed());
    #[cfg(feature = "probe_phases")]
    let _factor_start = std::time::Instant::now();
    let refused = |failure| match failure {
        FactorFailure::Singular(singular) => DaeError::Linear(singular),
        // `a_eff`'s columns are the system's unknowns, in order -- partial pivoting swaps rows,
        // never columns -- so the column names the unknown. The fallback cannot be reached for
        // that reason, and is a name rather than a panic so a failure stays a failure.
        FactorFailure::NonFinite(NonFiniteEntry { column, row }) => DaeError::NonFiniteMatrix {
            column,
            row,
            unknown: system
                .unknowns()
                .get(column)
                .cloned()
                .unwrap_or_else(|| format!("column {column}")),
        },
    };
    let factored = match &a_eff {
        StepMatrix::Dense(a_eff) => Solver::Dense(caches.factors.factor(a_eff).map_err(refused)?),
        StepMatrix::Sparse(a_eff) => {
            Solver::Sparse(caches.sparse.factors.factor(a_eff).map_err(refused)?)
        }
    };
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::FACTOR, _factor_start.elapsed());
    #[cfg(feature = "probe_phases")]
    let _solve_start = std::time::Instant::now();
    // Hoisted out of the loop below, which runs `d` times per step and on every step of the
    // run. Each iteration used to allocate two vectors of `order`: this one for the column it
    // reads out of `numeric0.b`, and one inside `solve` for the answer. At a dozen devices and
    // 200,000 steps that is millions of allocations, and this half of them were read once and
    // dropped. The answer's own vector cannot be hoisted the same way -- `infos` keeps it -- but
    // `solve_into` at least writes it without allocating a second one to copy from.
    // Every device's input column of `B`, solved in one call against the one factorisation
    // (general-mna#96's `solve_matrix`, general-simulator#198). Each column is substituted
    // exactly as a single solve would, so the answers are the same bits.
    let mut columns = general_mna::Matrix::filled(order, devices.len(), 0.0);
    for (j, indices) in devices.iter().enumerate() {
        for row in 0..order {
            columns[(row, j)] = numeric0.b[(row, indices.input_column)];
        }
    }
    #[cfg(feature = "probe_phases")]
    let _subst_start = std::time::Instant::now();
    let solved = factored
        .solve_columns(&columns)
        .expect("the columns have the order the factorisation was built from");
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::SUBST, _subst_start.elapsed());
    // Zipped rather than indexed: both sides are the same `diodes` map in the same
    // `BTreeMap` order, the table having been built by walking its keys.
    for (j, ((name, diode), indices)) in diodes.iter().zip(devices).enumerate() {
        debug_assert_eq!(
            name, &indices.name,
            "the device table is out of step with the diodes map it was built from"
        );
        // Trapezoidal history: the previous step's already-known diode current contributes
        // its own (B/2)*raw_Ioff_n term to this step's effective RHS directly (only this
        // step's *new* current needs the LCP-fold coupling_scale treatment below).
        if let Scheme::Trapezoidal { .. } = scheme {
            if let Some(&prev_ioff) = prev_diode_raw_ioff.get(name) {
                for row in 0..order {
                    u_eff[row] += 0.5 * columns[(row, j)] * prev_ioff;
                }
            }
        }
        infos.push(DiodeInfo {
            canonical: diode.canonical(),
            p: indices.positive,
            n: indices.negative,
            w: (0..order).map(|row| solved[(row, j)]).collect(),
        });
    }

    #[cfg(feature = "probe_phases")]
    let _x0_start = std::time::Instant::now();
    let x0 = factored
        .solve(&u_eff)
        .expect("the column has the order the factorisation was built from");
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::X0, _x0_start.elapsed());

    #[cfg(feature = "probe_phases")]
    let _mbuild_start = std::time::Instant::now();
    let get = |x: &[f64], index: Option<usize>| index.map(|i| x[i]).unwrap_or(0.0);

    let n_diodes = infos.len();
    let v0: Vec<f64> = infos
        .iter()
        .map(|d| get(&x0, d.p) - get(&x0, d.n))
        .collect();
    // gamma[k][j] = w_j[p_k] - w_j[n_k]: how much diode j's unit raw current moves diode k's
    // own terminal voltage (the diagonal, gamma[k][k], is the self term; everything else is
    // genuine cross-coupling through the shared linear network).
    let gamma: Vec<Vec<f64>> = infos
        .iter()
        .map(|k| {
            infos
                .iter()
                .map(|j| get(&j.w, k.p) - get(&j.w, k.n))
                .collect()
        })
        .collect();

    let dim = 2 * n_diodes;
    let mut m = vec![vec![0.0; dim]; dim];
    let mut q = vec![0.0; dim];
    for k in 0..n_diodes {
        let row_w1 = 2 * k;
        q[row_w1] = v0[k] - infos[k].canonical.v_breakdown;
        for (j, info_j) in infos.iter().enumerate() {
            m[row_w1][2 * j] += -gamma[k][j] * info_j.canonical.delta_br * coupling_scale;
            m[row_w1][2 * j + 1] += gamma[k][j] * info_j.canonical.delta_on * coupling_scale;
        }
        m[row_w1][2 * k] += 1.0;

        let row_w2 = 2 * k + 1;
        q[row_w2] = infos[k].canonical.v_f - v0[k];
        for (j, info_j) in infos.iter().enumerate() {
            m[row_w2][2 * j] += gamma[k][j] * info_j.canonical.delta_br * coupling_scale;
            m[row_w2][2 * j + 1] += -gamma[k][j] * info_j.canonical.delta_on * coupling_scale;
        }
        m[row_w2][2 * k + 1] += 1.0;
    }

    #[cfg(feature = "probe_phases")]
    probe::add(&probe::MBUILD, _mbuild_start.elapsed());

    #[cfg(feature = "probe_phases")]
    let _lcp_start = std::time::Instant::now();
    // The previous step's active set, offered as a hypothesis. `solve_warm` solves for it
    // directly and accepts the result only if it satisfies every condition of the LCP on the
    // full problem; anything else falls back to Lemke, unmodified, from its own starting basis.
    let sol =
        lcp_solver::solve_warm(&m, &q, caches.previous_z.as_deref()).map_err(DaeError::Lcp)?;
    // Copied into the held buffer rather than cloned into a new one: this runs on every step
    // of the run, and the allocation showed up against the LCP time it saves on a small circuit.
    match &mut caches.previous_z {
        Some(held) if held.len() == sol.z.len() => held.copy_from_slice(&sol.z),
        slot => *slot = Some(sol.z.clone()),
    }
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::LCP, _lcp_start.elapsed());

    let mut x = x0;
    let mut diode_z = Vec::with_capacity(n_diodes);
    let mut diode_raw_ioff = Vec::with_capacity(n_diodes);
    for (k, info) in infos.iter().enumerate() {
        let z1 = sol.z[2 * k];
        let z2 = sol.z[2 * k + 1];
        // True (unscaled) physical current, used for reporting and as the next step's
        // trapezoidal history — NOT the same as how much it moves x this step (that's scaled
        // by coupling_scale, since only half of it entered the effective RHS above).
        let raw_ioff = info.canonical.delta_on * z2 - info.canonical.delta_br * z1;
        let x_contribution = raw_ioff * coupling_scale;
        for (xi, wi) in x.iter_mut().zip(info.w.iter()) {
            *xi += wi * x_contribution;
        }
        diode_z.push((z1, z2));
        diode_raw_ioff.push(raw_ioff);
    }

    #[cfg(feature = "probe_phases")]
    probe::add(&probe::SOLVE, _solve_start.elapsed());

    // A state that is not finite is a failure, not a result (#199). Here, at the end of the
    // fold, so that `fold_and_solve` locates it like every other failure; and on `x` alone,
    // because every other output of the step -- the diode currents included -- has already
    // been added into it, so a non-finite one of those shows up here too. One pass of `order`
    // comparisons per fold; the names are only collected on the failing path.
    #[cfg(feature = "probe_phases")]
    let _finite_start = std::time::Instant::now();
    let all_finite = x.iter().all(|value| value.is_finite());
    #[cfg(feature = "probe_phases")]
    probe::add(&probe::FINITE, _finite_start.elapsed());
    if !all_finite {
        return Err(DaeError::NonFiniteState {
            unknowns: system
                .unknowns()
                .iter()
                .zip(&x)
                .filter(|(_, value)| !value.is_finite())
                .map(|(name, _)| name.clone())
                .collect(),
        });
    }

    #[cfg(feature = "probe_phases")]
    probe::add(&probe::TOTAL, _fold_start.elapsed());
    Ok(OperatingPoint {
        // Both name lists are the device table's, shared rather than copied: they are fixed for
        // a built system, and before #192 every fold allocated `order + d` strings to say so.
        unknowns: Arc::clone(unknown_names),
        x,
        // The table's own names, in its own order — which is `infos`' order, both being
        // `diodes`' order.
        diode_names: Arc::clone(device_names),
        diode_z,
        diode_raw_ioff,
        scheme,
    })
}

#[cfg(test)]
mod scheme_tests {
    //! `Scheme` and `fold_and_solve` are private, so the convergence-rate check that proves
    //! trapezoidal is actually second-order (not just "still passes at the same tolerance")
    //! has to live here rather than in `tests/`.
    use super::*;

    enum Kind {
        BackwardEuler,
        /// Trapezoidal for every step after the first (which is always backward Euler, for a
        /// consistent `x0` — matching `simulate_transient`'s own policy).
        Trapezoidal,
    }

    /// Runs the same RC circuit as `tests/transient.rs`'s
    /// `rc_charging_matches_closed_form_exponential` (`Vc(t) = 5*(1-e^-t)`) with a single
    /// scheme throughout, and returns the error against the closed-form solution at `t_final`.
    fn rc_final_error(kind: &Kind, dt: f64, t_final: f64) -> f64 {
        let source = "V1 a 0 5\nR1 a b 1\nC1 b 0 1";
        let statements = general_mna::parse_and_flatten(source, Dialect::Ngspice).unwrap();
        let system = MnaBuilder::new(Dialect::Ngspice)
            .build_statements(&statements)
            .unwrap();
        let diodes = BTreeMap::new();
        let steps = (t_final / dt).round() as usize;

        let mut x = vec![0.0; system.order()];
        let mut caches = SystemCaches::for_system(&system);
        for step in 0..steps {
            let t = (step + 1) as f64 * dt;
            let use_be = matches!(kind, Kind::BackwardEuler) || step == 0;
            // One scheme throughout and no diode in the circuit, so every step is its own
            // first: `x` is the state to integrate from and there is no diode history to
            // inherit either way.
            let mut ctx =
                StepContext::without_history(&system, &statements, &diodes, &x, &mut caches);
            let point = if use_be {
                fold_and_solve(&mut ctx, Scheme::BackwardEuler { dt }, t)
            } else {
                fold_and_solve(&mut ctx, Scheme::Trapezoidal { dt }, t)
            }
            .unwrap();
            x = point.x;
        }

        let vb_index = system.unknowns().iter().position(|u| u == "V(b)").unwrap();
        let expected = 5.0 * (1.0 - (-t_final).exp());
        (x[vb_index] - expected).abs()
    }

    /// The standard way to verify a method's convergence *order* is to halve `dt` and check
    /// how much the error shrinks, not to compare absolute error magnitudes at one `dt`
    /// against another method's (which depends on unknown, method-specific constants and can
    /// easily mislead). Backward Euler is first-order: halving `dt` should roughly halve the
    /// error. Both checked over the same halving, at deliberately coarse `dt` so the halving
    /// ratio is clearly visible before floating-point/near-exact-cancellation noise matters.
    #[test]
    fn backward_euler_error_roughly_halves_when_dt_halves() {
        let t_final = 2.0;
        let error_coarse = rc_final_error(&Kind::BackwardEuler, 0.1, t_final);
        let error_fine = rc_final_error(&Kind::BackwardEuler, 0.05, t_final);
        let ratio = error_coarse / error_fine;
        assert!(
            (1.7..=2.3).contains(&ratio),
            "backward-Euler error ratio (dt vs dt/2) = {ratio}, expected close to 2.0 (first-order)"
        );
    }

    /// Trapezoidal is second-order: halving `dt` should quarter the error.
    #[test]
    fn trapezoidal_error_roughly_quarters_when_dt_halves() {
        let t_final = 2.0;
        let error_coarse = rc_final_error(&Kind::Trapezoidal, 0.1, t_final);
        let error_fine = rc_final_error(&Kind::Trapezoidal, 0.05, t_final);
        let ratio = error_coarse / error_fine;
        assert!(
            (3.0..=5.5).contains(&ratio),
            "trapezoidal error ratio (dt vs dt/2) = {ratio}, expected close to 4.0 (second-order)"
        );
    }

    /// And, directly: at the same coarse `dt`, trapezoidal's error should be substantially
    /// smaller than backward Euler's (not asserting a specific factor, since that depends on
    /// problem-specific constants — just that it is, robustly, much better).
    #[test]
    fn trapezoidal_is_more_accurate_than_backward_euler_at_the_same_dt() {
        let t_final = 2.0;
        let dt = 0.1;
        let error_be = rc_final_error(&Kind::BackwardEuler, dt, t_final);
        let error_tr = rc_final_error(&Kind::Trapezoidal, dt, t_final);
        assert!(
            error_tr < error_be / 10.0,
            "trapezoidal error {error_tr} should be well under backward-Euler error {error_be} at dt={dt}"
        );
    }
}

#[cfg(test)]
mod ringing_detector_tests {
    //! [`is_ringing`] is private, so its cases live here. Each case is a sequence of
    //! consecutive samples of **one** unknown, written out as numbers rather than produced by
    //! a circuit, because what is under test is the discriminator itself: which sample
    //! sequences it calls an oscillation and which it leaves alone. The end-to-end property
    //! that the discriminator must not cost the run its convergence order is pinned
    //! separately, by `tests/ringing_about_a_rail.rs`.
    use super::*;

    /// Feeds consecutive samples of a single unknown to [`is_ringing`] the way a transient
    /// loop does: the last element is the trapezoidal trial for the step being decided, the
    /// ones before it are accepted history, oldest first.
    fn detects(samples: &[f64]) -> bool {
        let history: Vec<Vec<f64>> = samples.iter().map(|&s| vec![s]).collect();
        let n = history.len();
        is_ringing(
            Some(&history[n - 4]),
            Some(&history[n - 3]),
            &history[n - 2],
            &history[n - 1],
        )
    }

    /// The case from #113, and the reason #116 exists: a switching node ringing about its
    /// $400\text{V}$ rail at the Nyquist frequency, $\pm50\text{V}$ decaying 2% per step. Every
    /// sample is positive, so a test on the sign of the raw unknown sees nothing at all.
    #[test]
    fn a_nyquist_oscillation_about_a_dc_rail_is_ringing() {
        assert!(detects(&[450.0, 351.0, 448.02, 352.94]));
    }

    /// The LLC dead-time case the detector was originally written against
    /// (`examples/llc_validation.rs`, $V(v_x)$ at roughly $\pm3000\text{V}$) still reads as
    /// ringing — the offset-invariant test has to be a generalisation, not a replacement.
    #[test]
    fn the_llc_dead_time_oscillation_about_zero_is_still_ringing() {
        assert!(detects(&[3000.0, -2940.0, 2881.2, -2823.6]));
    }

    /// An unknown living at $2 \times 10^{-10}$ — a current, in a row of the same vector whose
    /// other rows are volts — rings just as badly in relative terms, and the absolute
    /// `1e-9` noise floor used to discard it for no reason other than its unit.
    #[test]
    fn a_small_scale_unknown_can_still_ring() {
        assert!(detects(&[3.0e-10, 1.0e-10, 2.9e-10, 1.1e-10]));
    }

    /// A node going somewhere, monotonically. Nothing alternates.
    #[test]
    fn a_clean_ramp_is_not_ringing() {
        assert!(!detects(&[100.0, 150.0, 200.0, 250.0]));
    }

    /// A node that has settled. Every increment is exactly zero, which is not an oscillation
    /// of amplitude zero.
    #[test]
    fn a_settled_flat_line_is_not_ringing() {
        assert!(!detects(&[400.0, 400.0, 400.0, 400.0]));
    }

    /// The same settled node with the last bits of the solve moving under it. The increments
    /// do alternate and do not decay — the only thing separating this from the rail case
    /// above is that the oscillation is round-off next to the value it sits on, which is why
    /// the floor has to be relative to the unknown's own scale.
    #[test]
    fn round_off_jitter_on_a_settled_rail_is_not_ringing() {
        assert!(!detects(&[
            400.0,
            400.0 + 1.0e-13,
            400.0 - 2.0e-13,
            400.0 + 1.0e-13
        ]));
    }

    /// A well-resolved smooth oscillation at its own maximum: $400 + 50\cos(n\theta)$ with
    /// $\theta = 2\pi/20$, sampled at $n = -2, -1, 0, 1$. The two innermost increments are
    /// equal and opposite, which is exactly what a three-sample test on increments cannot
    /// tell apart from a Nyquist mode — a fourth sample can, because a smooth turning point
    /// alternates once and a Nyquist mode alternates every step.
    #[test]
    fn a_smooth_turning_point_is_not_ringing() {
        let theta = std::f64::consts::TAU / 20.0;
        let sample = |n: f64| 400.0 + 50.0 * (n * theta).cos();
        assert!(!detects(&[
            sample(-2.0),
            sample(-1.0),
            sample(0.0),
            sample(1.0)
        ]));
    }
}

/// The sparse fold against the dense one, and the factorisation's lifetime (general-mna#83,
/// general-simulator#198).
#[cfg(test)]
mod sparse_fold_tests {
    use super::*;
    use crate::linsolve::{factorisations, SystemCaches};
    use crate::step_context::StepContext;

    const LINE: &str = include_str!("../../../benches/shielded_line_100.cir");

    /// One fold per scheme, on the 304-unknown line, from the same previous state for both
    /// folds, so each comparison is one step's error and nothing accumulates. The two folds
    /// assemble, factor and substitute differently, so they agree to rounding, not to the bit.
    #[test]
    fn the_sparse_fold_solves_the_step_the_dense_fold_solves() {
        let statements = general_mna::parse_and_flatten_typed(LINE, Dialect::Ngspice).unwrap();
        let system = general_mna::build_system(LINE, Dialect::Ngspice)
            .unwrap()
            .mna;
        assert!(system.order() >= general_mna::SPARSE_CROSSOVER_ORDER);
        let diodes = BTreeMap::new();
        let mut sparse = SystemCaches::for_system(&system);
        sparse.sparse.force_dense = false;
        let mut dense = SystemCaches::for_system(&system);
        dense.sparse.force_dense = true;

        let mut x_prev = vec![0.0; system.order()];
        let schemes = [
            Scheme::Dc,
            Scheme::BackwardEuler { dt: 1e-12 },
            Scheme::BackwardEuler { dt: 1e-12 },
            Scheme::Trapezoidal { dt: 1e-12 },
            Scheme::Trapezoidal { dt: 1e-12 },
            Scheme::BackwardEuler { dt: 1e-10 },
            Scheme::Trapezoidal { dt: 1e-10 },
        ];
        for (step, scheme) in schemes.into_iter().enumerate() {
            let t = 1e-12 * (step + 1) as f64;
            let by = |caches: &mut SystemCaches, x_prev: &[f64]| {
                let mut ctx =
                    StepContext::without_history(&system, &statements, &diodes, x_prev, caches);
                fold_and_solve(&mut ctx, scheme, t).unwrap().x
            };
            let x_sparse = by(&mut sparse, &x_prev);
            let x_dense = by(&mut dense, &x_prev);
            let scale = x_dense.iter().fold(1e-3f64, |m, v| m.max(v.abs()));
            let worst = x_sparse
                .iter()
                .zip(&x_dense)
                .fold(0.0f64, |m, (s, d)| m.max((s - d).abs()));
            assert!(
                worst <= 1e-12 * scale,
                "{scheme:?}: the folds differ by {worst:e} on a scale of {scale:e}"
            );
            x_prev = x_dense;
        }
        assert!(sparse.sparse.pattern.is_some(), "the sparse fold was taken");
        assert!(dense.sparse.pattern.is_none(), "the dense fold was taken");
    }

    /// #198: the factorisation is computed once per matrix and dropped with its system. One
    /// switch toggled every 50 steps for 400 steps is eight topologies alternating between two
    /// circuits. A cache that survived a gate edge would answer the second visit to a circuit
    /// from the first; one that did not cache would factor on every step.
    #[test]
    fn the_factorisation_is_kept_between_edges_and_dropped_at_each() {
        const DT: f64 = 1e-6;
        const EDGE_EVERY: usize = 50;
        const STEPS: usize = 400;
        let switch = pwl_devices::IdealSwitch::new(
            1e-3,
            pwl_devices::IdealDiode::new(0.0, -1e4, 1e-9, 0.7, 1.0),
        );
        let ideal_switches = BTreeMap::from([("DSW1".to_string(), switch)]);
        factorisations::take();
        simulate_transient_gated(
            TransientRun::new(
                "V1 a 0 5\nR1 a b 10\nC1 b 0 1u\nR2 b 0 100\nDSW1 b 0 sw",
                Dialect::Ngspice,
                DT * STEPS as f64,
                TimeStep::Fixed(DT),
            )
            .with_devices(&BTreeMap::new(), &ideal_switches)
            .shared_r_on(1e-3),
            |_name, t| {
                if ((t / DT).round() as usize / EDGE_EVERY) % 2 == 1 {
                    GateState::On
                } else {
                    GateState::Off
                }
            },
        )
        .unwrap();
        let factored = factorisations::take();
        let topologies = STEPS / EDGE_EVERY;
        assert!(
            factored >= topologies,
            "{factored} factorisations for {topologies} topologies: a cache outlived its system"
        );
        // Each topology factors its backward-Euler and its trapezoidal matrix, and at most a
        // ringing fallback's: a handful, against the 50 steps it spans.
        assert!(
            factored <= 3 * topologies + 2,
            "{factored} factorisations for {topologies} topologies of {EDGE_EVERY} steps: the \
             factorisation is not being kept between edges"
        );
    }
}

/// #262: the detector against real ringing and against round-off, on whole runs.
#[cfg(test)]
mod ringing_floor_tests {
    use super::*;

    /// The samples #262 caught on the 304-unknown line: one unknown at $10^{-23}$ moving in its
    /// last bits, next to a node at 1 V. Its own scale is round-off, so only the system's
    /// scale can tell it from an oscillation.
    #[test]
    fn round_off_in_an_unknown_at_zero_is_not_ringing() {
        let samples = [
            8.336631118688086e-24,
            1.487965101529776e-23,
            -1.046911420375126e-24,
            3.523638310155492e-23,
        ];
        let state = |noise: f64| vec![1.0, noise];
        assert!(!is_ringing(
            Some(&state(samples[0])),
            Some(&state(samples[1])),
            &state(samples[2]),
            &state(samples[3]),
        ));
        // The same four samples alone are, in their own terms, a growing alternation: it is
        // the 1 V beside them that makes them round-off.
        let alone = |v: f64| vec![v];
        assert!(is_ringing(
            Some(&alone(samples[0])),
            Some(&alone(samples[1])),
            &alone(samples[2]),
            &alone(samples[3]),
        ));
    }

    /// Real trapezoidal ringing on a whole run: a stiff $RC$ ($\tau = 1\text{ns}$ against
    /// $\Delta t = 1\mu\text{s}$, an amplification factor near $-1$) kicked by a square wave
    /// every $5\mu\text{s}$. The steps the detector fires at are pinned as they were before
    /// the system floor existed (measured on main at fece681), so the floor costs no catch.
    #[test]
    fn real_ringing_is_caught_at_the_same_steps_as_before_the_system_floor() {
        ringing_log::take();
        simulate_transient(
            "V1 in 0 PULSE(0 1 10u 0 0 5u 10u)\nR1 in out 1\nC1 out 0 1n\nR2 out 0 1k",
            Dialect::Ngspice,
            &BTreeMap::new(),
            None,
            100e-6,
            TimeStep::Fixed(1e-6),
        )
        .unwrap();
        let steps: Vec<u64> = ringing_log::take()
            .iter()
            .map(|t| (t / 1e-6).round() as u64)
            .collect();
        assert_eq!(
            steps,
            [12, 16, 22, 26, 32, 37, 43, 47, 53, 57, 63, 67, 73, 77, 83, 87, 93, 97]
        );
    }
}

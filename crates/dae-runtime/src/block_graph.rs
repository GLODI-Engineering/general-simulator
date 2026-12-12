//! Evaluates a graph of `general_mna::block_graph` types (`BlockKind`/`BlockInstance`/`Signal`/
//! `GateBinding` — `Const`, `Time`, `Pwc`, `Pwl`, `Sin`, `Pulse`, `Exp`, `Sffm`, `Sum`, `Gain`,
//! `Pid`, `StateSpace`, `TransferFunction`, `Vco`, `Pwm`, `PhaseShiftPwm`, `Product`,
//! `Saturation`, `Table`, `MathFn1`/`2`/`3`, `Hysteresis`, `CoordinateTransform`, `Pmsm`,
//! `CScript`, `Phys2Sig`, `Sig2Phys`), resolving every ideal switch's gate
//! state each transient step. `general-mna` owns *what these types are* and *parsing them out
//! of source text* (`general_mna::build_system`); this module owns *evaluating* the graph over
//! time (`BlockState`, `evaluate_blocks`, `topological_order`,
//! `run_transient`) — an error signal is a `Sum` block's output, a filtered-
//! derivative PID compensator is a `TransferFunction` given its own `N(s)/D(s)` coefficients,
//! and a frequency-modulated PWM carrier is `Pid -> Gain -> PhaseShiftPwm`, not a single
//! function that bakes a specific topology together.
//!
//! **There is no separate "closed-loop mode," and no non-block-driven gate at all** — every
//! [`GateBinding`] is `Block(name)`, reading a named block's current output (`>= 0.5` means
//! on), whether that block's own input chain traces back to a
//! [`BlockKind::Phys2Sig`] of the circuit's own state (the historically "closed-loop" case) or is
//! just a `Const` (the historically "open-loop, fixed" case, now expressed as an ordinary block
//! instead of a special no-block `GateBinding` variant) — both are resolved by exactly the same
//! code, every step, because from the solver's point of view they're the same kind of question:
//! "what's this device's terminal condition right now," answered from whatever the netlist and
//! device file actually say. A real circuit simulator doesn't have a closed-loop *mode* either —
//! closed-loop is a property of how a circuit happens to be wired, not an analysis type the tool
//! needs to be told about upfront; `.op` and `.tran` are genuinely distinct analyses (different
//! equations solved), but nothing about *this* function is analysis-specific.
//!
//! Sampled-data co-simulation: every block reads the *previous* circuit step's measurement,
//! the whole graph is evaluated once per circuit step (in the causal order [`topological_order`]
//! derives from the graph's own `Signal::Block` dependencies — declaration order is not the
//! evaluation order; see that function and [`BlockInstance`]), and the result decides gate
//! states before the circuit step itself is solved. [`crate::simulate_closed_loop_run`] (a single
//! fixed `Sum`-then-`Pid`-then-duty-
//! comparator topology, named for the one case it was first built for) remains as a lighter
//! Rust-level convenience for simple direct callers; this module is the general one, used by
//! `general-simulator-cli` unconditionally for every ideal switch-containing transient run.

use crate::Seconds;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use continuous_blocks::logic::{as_bool, from_bool, rising_edge, srlatch_next};
use continuous_blocks::{math_ops, DiscretePidState, Hysteresis, Pmsm, StateSpace, Vco};
use cscript_ffi::{CScriptRegistry, LibraryProvenance};
use general_spice_core::Dialect;
use pwl_devices::{IdealDiode, IdealSwitch};

use crate::linsolve::SystemCaches;
use crate::step_context::StepContext;

use crate::checkpoint::{BlockSnapshot, Checkpoint, PointSnapshot, SignalSnapshot};
use crate::{
    classify_segments, sawtooth_carrier, step_control, step_with_fallback, DaeError, GateState,
    OperatingPoint, Segment, SolveLocation, TimeStep,
};

use general_mna::block_graph::block_kind_name;
pub use general_mna::block_graph::{
    BlockInstance, BlockKind, ConstValue, GainValue, GateBinding, Phys2SigTarget, PhysicalDomain,
    PidClamp, SampleTimeSpec, Signal, SignalValue, WaveAfter, WaveInterp,
};

/// Hard ceiling on accepted [`TimeStep::Adaptive`] steps for one [`run_transient`]
/// call — see [`DaeError::AdaptiveStepStalled`]'s own doc comment for why this exists. Sized
/// generously above any legitimate run this project has actually needed (the largest real
/// fixed-step run on record is 1,000,000 rows for a 20ms/`dt=2e-8` transient; adaptive stepping
/// should need far fewer accepted steps than that to cover the same window) while staying well
/// under what would exhaust a typical machine's RAM before this check can fire (each row holds
/// every node voltage/branch current/block output as `f64`s — a few hundred bytes for a
/// medium-sized circuit — so even 10,000,000 rows stays in the hundreds-of-MB-to-low-GB range,
/// not the tens-of-GB range that actually crashed a machine running the unpatched bug this
/// guards against).
pub const ADAPTIVE_STEP_HARD_CAP: usize = 10_000_000;

/// Every input must be `Scalar` — the default rule for a `BlockKind` that has no elementwise/
/// broadcast/flattening rule of its own (`Pid`, `Vco`, `Hysteresis`, `TransferFunction`, `Pwm`,
/// `PhaseShiftPwm`, `Sig2Phys`). Returns the plain `f64` values in
/// order, or a clear error naming the block the moment any input is a `Vector`.
/// An `octfunc` call that failed, prefixed with how many inputs the block wires against how many
/// parameters the function takes, when the two differ (#276). Octave's own error for that case
/// (`'v' undefined`, `called with too many inputs`) is true but does not say the block is the
/// one wiring the wrong number. Asked only on this failure path; a session that cannot answer
/// leaves the error as it was.
fn with_arity(
    session: &mut octave_ffi::OctaveSession,
    block: &str,
    function: &str,
    wired: usize,
    error: octave_ffi::OctaveError,
) -> octave_ffi::OctaveError {
    let octave_ffi::OctaveError::Runtime { message, location } = error else {
        return error;
    };
    match session.nargin(function) {
        Ok(Some(takes)) if takes != wired => octave_ffi::OctaveError::Runtime {
            message: format!(
                "block `{block}` wires {wired} input(s); `{function}` takes {takes}. {message}"
            ),
            location,
        },
        _ => octave_ffi::OctaveError::Runtime { message, location },
    }
}

fn require_all_scalar(block_name: &str, input_vals: &[SignalValue]) -> Result<Vec<f64>, DaeError> {
    input_vals
        .iter()
        .map(|v| {
            v.as_scalar()
                .ok_or_else(|| DaeError::VectorSignalNotSupported {
                    block: block_name.to_string(),
                })
        })
        .collect()
}

/// Flattens `input_vals` (each independently `Scalar` or `Vector`) into one `Vec<f64>`, in
/// order — the input-bundling convention `StateSpace`, `CoordinateTransform`, `Pmsm`, and
/// `cscript` all share: a downstream block wanting several upstream values can list them one
/// per `Signal`, mixing scalar and vector references freely, and this is where they get
/// concatenated into the flat vector each of those blocks' own math actually consumes.
fn flatten(input_vals: &[SignalValue]) -> Vec<f64> {
    input_vals
        .iter()
        .flat_map(|v| v.as_slice().iter().copied())
        .collect()
}

/// The common vector length among `operands` (every `Vector` operand must share one length; a
/// lone `Scalar` operand broadcasts against it) — `None` if every operand is `Scalar` (no
/// broadcasting needed, the block should just compute its ordinary scalar result). Used by
/// `MathFn2`/`MathFn3`, which — unlike `Sum`/`Product` — always have an unambiguous pairing for
/// a lone scalar operand, so broadcasting it is the right default rather than an error.
fn common_vector_len(
    block_name: &str,
    operands: &[&SignalValue],
) -> Result<Option<usize>, DaeError> {
    let mut common: Option<usize> = None;
    for v in operands {
        if let SignalValue::Vector(xs) = v {
            match common {
                None => common = Some(xs.len()),
                Some(n) if n == xs.len() => {}
                Some(n) => {
                    return Err(DaeError::VectorSignalSizeMismatch {
                        block: block_name.to_string(),
                        expected: n,
                        got: xs.len(),
                    })
                }
            }
        }
    }
    Ok(common)
}

/// `v`'s own value at element `i` — its single scalar if `v` is `Scalar` (the broadcast case),
/// or `v`'s own `i`-th element if `v` is `Vector`. Panics if `v` is a `Vector` shorter than
/// `i + 1`; callers only ever index up to the common length `common_vector_len` already
/// validated every `Vector` operand agrees with, so this is never actually out of bounds.
fn broadcast_at(v: &SignalValue, i: usize) -> f64 {
    match v {
        SignalValue::Scalar(x) => *x,
        SignalValue::Vector(xs) => xs[i],
    }
}

/// Every input must be a `Vector`, all the same length — `Sum`/`Product`'s own rule, distinct
/// from `common_vector_len`'s broadcast: an N-input reduction has no unambiguous placement for
/// a lone scalar once more than one vector is already present, so a mix of `Scalar` and
/// `Vector` inputs is rejected outright rather than guessed at (see
/// `book/dev-guide/src/vector-signals.md`, category 3).
fn require_uniform_vectors(
    block_name: &str,
    input_vals: &[SignalValue],
) -> Result<usize, DaeError> {
    let mut common: Option<usize> = None;
    for v in input_vals {
        let SignalValue::Vector(xs) = v else {
            return Err(DaeError::VectorSignalNotSupported {
                block: block_name.to_string(),
            });
        };
        match common {
            None => common = Some(xs.len()),
            Some(n) if n == xs.len() => {}
            Some(n) => {
                return Err(DaeError::VectorSignalSizeMismatch {
                    block: block_name.to_string(),
                    expected: n,
                    got: xs.len(),
                })
            }
        }
    }
    Ok(common.unwrap_or(0))
}

/// Filters a block-graph output map down to its `Scalar` entries only, discarding any `Vector`
/// ones — used specifically where a `V`/`I` source's own literal value needs a scalar-only
/// symbol table (`fold_and_solve`'s `extra_values`/`extra_values_prev`): the *only* symbols
/// that can legitimately appear there are a `Sig2Phys` converter's own name,
/// and both are guaranteed `Scalar` (they reject a `Vector` input at evaluation time — see
/// their own `evaluate_blocks` arm), so dropping any `Vector` entry here is safe, not a silent
/// bug: nothing that could legitimately need one is ever filtered out.
fn scalar_only(outputs: &BTreeMap<String, SignalValue>) -> BTreeMap<String, f64> {
    outputs
        .iter()
        .filter_map(|(k, v)| v.as_scalar().map(|x| (k.clone(), x)))
        .collect()
}

#[derive(Clone)]
enum BlockState {
    Stateless,
    /// Shared by `Pid`, `StateSpace`, and `TransferFunction` — all three are, underneath,
    /// "step this compiled `StateSpace` forward" with only `Pid` additionally applying
    /// anti-windup (see the match arm in the step loop below).
    Dynamic {
        state_space: continuous_blocks::StateSpace,
        x: Vec<f64>,
    },
    /// Shared by [`BlockKind::DiscreteStateSpace`] and [`BlockKind::DiscreteTransferFunction`] —
    /// the discrete-domain counterpart to [`Self::Dynamic`] above: `x` advances via
    /// [`continuous_blocks::StateSpace::discrete_step`] instead of `rk4_step`, only on steps this
    /// block's own mandatory `sample_time` says it's due (see [`BlockKind::CScript`]'s own
    /// zero-order-hold gating in `evaluate_blocks`, reused unchanged here). `last_output` is what
    /// gets returned on every step this block *isn't* due — a genuinely discrete system's own
    /// output is only defined at its own sample instants, not recomputable from a held `x` and a
    /// fresher `u` in between, unlike the continuous case.
    DiscreteDynamic {
        state_space: continuous_blocks::StateSpace,
        x: Vec<f64>,
        time_since_sample: f64,
        last_output: Vec<f64>,
    },
    /// [`BlockKind::DiscretePid`]'s own state — [`continuous_blocks::DiscretePidState`] plus the
    /// same zero-order-hold `time_since_sample`/`last_output` bookkeeping as
    /// [`Self::DiscreteDynamic`] above (this block's mandatory `sample_time` is where
    /// [`continuous_blocks::DiscretePid::period`] itself came from at construction — see
    /// `general-mna`'s own `system_builder.rs`).
    DiscretePid {
        state: continuous_blocks::DiscretePidState,
        time_since_sample: f64,
        last_output: f64,
        /// Whether the anti-windup clamp acted at the last sample, and so whether the
        /// `last_output` every step until the next sample holds is a clamped one. What
        /// `clamped(NAME)` reads for this block (#63). Not part of a checkpoint: a resumed run
        /// starts it at `false`, so the indicator can read 0 for at most one sample period after
        /// a resume, until the next sample decides it again.
        clamped: bool,
    },
    Vco {
        vco: Vco,
        phase: f64,
    },
    /// PWM Modulator 2's own frequency-integration state — structurally identical to `Vco`
    /// above (both reuse the same [`Vco`] clamp-and-integrate math), but a distinct variant so
    /// nothing in this module's own dispatch code has to pretend PWM Modulator 2 *is* a `Vco`
    /// block, which it isn't.
    PhaseShiftPwm {
        osc: Vco,
        phase: f64,
    },
    Pmsm {
        pmsm: Pmsm,
        x: [f64; 4],
    },
    Hysteresis {
        hysteresis: Hysteresis,
        on: bool,
    },
    /// [`BlockKind::SrLatch`]'s own state -- a single persisted bit, updated every step
    /// (level-triggered, no clock/edge detection at all, unlike [`Self::FlipFlop`]/
    /// [`Self::Counter`] below).
    SrLatch {
        q: bool,
    },
    /// [`BlockKind::FlipFlop`]'s own state -- `q` is the flip-flop's own output, held unchanged
    /// except at a detected rising `clk` edge; `prev_clk` is this instance's own memory of the
    /// previous step's `clk` sample, the only way to detect that edge at all (see
    /// `logic-signals.md`'s own Category 3 for why this lives in `BlockState` rather than
    /// requiring a separate `prev:`-wired clock signal).
    FlipFlop {
        q: bool,
        prev_clk: f64,
    },
    /// [`BlockKind::Counter`]'s own state -- same rising-edge-detection skeleton as
    /// [`Self::FlipFlop`], generalized from a single bit to a signed running count.
    Counter {
        count: i64,
        prev_clk: f64,
    },
    /// A live, per-instance [`cscript_ffi::CScriptInstance`], plus the zero-order-hold
    /// bookkeeping [`BlockKind::CScript`]'s `sample_time` needs: `time_since_sample` accumulates
    /// circuit `dt`s until it reaches the configured sample period (or is always "due" every
    /// step when `sample_time` is `None`), and `last_output` is what gets returned/held on
    /// every step the block *doesn't* actually run its output function. Cloning this variant
    /// (only ever needed by [`TimeStep::Adaptive`]'s retry loop, which clones the whole
    /// `block_states` vector before every trial) calls into `cscript_clone` for `instance` and
    /// **panics** if the library doesn't export it — see
    /// [`run_transient`]'s own upfront check, which exists specifically so
    /// that panic is unreachable in practice. `xc` is the block's own continuous-state vector
    /// (empty when `xc_count == 0`) — a plain, RK4-cloneable `Vec<f64>`, not part of the opaque
    /// `void *state` `instance` owns; see `cscript_ffi`'s own module doc comment, "The optional
    /// continuous-state (`xc`) contract."
    CScript {
        instance: cscript_ffi::CScriptInstance,
        time_since_sample: f64,
        // Only meaningful for `SampleTimeSpec::Variable` -- the interval (seconds, relative)
        // `cscript_next_sample_hit` returned after this block's last due call, compared against
        // `time_since_sample` the same way `SampleTimeSpec::Periodic`'s own fixed `period` is.
        // Starts at `0.0` so a Variable block is unconditionally due on its first call, same
        // convention every other zero-order-hold block's own first call already has.
        next_hit_dt: f64,
        last_output: Vec<f64>,
        xc: Vec<f64>,
    },
    /// The Python-hosted counterpart to `CScript` above — same zero-order-hold `sample_time`
    /// bookkeeping, same `xc` continuous-state vector, `instance` a live
    /// [`pyblock_ffi::PyBlockInstance`] instead of a C one. Cloning this variant uses Python's
    /// own generic `copy.deepcopy` (see `pyblock_ffi`'s own module doc comment) — unlike
    /// `CScript`, there is no "doesn't support clone" panic path, since `deepcopy` needs no
    /// author opt-in. Only exists when the optional `python` feature is enabled — see
    /// `dae-runtime`'s own `Cargo.toml`.
    #[cfg(feature = "python")]
    PyBlock {
        instance: pyblock_ffi::PyBlockInstance,
        time_since_sample: f64,
        // Same role as `CScript`'s own `next_hit_dt` above.
        next_hit_dt: f64,
        last_output: Vec<f64>,
        xc: Vec<f64>,
    },
    /// The counterpart to `PyBlock` above for [`BlockKind::PyFunction`] — a genuinely separate
    /// variant (not reusing `PyBlock`'s own fields), since a stateless
    /// [`pyblock_ffi::PyFunctionInstance`] has no `xc` and cloning it is always trivially cheap
    /// (`clone_ref`, never `copy.deepcopy`, never fallible) — see that type's own doc comment.
    /// Still needs the same zero-order-hold `sample_time` bookkeeping every other zero-order-
    /// hold block has. Only exists when the optional `python` feature is enabled.
    #[cfg(feature = "python")]
    PyFunction {
        instance: pyblock_ffi::PyFunctionInstance,
        time_since_sample: f64,
        last_output: Vec<f64>,
    },
    /// The `.m`-file counterpart to `PyFunction` above, for [`BlockKind::OctFunc`] — same
    /// stateless contract, but `session` is an `Rc<RefCell<_>>` around one shared
    /// [`octave_ffi::OctaveSession`], not an owned interpreter handle: unlike `pyblock_ffi`'s
    /// embedded Python (process-global via PyO3, so every `PyFunctionInstance` reaches the same
    /// interpreter automatically), `octave_ffi::OctaveSession` is a real, separate `octave-cli`
    /// child process this crate itself owns and must explicitly share across every `OctFunc`
    /// block instance in the same run (see [`run_transient`]'s own construction
    /// loop, which spawns exactly one `OctaveSession`, lazily, the first time an `OctFunc` block
    /// is actually encountered, and hands every instance an `Rc::clone` of it). Cloning this
    /// variant (needed only for [`TimeStep::Adaptive`]'s retry loop) is always cheap and
    /// infallible — an `Rc::clone`, sharing the same underlying process and its own
    /// per-process-lifetime call-id counter, never spawning a second `octave-cli`; this is
    /// correct because [`octave_ffi::OctaveSession::call`] carries no state a rejected trial
    /// step could corrupt (see the module doc comment, "The call protocol" — nothing is ever
    /// assigned into the shared Octave workspace).
    OctFunction {
        session: std::rc::Rc<std::cell::RefCell<octave_ffi::OctaveSession>>,
        time_since_sample: f64,
        last_output: Vec<f64>,
    },
    /// The stateful counterpart to `OctFunction` above, for [`BlockKind::OctBlock`] -- same
    /// shared, `Rc`-cloned session every other Octave-hosted block kind in this run uses (see
    /// `OctFunction`'s own doc comment for why sharing is safe/correct even under
    /// [`TimeStep::Adaptive`]'s clone-per-trial-step loop), but unlike `OctFunction`, this
    /// block's own opaque per-instance state genuinely lives *inside* that shared session (one
    /// global struct, keyed by `instance` -- see `octave_ffi::OctaveSession::call_start`'s own
    /// doc comment), never inside this Rust struct at all. `instance` is this block's own
    /// `.name` -- the key into that shared struct -- and `xc` is the block's own solver-owned
    /// continuous-state vector, exactly the same role `CScript`'s/`PyBlock`'s own `xc` field
    /// has (empty when `xc_count == 0`). `time_since_sample`/`next_hit_dt`/`last_output` are the
    /// same zero-order-hold bookkeeping every other sample-time-gated block variant already
    /// carries.
    OctBlock {
        session: std::rc::Rc<std::cell::RefCell<octave_ffi::OctaveSession>>,
        instance: String,
        time_since_sample: f64,
        next_hit_dt: f64,
        last_output: Vec<f64>,
        xc: Vec<f64>,
        /// Whether `<function>_update.m` exists in this block's own `path` directory -- checked
        /// once, up front, at construction (see [`run_transient`]'s own
        /// construction loop), so `evaluate_blocks` never has to speculatively call an
        /// `_update.m` that might not exist (which would otherwise surface as a spurious
        /// Octave-side "undefined function" error for the common case where a block simply has
        /// no discrete bookkeeping to commit).
        has_update: bool,
    },
}

/// One step's result: `(t, OperatingPoint, block_outputs)`, where `block_outputs` is every
/// block's value that step (by name) — useful for plotting a controller's internal signals
/// (e.g. a `Vco`'s commanded frequency) without needing to separately re-derive them.
pub type TransientWithBlocksStep = (f64, OperatingPoint, BTreeMap<String, SignalValue>);

/// Name -> block index, including a [`BlockKind::CScript`]/[`BlockKind::CoordinateTransform`]/
/// [`BlockKind::Pmsm`]'s extra `output_names` (aliasing the index of the block that declared
/// them) — the one piece of bookkeeping both [`topological_order`] and the upfront gate-name
/// validation in [`run_transient`] need identically. Rejects any name — a
/// block's own `.name`, or one of its extra `output_names` aliases — that collides with one
/// already seen, rather than letting the later one silently win (see
/// [`DaeError::DuplicateBlockName`]'s own doc comment for why that matters).
fn block_index_by_name(blocks: &[BlockInstance]) -> Result<BTreeMap<&str, usize>, DaeError> {
    let mut index_of = BTreeMap::new();
    for (i, b) in blocks.iter().enumerate() {
        if index_of.insert(b.name.as_str(), i).is_some() {
            return Err(DaeError::DuplicateBlockName(b.name.clone()));
        }
        let extra: &[String] = match &b.kind {
            BlockKind::CScript { output_names, .. }
            | BlockKind::PyBlock { output_names, .. }
            | BlockKind::PyFunction { output_names, .. }
            | BlockKind::OctFunc { output_names, .. }
            | BlockKind::OctBlock { output_names, .. }
            | BlockKind::CoordinateTransform { output_names, .. }
            | BlockKind::Pmsm { output_names, .. }
            | BlockKind::Pwm { output_names, .. }
            | BlockKind::PhaseShiftPwm { output_names, .. }
            | BlockKind::FileWave { output_names, .. } => output_names,
            _ => &[],
        };
        for name in extra.iter().skip(1) {
            if index_of.insert(name.as_str(), i).is_some() {
                return Err(DaeError::DuplicateBlockName(name.clone()));
            }
        }
    }
    Ok(index_of)
}

/// Derives the causal evaluation order for `blocks` from their own `Signal::Block` dependencies
/// — a topological sort of the same-step dependency graph — instead of relying on declaration
/// order: a block may name another declared anywhere in the same slice, before or after it.
/// `BlockKind::Phys2Sig`/`Signal::BlockPrev` inputs never contribute a dependency edge here —
/// `Phys2Sig` has zero inputs (a source block, like `Const`/`Time`) and `BlockPrev` reads state
/// from strictly before this step (any block's own previous output), so neither can ever
/// participate in a same-step cycle by construction — exactly the reason `BlockPrev` exists. A
/// name that doesn't resolve to any block is not
/// this function's concern; it's reported at evaluation time instead (`DaeError::
/// UnknownBlockInput`, from `evaluate_blocks`' own `resolve` closure), so a typo and a
/// deliberately external reference are diagnosed the same way regardless of graph shape.
///
/// Implementation: classic DFS-based topological sort with three-color marking (white/gray/
/// black), chosen over Kahn's algorithm specifically because a discovered cycle can be reported
/// as the *exact path* that closes it (`["A", "B", "C", "A"]`, read as "A depends on B depends
/// on C depends on A") rather than just the set of nodes Kahn's leaves stranded with nonzero
/// in-degree when it gets stuck.
fn topological_order(blocks: &[BlockInstance]) -> Result<Vec<usize>, DaeError> {
    #[derive(Clone, Copy, PartialEq)]
    enum Color {
        White,
        Gray,
        Black,
    }

    fn visit(
        i: usize,
        blocks: &[BlockInstance],
        index_of: &BTreeMap<&str, usize>,
        color: &mut [Color],
        stack: &mut Vec<usize>,
        order: &mut Vec<usize>,
    ) -> Result<(), DaeError> {
        match color[i] {
            Color::Black => return Ok(()),
            Color::Gray => {
                // A back-edge into a node already on the current DFS path: the cycle is that
                // node onward through the rest of the path, with it repeated at the end to show
                // the loop closing.
                let start = stack.iter().position(|&s| s == i).expect(
                    "a Gray node is always still on the stack by this function's own invariant",
                );
                let mut cycle: Vec<String> = stack[start..]
                    .iter()
                    .map(|&idx| blocks[idx].name.clone())
                    .collect();
                cycle.push(blocks[i].name.clone());
                return Err(DaeError::AlgebraicLoop { cycle });
            }
            Color::White => {}
        }
        color[i] = Color::Gray;
        stack.push(i);
        for signal in &blocks[i].inputs {
            if let Signal::Block(name) = signal {
                if let Some(&dep) = index_of.get(name.as_str()) {
                    visit(dep, blocks, index_of, color, stack, order)?;
                }
            }
        }
        stack.pop();
        color[i] = Color::Black;
        order.push(i);
        Ok(())
    }

    let index_of = block_index_by_name(blocks)?;
    let mut color = vec![Color::White; blocks.len()];
    let mut order = Vec::with_capacity(blocks.len());
    let mut stack = Vec::new();
    for i in 0..blocks.len() {
        if color[i] == Color::White {
            visit(i, blocks, &index_of, &mut color, &mut stack, &mut order)?;
        }
    }
    Ok(order)
}

/// Maps simulated time `t` into the effective evaluation time for a [`BlockKind::Pwc`]/
/// [`BlockKind::Pwl`] block: unchanged when `repeat` is `false`, or `points` has fewer than two
/// breakpoints (no well-defined period), or `t` hasn't yet reached the last breakpoint;
/// otherwise wraps `t` into `[points[0].0, points.last().0)`, period = last breakpoint time −
/// first breakpoint time, so the same finite breakpoint list repeats forever instead of holding
/// its last value flat — the periodic PWL/PWC source this session added specifically because
/// neither `general-mna`'s own electrical-domain `PWL(...)` source nor any prior signal-domain
/// block had a repeat option.
fn periodic_time(t: f64, points: &[(f64, f64)], repeat: bool) -> f64 {
    if !repeat || points.len() < 2 {
        return t;
    }
    let t0 = points[0].0;
    let t_last = points[points.len() - 1].0;
    let period = t_last - t0;
    if period <= 0.0 || t < t_last {
        return t;
    }
    t0 + (t - t0) % period
}

/// The index of the last breakpoint at or before `t`, or `None` when `t` precedes them all.
///
/// # Why this is a binary search and not the loop it replaces
///
/// Both piecewise arms used to walk every window on every step. For the four-point ramp anyone
/// writes by hand that is free, and it stayed free for as long as a breakpoint list could only
/// be typed into a netlist. A `kind=filewave` capture is 100 000 samples off an instrument: the
/// scan is then ~10^9 comparisons for one source over a 10 000-step run, doubled by a second
/// channel, and the cost is invisible because it is spread one step at a time.
///
/// `partition_point` is `O(log n)` and makes no assumption about how `t` moves. A cursor that
/// only advanced would be faster still and would be **wrong**: an adaptive step that is
/// rejected re-runs the block graph at a smaller `dt`, so time genuinely goes backwards within
/// a step, and a forward-only cursor would hold a stale segment for the retry.
fn segment_before(points: &[(f64, f64)], t: f64) -> Option<usize> {
    let count = points.partition_point(|(time, _)| *time <= t);
    count.checked_sub(1)
}

/// A piecewise-constant lookup: the value of the last sample at or before `t`.
fn hold_at(points: &[(f64, f64)], t: f64) -> f64 {
    match segment_before(points, t) {
        Some(index) => points[index].1,
        // Before the first sample, hold the first value -- the pre-existing behaviour of both
        // arms, preserved exactly.
        None => points.first().map(|(_, value)| *value).unwrap_or(0.0),
    }
}

/// A piecewise-linear lookup: interpolated between the samples bracketing `t`, held flat
/// outside them.
fn linear_at(points: &[(f64, f64)], t: f64) -> f64 {
    match points {
        [] => 0.0,
        [(_, value)] => *value,
        _ => {
            if t <= points[0].0 {
                return points[0].1;
            }
            let last = points.len() - 1;
            if t >= points[last].0 {
                return points[last].1;
            }
            let index = match segment_before(points, t) {
                Some(index) if index < last => index,
                // `t` is inside the span and not before the first point, so a segment always
                // exists; this arm is unreachable and returns the endpoint rather than
                // panicking on a future caller's behalf.
                _ => return points[last].1,
            };
            let (t0, v0) = points[index];
            let (t1, v1) = points[index + 1];
            if (t1 - t0).abs() < f64::EPSILON {
                // Two samples at one instant are a step, which a logger really does write.
                v1
            } else {
                v0 + (v1 - v0) * ((t - t0) / (t1 - t0))
            }
        }
    }
}

/// One output of a [`BlockKind::FileWave`] at `t`, under its `interp` and `after` rules.
fn file_wave_at(points: &[(f64, f64)], t: f64, interp: WaveInterp, after: WaveAfter) -> f64 {
    let Some((last_time, _)) = points.last().copied() else {
        return 0.0;
    };
    let t_eval = match after {
        // `Repeat` wraps into the capture's own span, exactly as `repeat=true` does for `Pwl`:
        // one implementation of "periodic" rather than a second rule for files.
        WaveAfter::Repeat => periodic_time(t, points, true),
        WaveAfter::Zero if t > last_time => return 0.0,
        // `Error` is enforced before the run starts -- see `check_wave_coverage`. Reaching here
        // past the end means the run was allowed, so it holds like `Hold` rather than failing
        // mid-step on a check that was already made.
        WaveAfter::Hold | WaveAfter::Zero | WaveAfter::Error => t,
    };
    match interp {
        WaveInterp::Linear => linear_at(points, t_eval),
        WaveInterp::Hold => hold_at(points, t_eval),
    }
}

/// The span of time a capture's columns cover, `(start, end)`, after `tshift`: the earliest
/// first sample and the latest last sample. A capture with no samples at all is
/// `(+inf, -inf)`, which no run is inside.
fn capture_window(columns: &[Vec<(f64, f64)>]) -> (f64, f64) {
    let start = columns
        .iter()
        .filter_map(|points| points.first().map(|(time, _)| *time))
        .fold(f64::INFINITY, f64::min);
    let end = columns
        .iter()
        .filter_map(|points| points.last().map(|(time, _)| *time))
        .fold(f64::NEG_INFINITY, f64::max);
    (start, end)
}

/// One file source and the span of time its capture covers (#233). See
/// [`file_source_windows`].
#[derive(Debug, Clone, PartialEq)]
pub struct FileSourceWindow {
    /// The block's name, as the netlist declares it.
    pub block: String,
    /// When the capture's first sample lands, after `tshift`, in seconds.
    pub start: f64,
    /// When its last sample lands, after `tshift`, in seconds. Past this the source is
    /// extended by its `after=` rule, which drives the circuit but was never measured.
    pub end: f64,
}

/// Every `kind=filewave` block in `blocks`, in declaration order, with the span its capture
/// covers (#233), whatever its `after=` says and whether or not the run outlasts it.
///
/// [`check_wave_coverage`] used to be the only place this was computed, and it reported the
/// number only when an `after=error` capture refused the run. A run allowed to continue past
/// its capture dropped it, so a viewer could not tell the measured span from the extension.
pub fn file_source_windows(blocks: &[BlockInstance]) -> Vec<FileSourceWindow> {
    blocks
        .iter()
        .filter_map(|block| match &block.kind {
            BlockKind::FileWave { columns, .. } => {
                let (start, end) = capture_window(columns);
                Some(FileSourceWindow {
                    block: block.name.clone(),
                    start,
                    end,
                })
            }
            _ => None,
        })
        .collect()
}

/// Refuses a run that would outlast a capture declared `after=error`, **before** the first step.
///
/// A run that outlasts its data is driven by a held constant for the rest of its length, and
/// nothing in the waveform says so -- the same class of silently-plausible result the rule
/// engine exists to catch. Checked here rather than raised mid-step so it costs a millisecond
/// instead of most of a run, and so the message can name both numbers.
fn check_wave_coverage(blocks: &[BlockInstance], t_final: f64) -> Result<(), DaeError> {
    for block in blocks {
        if let BlockKind::FileWave {
            columns,
            after: WaveAfter::Error,
            source,
            ..
        } = &block.kind
        {
            let (_, covered) = capture_window(columns);
            if covered < t_final {
                return Err(DaeError::WaveCaptureTooShort {
                    block: block.name.clone(),
                    source: source.display().to_string(),
                    covered,
                    t_final,
                });
            }
        }
    }
    Ok(())
}

/// <!-- doc-ref: phys2sig -->
/// **What a `phys2sig` reads is one step old, by construction.** The block graph is evaluated
/// *before* the circuit is solved — a block's output may decide a gate state or a source
/// magnitude for the step about to be solved, so it cannot depend on that step's own solution.
/// A `phys2sig` therefore samples the previous accepted step's operating point: at row $t$ it
/// reports the circuit quantity as of $t - \Delta t$, and `0.0` on the very first row, before
/// any step has been solved.
///
/// This is the project's sampled-data coupling, not an artifact of the CSV writer: every other
/// column in a row — each circuit unknown, and every signal-domain block that does not read the
/// circuit — is the value at that row's own $t$. A 50 Hz `SIN()` source and a `kind=sinwave`
/// block both match $A\sin(2\pi f t)$ at the row's own stamp to full printed precision.
///
/// Verified against a real run, a resistor divider whose node sits at a constant 2.5 V:
///
/// ```text
/// V1 in 0 5
/// R1 in out 1k
/// R2 out 0 1k
/// PROBE1 kind=phys2sig node=out
/// ```
///
/// ```text
/// t,V(in),V(out),I(V1),PROBE1
/// 0.001,5,2.5,-0.0025,0      <- PROBE1 has nothing to sample yet
/// 0.002,5,2.5,-0.0025,2.5    <- V(out) as of t = 0.001
/// 0.003,5,2.5,-0.0025,2.5
/// ```
///
/// On a circuit that settles this is invisible after the first row, which is why a
/// steady-state check cannot see it — the divider `## Example` above tracks `V(out)` *exactly*
/// only from its second row onward, and the ammeter example likewise. On a switching or oscillating quantity it is a real
/// one-sample shift: a controller reading through a `phys2sig` sees $y(t - \Delta t)$, exactly
/// as a digital controller sampling at the top of its interrupt does, and that is the
/// behaviour being modelled deliberately (`book/dev-guide/src/block-graph-descriptor.md`,
/// `docs/architecture.md`). Use `--dt` small enough that one step's phase lag is acceptable in
/// the loop you are closing; there is no flag that removes it.
fn phys2sig_value(target: &Phys2SigTarget, point_prev: &OperatingPoint) -> f64 {
    match target {
        Phys2SigTarget::Voltage(node) => point_prev.value(&format!("V({node})")).unwrap_or(0.0),
        Phys2SigTarget::Current(branch) => point_prev.value(&format!("I({branch})")).unwrap_or(0.0),
    }
}

/// Evaluates every block once, in the causal `order` [`topological_order`] derived from the
/// graph's own `Signal::Block` dependencies (not declaration order), advancing `block_states`
/// in place at step size `dt`, reading any [`BlockKind::Phys2Sig`] from `point_prev` and any
/// [`Signal::BlockPrev`] from `prev_outputs` (the previous call's returned map; an empty map on
/// the very first step, so every `BlockPrev` reference is `0.0` there) — the one piece of
/// per-step work both [`TimeStep::Fixed`] and [`TimeStep::Adaptive`] need identically, factored
/// out so the adaptive loop below can re-run it (against a *cloned* `block_states`) once per
/// retry at a shrinking trial `dt`, without duplicating the block-dispatch match arms.
/// Shared by [`BlockKind::Pwm`] and [`BlockKind::PhaseShiftPwm`]'s own `evaluate_blocks` arms:
/// both modulators produce an **active-high complementary pair**, binding the primary output
/// under the block's own name (the caller's job, this just returns it) and the secondary
/// `complement` output under `output_names[1]` (inserted here, if given). One implementation so
/// a third gate-driving modulator only has to call this, not re-derive the convention.
fn emit_complementary_pair(
    outputs: &mut BTreeMap<String, SignalValue>,
    output_names: &[String],
    main: bool,
    complement: bool,
) -> f64 {
    if let Some(name) = output_names.get(1) {
        outputs.insert(
            name.clone(),
            SignalValue::Scalar(if complement { 1.0 } else { 0.0 }),
        );
    }
    if main {
        1.0
    } else {
        0.0
    }
}

/// The zero-order-hold "due" threshold shared by [`BlockKind::CScript`]/[`BlockKind::PyBlock`]/
/// [`BlockKind::OctBlock`]'s own per-step gating: `None` sample_time runs continuously (no
/// threshold at all), `Periodic` uses its fixed `period`, `Variable` uses whatever `next_hit_dt`
/// this instance's own `next_sample_hit` last reported. Factored out so
/// [`earliest_next_event_dt`] can reuse the exact same rule its callers' own "due" checks use,
/// rather than re-deriving it.
fn sample_threshold(sample_time: Option<&SampleTimeSpec>, next_hit_dt: f64) -> Option<f64> {
    match sample_time {
        None => None,
        Some(SampleTimeSpec::Periodic { period, .. }) => Some(*period),
        Some(SampleTimeSpec::Variable) => Some(next_hit_dt),
    }
}

/// How much of a step may land past a block's threshold before the hit is held to the next one.
///
/// The same `1e-15` every one of these sites used inline, named once so the eight of them cannot
/// drift apart. It is an absolute tolerance on a time in seconds, which is deliberate: it exists
/// to stop a `dt` that divides the period exactly in binary-arithmetic terms from missing by one
/// unit in the last place, not to scale with anything.
const SAMPLE_HIT_EPS: f64 = 1e-15;

/// Whether a zero-order-hold block is due on this step, and the interval to tell it when it is.
///
/// `carry` is the block's persisted accumulator, advanced by `dt` here. **It is reduced by the
/// threshold on a hit, not reset to zero**, and that is the whole substance of this function.
///
/// # Why the remainder has to be kept
///
/// Resetting to zero means a hit can only ever land on a multiple of the solver's step, so the
/// realised period is `ceil(ts / dt) * dt` rather than `ts` — and the error is always in the same
/// direction, a block clocked slower than it asked for, never faster. It is exact whenever `dt`
/// divides `ts`, which is why it survived: a 20 us loop at a fixed 10 ns step is exact. At
/// `ts = 25 ns` and `dt = 10 ns` it is 30 ns, **20% slow**, on every hit and for the whole run.
///
/// Subtracting the threshold instead carries the overshoot into the next interval, so the hits
/// land at the nearest step to each true multiple of `ts` and the error never accumulates. On
/// that same deck the hits fall at 30, 50, 80, 100 ns — individual gaps of 30 and 20, averaging
/// exactly 25, against a steady 30 before.
///
/// # Why a hit is told the threshold and not the measured gap
///
/// `elapsed` is the interval the block integrates over, and it is the threshold — the period the
/// block was configured with — rather than the accumulator's value. Identical whenever `dt`
/// divides the period, which is every honoured fixed-step case. Where they differ, a discrete
/// controller's gains were chosen for `ts`: handing it the jittering gap would make its loop gain
/// a function of how the step happened to fall, which is the defect this function exists to
/// remove rather than one to pass along. Over any number of hits the total told is the total
/// elapsed, because `carry` stays bounded.
fn advance_sample_clock(carry: &mut f64, threshold: Option<f64>, dt: f64) -> (bool, f64) {
    match threshold {
        // No threshold at all: a block with no `sample_time` runs on every step and is told the
        // step, exactly as before.
        None => (true, dt),
        Some(threshold) => {
            *carry += dt;
            if *carry + SAMPLE_HIT_EPS >= threshold {
                // Keep the overshoot, bounded to one period either side.
                //
                // The lower clamp is float noise insurance. The upper one matters: a `dt` larger
                // than the whole period asks for a block to run faster than the solver steps,
                // and the most that can be done is to run it on every step. Without the clamp
                // the unpayable remainder accumulates for the whole run -- at `dt = 10 * ts`
                // the carry grows by `9 * ts` per step forever -- and that debt is persisted in
                // a checkpoint and would be burned off as a long run of spurious back-to-back
                // hits if the step later dropped below the period, which an adaptive run does.
                // Capping it at one period says the only honest thing: overdue, by as much as
                // can be acted on.
                *carry = (*carry - threshold).clamp(0.0, threshold);
                (true, threshold)
            } else {
                (false, 0.0)
            }
        }
    }
}

/// Smallest non-negative relative `dt` (from "now") at which a zero-order-hold block next
/// becomes due, given its currently-persisted `time_since_sample` accumulator and (already
/// resolved) `threshold`. `None` propagates through (never due on its own -- e.g. `sample_time
/// == None`, run-every-step blocks aren't scheduled events for this purpose since they have no
/// discrete "next hit" at all).
fn time_until_due(threshold: Option<f64>, time_since_sample: f64) -> Option<f64> {
    threshold.map(|th| (th - time_since_sample).max(0.0))
}

/// The [`BlockReport::name`] of the runtime's own report that a block's sample period is below
/// the step the solver actually took (#183), and the L4 `code` the CLI writes it under.
///
/// The one report on that channel that no block made. It travels there because the channel is
/// the one way a completed run's entry point can say something that is not a failure, and it
/// is delivered exactly where a block's own reports are -- only for an accepted step, just
/// before `on_step` -- which is the property this report needs too. Its
/// [`BlockReport::severity`] is `GSIM_WARNING`, and its `block` is the block it is about.
pub const SAMPLE_PERIOD_BELOW_STEP: &str = "sample-period-below-step";

/// The name a [`BlockReport`] carries when an `octfunc` block's `function=` differs from the
/// function its file defines (#276). The CLI turns it into the `oct-function-name-differs`
/// warning.
pub const OCT_FUNCTION_NAME_DIFFERS: &str = "oct-function-name-differs";

/// The fixed sample period a block declared, or `None` for a block with no `ts=` and for one
/// whose `ts=variable` asks for its own next hit.
///
/// Every kind that is scheduled through [`advance_sample_clock`] with a fixed threshold, and no
/// other. Public so that a caller turning a [`SAMPLE_PERIOD_BELOW_STEP`] report into a record
/// reads the period from the deck rather than out of the report's sentence.
pub fn block_sample_period(kind: &BlockKind) -> Option<f64> {
    let spec = match kind {
        BlockKind::DiscreteStateSpace { sample_time, .. }
        | BlockKind::DiscreteTransferFunction { sample_time, .. }
        | BlockKind::DiscretePid { sample_time, .. } => Some(sample_time),
        BlockKind::CScript { sample_time, .. }
        | BlockKind::PyBlock { sample_time, .. }
        | BlockKind::PyFunction { sample_time, .. }
        | BlockKind::OctFunc { sample_time, .. }
        | BlockKind::OctBlock { sample_time, .. } => sample_time.as_ref(),
        _ => None,
    };
    match spec {
        Some(SampleTimeSpec::Periodic { period, .. }) => Some(*period),
        _ => None,
    }
}

/// How far past a block's period a step may be before the block is reported as running slow.
///
/// Relative, unlike [`SAMPLE_HIT_EPS`]: the question here is whether two durations are the same
/// duration, and an adaptive step clamped onto a hit lands within rounding of the period rather
/// than on it. A step a part in a billion longer than the period loses nothing anyone could see;
/// a step ten times longer loses nine hits in ten.
const SAMPLE_PERIOD_REL_TOL: f64 = 1e-9;

/// Watches for a block whose sample period is below the step actually taken (#183), and reports
/// each such block once.
///
/// `ts < dt` is the one sample period a step cannot honour: the block asks to run faster than
/// the simulation advances, and the most [`advance_sample_clock`] can do is run it on every step
/// -- a 1 us loop under a 10 us step runs ten times slow. That is the best available answer, so
/// the run carries on; what this adds is that it is no longer silent.
///
/// Checked against the step that was **accepted**, never a trial or a configured bound: under
/// adaptive stepping the loop clamps every step onto the next hit, so a `dt_max` far above a
/// block's period is honoured and must not be reported, while a step that genuinely overran a
/// period is reported at the instant it happened.
///
/// The per-step cost is one comparison: `floor` is the shortest period among the blocks not yet
/// reported, and a step no longer than it cannot overrun any of them.
struct SamplePeriodWatch {
    /// `(block index, period)` for every block with a fixed period not yet reported.
    pending: Vec<(usize, f64)>,
    /// The shortest period in `pending`, widened by the tolerance; infinite when it is empty.
    floor: f64,
}

impl SamplePeriodWatch {
    fn new(blocks: &[BlockInstance]) -> SamplePeriodWatch {
        let pending: Vec<(usize, f64)> = blocks
            .iter()
            .enumerate()
            .filter_map(|(i, block)| block_sample_period(&block.kind).map(|p| (i, p)))
            .collect();
        let mut watch = SamplePeriodWatch {
            pending,
            floor: f64::INFINITY,
        };
        watch.refloor();
        watch
    }

    fn refloor(&mut self) {
        self.floor = self
            .pending
            .iter()
            .map(|(_, period)| period * (1.0 + SAMPLE_PERIOD_REL_TOL))
            .fold(f64::INFINITY, f64::min);
    }

    /// Reports every pending block whose period `dt` overran, for the accepted step `step`
    /// ending at `t`, and stops watching it.
    fn check(
        &mut self,
        blocks: &[BlockInstance],
        dt: f64,
        step: usize,
        t: f64,
        on_report: &mut impl FnMut(BlockReport),
    ) {
        if dt <= self.floor {
            return;
        }
        self.pending.retain(|&(i, period)| {
            if dt <= period * (1.0 + SAMPLE_PERIOD_REL_TOL) {
                return true;
            }
            on_report(BlockReport {
                block: blocks[i].name.clone(),
                // GSIM_WARNING: the run is usable, and a decision was made for the user.
                severity: 1,
                name: SAMPLE_PERIOD_BELOW_STEP.to_string(),
                message: sample_period_below_step_message(&blocks[i].name, period, dt, step, t),
            });
            false
        });
        self.refloor();
    }
}

/// The sentence for a [`SAMPLE_PERIOD_BELOW_STEP`] report. Shared with
/// [`crate::diagnostic::Diagnostic::sample_period_below_step`], so the runtime's report and the
/// CLI's record say one thing in one wording.
pub(crate) fn sample_period_below_step_message(
    block: &str,
    period: f64,
    dt: f64,
    step: usize,
    t: f64,
) -> String {
    // Three decimals, without the trailing zeros: `10x`, `2.5x`, `1.333x`.
    let ratio = format!("{:.3}", dt / period);
    let ratio = ratio.trim_end_matches('0').trim_end_matches('.');
    format!(
        "block '{block}' has a sample period of {period}, shorter than the solver step of \
         {dt} taken at step {step} (t = {t}): it runs at most once per step, {ratio}x \
         slower than its period asks for. Use a step no longer than {period} for it to run \
         on its own clock",
        period = Seconds::exact(period),
        dt = Seconds::exact(dt),
        t = Seconds::exact(t)
    )
}

/// The smallest relative `dt` (from theta_now, in the same `[0,1)`-wrapped phase space
/// `sawtooth_carrier`/`Vco::step` use) at which one of `duty`/`Pwm`'s complementary-pair
/// dead-time thresholds is next crossed, converted to seconds via `freq` (Hz). Shared by
/// [`BlockKind::Pwm`] and [`BlockKind::PhaseShiftPwm`]'s own [`earliest_next_event_dt`] arms --
/// both use the identical `{red_frac, duty, duty + fed_frac}` threshold set
/// [`continuous_blocks::math_ops::complementary_pwm_with_deadtime`] itself compares against.
/// `None` if `freq` isn't usable (non-positive or non-finite -- would make `delta_t` meaningless
/// or divide by zero).
///
/// A threshold this function itself just reported (and the adaptive loop then landed a step
/// exactly on, which is the whole point of calling this at all) reads back as `theta_now ==
/// that threshold` on the very next call -- naively that's `delta_theta == 0`, i.e. "you're
/// already there," which the adaptive loop's own `ev.max(1e-15)` clamp turns into a real ~1fs
/// step instead of an error. Theta barely moves in a step that small, so the SAME threshold
/// reads back as ~0 again next iteration too: an unbounded near-zero-dt loop that silently
/// consumes memory (one row per iteration, unbounded) until the process is killed -- this
/// crashed the machine it ran on once already. `THETA_EPS` (a full period's worth of
/// `f64::EPSILON`-scale noise, times a wide safety margin -- see the constant's own comment)
/// shifts the search so a threshold within `THETA_EPS` *behind* `theta_now` reads as "already
/// crossed, wait a full period," never as "0 away" -- while any threshold more than `THETA_EPS`
/// ahead is unaffected to double-precision noise. Regression test:
/// `adaptive_event_landing::stepping_repeatedly_lands_exactly_on_the_same_edge_without_stalling`.
fn next_pwm_edge_dt(
    theta_now: f64,
    duty: f64,
    red_frac: f64,
    fed_frac: f64,
    freq: f64,
) -> Option<f64> {
    // theta = (t * freq_hz).fract() (see `sawtooth_carrier`) or a phase accumulator advanced by
    // `freq * dt` each step (see `Vco::step`) -- both accumulate error on the order of
    // `f64::EPSILON * theta_now.recip_scale()`, comfortably under 1e-9 for any `t`/`phase`
    // magnitude this engine's own `AdaptiveConfig::from_t_final` would ever produce (t_final up
    // to ~1e6s would still keep `t * freq_hz` under 1e18, whose `f64::EPSILON`-scale noise is
    // ~1e2 in absolute terms -- i.e. this bound would need revisiting only for a `t_final`/`freq`
    // combination many orders of magnitude past anything this project runs).
    const THETA_EPS: f64 = 1e-9;
    if !freq.is_finite() || freq <= 0.0 {
        return None;
    }
    let thresholds = [red_frac, duty, duty + fed_frac];
    let delta_theta = thresholds
        .iter()
        .map(|&r| (r - theta_now - THETA_EPS).rem_euclid(1.0) + THETA_EPS)
        .fold(f64::INFINITY, f64::min);
    if !delta_theta.is_finite() {
        return None;
    }
    Some(delta_theta / freq)
}

/// Resolves `signal` against `prev_outputs` (the previous *accepted* step's own output map, not
/// a trial-in-progress one) as a scalar, or `None` if unresolvable (unknown name, vector-valued,
/// or -- on the very first step, before any step has been accepted -- simply not there yet).
/// `Signal::Block` and `Signal::BlockPrev` are treated identically here: both name the same
/// "last known value" this function wants, unlike `evaluate_blocks`' own `resolve` closure,
/// which distinguishes "this step's already-computed upstream output" from "strictly the
/// previous step's" -- a distinction [`earliest_next_event_dt`] has no use for, since it never
/// computes a same-step `outputs` map of its own at all.
fn resolve_prev_scalar(
    prev_outputs: &BTreeMap<String, SignalValue>,
    signal: &Signal,
) -> Option<f64> {
    let name = match signal {
        Signal::Block(n) | Signal::BlockPrev(n) => n,
    };
    prev_outputs.get(name).and_then(|v| v.as_scalar())
}

/// Computes the earliest relative `dt` (from `t`, using each block's currently-*persisted*
/// state -- never a trial evaluation) at which some in-scope block's output would next cross a
/// discrete threshold (a `Pwm`/`PhaseShiftPwm` gate edge, or a zero-order-hold block's next
/// sample hit), assuming every block's own runtime inputs stay at their last-*evaluated* values
/// (i.e. `prev_outputs`, the previous accepted step's own outputs). Returns `None` if no in-scope
/// block reports a finite estimate.
///
/// Read fresh, from `block_states`/`prev_outputs` as they stand at the very start of every
/// accepted-step iteration of [`TimeStep::Adaptive`]'s own loop -- never extrapolated across
/// multiple steps -- so a stale prediction (an input that changes again before the predicted
/// edge, e.g. `PhaseShiftPwm`'s closed-loop-driven `freq_command`/`duty`) is bounded to at most
/// one step's own error, which is strictly better than today's zero prediction, never worse: this
/// is a *clamp* on the adaptive step, not a substitute for the LTE-driven retry loop that still
/// runs after it and can shrink `dt` further.
///
/// [`BlockKind::Vco`] is deliberately excluded (always contributes `None`) -- its own output is
/// the raw phase itself (a continuous ramp `[0,1)`, not a discrete/boolean gate signal), so the
/// only "discontinuity" it has is the phase-wrap seam, which is a slope/value jump in a ramp
/// signal feeding into some *other* block, not itself a gate transition a downstream comparator
/// could silently swallow the way a missed `Pwm`/`PhaseShiftPwm` edge is. Out of scope for this
/// feature.
///
/// `kind=octblock` stays out of scope for `TimeStep::Adaptive` entirely (see
/// [`run_transient`]'s own upfront rejection) -- this function still computes an
/// estimate for it (reusing the same `sample_threshold`/`time_until_due` helpers CScript/PyBlock
/// use) for whenever that separate restriction is eventually lifted, but it is unreachable in
/// practice today.
fn earliest_next_event_dt(
    blocks: &[BlockInstance],
    block_states: &[BlockState],
    prev_outputs: &BTreeMap<String, SignalValue>,
    t: f64,
) -> Option<f64> {
    blocks
        .iter()
        .zip(block_states.iter())
        .filter_map(|(block, state)| match (&block.kind, state) {
            (
                BlockKind::Pwm {
                    freq_hz, red, fed, ..
                },
                _,
            ) => {
                let theta_now = sawtooth_carrier(t, *freq_hz);
                let duty = resolve_prev_scalar(prev_outputs, block.inputs.first()?)?;
                next_pwm_edge_dt(theta_now, duty, red * freq_hz, fed * freq_hz, *freq_hz)
            }
            (
                BlockKind::PhaseShiftPwm { red, fed, .. },
                BlockState::PhaseShiftPwm { osc, phase },
            ) => {
                let freq_command = resolve_prev_scalar(prev_outputs, block.inputs.first()?)?;
                let phase_offset = resolve_prev_scalar(prev_outputs, block.inputs.get(1)?)?;
                let duty = resolve_prev_scalar(prev_outputs, block.inputs.get(2)?)?;
                let actual_freq = freq_command.clamp(osc.f_min, osc.f_max);
                let theta_now = (*phase + phase_offset).rem_euclid(1.0);
                next_pwm_edge_dt(
                    theta_now,
                    duty,
                    red * actual_freq,
                    fed * actual_freq,
                    actual_freq,
                )
            }
            // BlockKind::Vco: deliberately excluded, see this function's own doc comment.
            (
                BlockKind::CScript { sample_time, .. },
                BlockState::CScript {
                    time_since_sample,
                    next_hit_dt,
                    ..
                },
            ) => time_until_due(
                sample_threshold(sample_time.as_ref(), *next_hit_dt),
                *time_since_sample,
            ),
            #[cfg(feature = "python")]
            (
                BlockKind::PyBlock { sample_time, .. },
                BlockState::PyBlock {
                    time_since_sample,
                    next_hit_dt,
                    ..
                },
            ) => time_until_due(
                sample_threshold(sample_time.as_ref(), *next_hit_dt),
                *time_since_sample,
            ),
            #[cfg(feature = "python")]
            (
                BlockKind::PyFunction { sample_time, .. },
                BlockState::PyFunction {
                    time_since_sample, ..
                },
            ) => match sample_time {
                None | Some(SampleTimeSpec::Variable) => None,
                Some(SampleTimeSpec::Periodic { period, .. }) => {
                    Some((period - time_since_sample).max(0.0))
                }
            },
            (
                BlockKind::OctFunc { sample_time, .. },
                BlockState::OctFunction {
                    time_since_sample, ..
                },
            ) => match sample_time {
                None | Some(SampleTimeSpec::Variable) => None,
                Some(SampleTimeSpec::Periodic { period, .. }) => {
                    Some((period - time_since_sample).max(0.0))
                }
            },
            (
                BlockKind::OctBlock { sample_time, .. },
                BlockState::OctBlock {
                    time_since_sample,
                    next_hit_dt,
                    ..
                },
            ) => time_until_due(
                sample_threshold(sample_time.as_ref(), *next_hit_dt),
                *time_since_sample,
            ),
            (
                BlockKind::DiscreteStateSpace { sample_time, .. }
                | BlockKind::DiscreteTransferFunction { sample_time, .. },
                BlockState::DiscreteDynamic {
                    time_since_sample, ..
                },
            ) => match sample_time {
                SampleTimeSpec::Periodic { period, .. } => {
                    Some((period - time_since_sample).max(0.0))
                }
                SampleTimeSpec::Variable => None, // rejected at parse time for this kind
            },
            (
                BlockKind::DiscretePid { sample_time, .. },
                BlockState::DiscretePid {
                    time_since_sample, ..
                },
            ) => match sample_time {
                SampleTimeSpec::Periodic { period, .. } => {
                    Some((period - time_since_sample).max(0.0))
                }
                SampleTimeSpec::Variable => None, // rejected at parse time for this kind
            },
            _ => None,
        })
        .fold(None, |acc, dt| match acc {
            None => Some(dt),
            Some(best) => Some(best.min(dt)),
        })
}

/// Something a `cscript` block reported during a step, attributed to the block (#65).
///
/// The engine calls one block at a time, so whatever the sink holds after a call came from the
/// block that just ran — the author writes `gsim_event(GSIM_WARNING, "flux", "...")` and never
/// has to name themselves.
///
/// Severity is the block's; the **action** is not. A block saying "stop the run" would decide
/// policy for a deck it cannot see, and the same library is used by different decks. The caller
/// maps this onto whatever vocabulary its log is written in.
///
/// One report on this channel is the runtime's own rather than a block's: `name ==`
/// [`SAMPLE_PERIOD_BELOW_STEP`], about the block in `block`, when that block's period is below
/// the step the solver took (#183). See that constant for why it travels here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockReport {
    pub block: String,
    /// `GSIM_INFO` (0), `GSIM_WARNING` (1) or `GSIM_ERROR` (2), as the block passed it.
    pub severity: i32,
    pub name: String,
    pub message: String,
}

/// What one evaluation of the block graph needs beyond the blocks themselves.
///
/// Grouped rather than passed one by one: these five travel together, every caller has all of
/// them, and the call site reads as "evaluate these blocks, for this step" instead of as seven
/// positional arguments whose order is the only thing distinguishing `t` from `dt`.
struct StepInputs<'a> {
    point_prev: &'a OperatingPoint,
    prev_outputs: &'a BTreeMap<String, SignalValue>,
    t: f64,
    dt: f64,
    /// Where a `cscript` block's published values arrive (#65). Drained immediately after each
    /// block's own call, which is what attributes a value to the block that published it: the
    /// engine calls one block at a time, so whatever is in the sink after a call came from it.
    cscript_registry: &'a CScriptRegistry,
    /// Where each clamping block's `clamped(NAME)` flag is written, by block index (#63). One
    /// entry per block when a caller asked for any indicator, and empty when it asked for none,
    /// so such a run does nothing more than a bounds check that fails, and only in the four
    /// arms that can clamp. Written here and published into the outputs only once a step is
    /// accepted -- see [`publish_indicators`] for why not straight into the map.
    clamp_flags: &'a mut [bool],
}

fn evaluate_blocks(
    blocks: &[BlockInstance],
    order: &[usize],
    block_states: &mut [BlockState],
    step: StepInputs<'_>,
) -> Result<(BTreeMap<String, SignalValue>, Vec<BlockReport>), DaeError> {
    let StepInputs {
        point_prev,
        prev_outputs,
        t,
        dt,
        cscript_registry,
        clamp_flags,
    } = step;
    let mut outputs: BTreeMap<String, SignalValue> = BTreeMap::new();
    // Carried out beside the outputs rather than through a channel of their own, so a report
    // and the step it belongs to cannot be separated: only an accepted step's map reaches
    // `on_step`, and these travel with it.
    let mut reports: Vec<BlockReport> = Vec::new();
    let resolve = |outputs: &BTreeMap<String, SignalValue>,
                   signal: &Signal|
     -> Result<SignalValue, DaeError> {
        match signal {
            Signal::Block(name) => outputs
                .get(name)
                .cloned()
                .ok_or_else(|| DaeError::UnknownBlockInput(name.clone())),
            Signal::BlockPrev(name) => Ok(prev_outputs
                .get(name)
                .cloned()
                .unwrap_or(SignalValue::Scalar(0.0))),
        }
    };

    for &i in order {
        let block = &blocks[i];
        let state = &mut block_states[i];
        let input_vals: Vec<SignalValue> = block
            .inputs
            .iter()
            .map(|s| resolve(&outputs, s))
            .collect::<Result<_, _>>()?;

        let value: SignalValue = match (&block.kind, state) {
            (BlockKind::Const(v), _) => match v {
                ConstValue::Scalar(x) => SignalValue::Scalar(*x),
                ConstValue::Vector(xs) => SignalValue::Vector(xs.clone()),
            },
            (BlockKind::Time, _) => SignalValue::Scalar(t),
            (BlockKind::Phys2Sig(target), _) => {
                SignalValue::Scalar(phys2sig_value(target, point_prev))
            }
            (BlockKind::Sig2Phys { .. }, _) => {
                let value = require_all_scalar(&block.name, &input_vals)?[0];
                // Refused here, before the circuit sees it, so a non-finite drive is blamed on
                // the block that computed it rather than on the solve (#273).
                if !value.is_finite() {
                    return Err(DaeError::NonFiniteDrive {
                        converter: block.name.clone(),
                        input: match &block.inputs[0] {
                            Signal::Block(name) => name.clone(),
                            Signal::BlockPrev(name) => format!("prev:{name}"),
                        },
                    });
                }
                SignalValue::Scalar(value)
            }
            (BlockKind::Pwc { points, repeat }, _) => {
                let t_eval = periodic_time(t, points, *repeat);
                SignalValue::Scalar(hold_at(points, t_eval))
            }
            (BlockKind::Pwl { points, repeat }, _) => {
                let t_eval = periodic_time(t, points, *repeat);
                SignalValue::Scalar(linear_at(points, t_eval))
            }
            (
                BlockKind::FileWave {
                    columns,
                    output_names,
                    interp,
                    after,
                    ..
                },
                _,
            ) => {
                // Every channel but the first is published under its own top-level name, the
                // same convention `CoordinateTransform` and `CScript` use. The first is this
                // block's own value, returned below.
                for (name, points) in output_names.iter().zip(columns.iter()).skip(1) {
                    outputs.insert(
                        name.clone(),
                        SignalValue::Scalar(file_wave_at(points, t, *interp, *after)),
                    );
                }
                SignalValue::Scalar(match columns.first() {
                    Some(points) => file_wave_at(points, t, *interp, *after),
                    None => 0.0,
                })
            }
            (BlockKind::Waveform(f), _) => SignalValue::Scalar(f.value_at(t)),
            (BlockKind::Sum(signs), _) => {
                if input_vals
                    .iter()
                    .all(|v| matches!(v, SignalValue::Scalar(_)))
                {
                    let scalars = require_all_scalar(&block.name, &input_vals)?;
                    SignalValue::Scalar(math_ops::sum(&scalars, signs))
                } else {
                    let n = require_uniform_vectors(&block.name, &input_vals)?;
                    let out: Vec<f64> = (0..n)
                        .map(|i| {
                            let elems: Vec<f64> =
                                input_vals.iter().map(|v| broadcast_at(v, i)).collect();
                            math_ops::sum(&elems, signs)
                        })
                        .collect();
                    SignalValue::Vector(out)
                }
            }
            (BlockKind::Gain(k), _) => match k {
                GainValue::Scalar(k) => match &input_vals[0] {
                    SignalValue::Scalar(x) => SignalValue::Scalar(math_ops::gain(*k, *x)),
                    SignalValue::Vector(xs) => {
                        SignalValue::Vector(xs.iter().map(|&x| math_ops::gain(*k, x)).collect())
                    }
                },
                GainValue::Matrix(mat) => {
                    let n = mat.first().map_or(0, |row| row.len());
                    let SignalValue::Vector(x) = &input_vals[0] else {
                        return Err(DaeError::VectorSignalNotSupported {
                            block: block.name.clone(),
                        });
                    };
                    if x.len() != n {
                        return Err(DaeError::VectorSignalSizeMismatch {
                            block: block.name.clone(),
                            expected: n,
                            got: x.len(),
                        });
                    }
                    let y: Vec<f64> = mat
                        .iter()
                        .map(|row| row.iter().zip(x).map(|(a, b)| a * b).sum())
                        .collect();
                    SignalValue::Vector(y)
                }
            },
            (BlockKind::Product, _) => {
                if input_vals
                    .iter()
                    .all(|v| matches!(v, SignalValue::Scalar(_)))
                {
                    let scalars = require_all_scalar(&block.name, &input_vals)?;
                    SignalValue::Scalar(math_ops::product(&scalars))
                } else {
                    let n = require_uniform_vectors(&block.name, &input_vals)?;
                    let out: Vec<f64> = (0..n)
                        .map(|i| {
                            let elems: Vec<f64> =
                                input_vals.iter().map(|v| broadcast_at(v, i)).collect();
                            math_ops::product(&elems)
                        })
                        .collect();
                    SignalValue::Vector(out)
                }
            }
            (
                BlockKind::Pwm {
                    freq_hz,
                    red,
                    fed,
                    output_names,
                },
                _,
            ) => {
                let theta = sawtooth_carrier(t, *freq_hz);
                let duty = require_all_scalar(&block.name, &input_vals)?[0];
                let (main, complement) = math_ops::complementary_pwm_with_deadtime(
                    theta,
                    duty,
                    red * freq_hz,
                    fed * freq_hz,
                );
                SignalValue::Scalar(emit_complementary_pair(
                    &mut outputs,
                    output_names,
                    main,
                    complement,
                ))
            }
            (BlockKind::Saturation(limit), _) => {
                if let Some(flag) = clamp_flags.get_mut(i) {
                    // `saturation` is `limit(x, -limit, limit)`: the output differs from the
                    // input exactly when the input is past either bound. Compared rather than
                    // read off `output != input`, which a `NaN` input would make true.
                    let past = |x: f64| x < -*limit || x > *limit;
                    let clamped = match &input_vals[0] {
                        SignalValue::Scalar(x) => past(*x),
                        SignalValue::Vector(xs) => xs.iter().any(|&x| past(x)),
                    };
                    *flag = clamped;
                }
                match &input_vals[0] {
                    SignalValue::Scalar(x) => SignalValue::Scalar(math_ops::saturation(*x, *limit)),
                    SignalValue::Vector(xs) => SignalValue::Vector(
                        xs.iter()
                            .map(|&x| math_ops::saturation(x, *limit))
                            .collect(),
                    ),
                }
            }
            (BlockKind::Table(points), _) => match &input_vals[0] {
                SignalValue::Scalar(x) => {
                    SignalValue::Scalar(continuous_blocks::waveform_arithmetic::table(*x, points))
                }
                SignalValue::Vector(xs) => SignalValue::Vector(
                    xs.iter()
                        .map(|&x| continuous_blocks::waveform_arithmetic::table(x, points))
                        .collect(),
                ),
            },
            (BlockKind::MathFn1(f), _) => match &input_vals[0] {
                SignalValue::Scalar(x) => SignalValue::Scalar(f.call(*x)),
                SignalValue::Vector(xs) => {
                    SignalValue::Vector(xs.iter().map(|&x| f.call(x)).collect())
                }
            },
            (BlockKind::MathFn2(f), _) => {
                match common_vector_len(&block.name, &[&input_vals[0], &input_vals[1]])? {
                    None => SignalValue::Scalar(f.call(
                        input_vals[0].as_scalar().expect("checked Scalar above"),
                        input_vals[1].as_scalar().expect("checked Scalar above"),
                    )),
                    Some(n) => SignalValue::Vector(
                        (0..n)
                            .map(|i| {
                                f.call(
                                    broadcast_at(&input_vals[0], i),
                                    broadcast_at(&input_vals[1], i),
                                )
                            })
                            .collect(),
                    ),
                }
            }
            (BlockKind::MathFn3(f), _) => {
                if let (continuous_blocks::MathFn3::Limit, Some(flag)) = (f, clamp_flags.get_mut(i))
                {
                    // `limit(x, y, z)` clamps `x` to the span of `y` and `z`, in either order.
                    let past = |x: f64, y: f64, z: f64| x < y.min(z) || x > y.max(z);
                    let clamped = match common_vector_len(
                        &block.name,
                        &[&input_vals[0], &input_vals[1], &input_vals[2]],
                    )? {
                        None => past(
                            input_vals[0].as_scalar().expect("checked Scalar above"),
                            input_vals[1].as_scalar().expect("checked Scalar above"),
                            input_vals[2].as_scalar().expect("checked Scalar above"),
                        ),
                        Some(n) => (0..n).any(|k| {
                            past(
                                broadcast_at(&input_vals[0], k),
                                broadcast_at(&input_vals[1], k),
                                broadcast_at(&input_vals[2], k),
                            )
                        }),
                    };
                    *flag = clamped;
                }
                match common_vector_len(
                    &block.name,
                    &[&input_vals[0], &input_vals[1], &input_vals[2]],
                )? {
                    None => SignalValue::Scalar(f.call(
                        input_vals[0].as_scalar().expect("checked Scalar above"),
                        input_vals[1].as_scalar().expect("checked Scalar above"),
                        input_vals[2].as_scalar().expect("checked Scalar above"),
                    )),
                    Some(n) => SignalValue::Vector(
                        (0..n)
                            .map(|i| {
                                f.call(
                                    broadcast_at(&input_vals[0], i),
                                    broadcast_at(&input_vals[1], i),
                                    broadcast_at(&input_vals[2], i),
                                )
                            })
                            .collect(),
                    ),
                }
            }
            (BlockKind::CoordinateTransform { kind, output_names }, _) => {
                let flat = flatten(&input_vals);
                let outs = kind.call(&flat);
                // Same convention as BlockKind::CScript below: the block's own name is bound to
                // the primary (first) output, any remaining output_names are inserted directly
                // under their own names. Output side stays scalar-only by design -- see
                // book/dev-guide/src/vector-signals.md, category 9.
                for (name, v) in output_names.iter().zip(outs.iter()).skip(1) {
                    outputs.insert(name.clone(), SignalValue::Scalar(*v));
                }
                SignalValue::Scalar(outs[0])
            }
            (BlockKind::Pid { clamp, .. }, BlockState::Dynamic { state_space, x }) => {
                let scalars = require_all_scalar(&block.name, &input_vals)?;
                let (lo, hi) = match clamp {
                    PidClamp::Fixed(lo, hi) => (*lo, *hi),
                    PidClamp::Dynamic => (scalars[1], scalars[2]),
                };
                let error = [scalars[0]];
                let tentative_x = state_space.rk4_step(x, &error, dt);
                let tentative_output = state_space.output(&tentative_x, &error)[0];
                let saturating_further = (tentative_output >= hi && error[0] > 0.0)
                    || (tentative_output <= lo && error[0] < 0.0);
                // The anti-windup clamp acting is exactly when the output is not the
                // unclamped controller's: the tentative step is refused and the held state's
                // output is clamped instead.
                if let Some(flag) = clamp_flags.get_mut(i) {
                    *flag = saturating_further;
                }
                SignalValue::Scalar(if saturating_further {
                    state_space.output(x, &error)[0].clamp(lo, hi)
                } else {
                    *x = tentative_x;
                    tentative_output
                })
            }
            (BlockKind::TransferFunction(_), BlockState::Dynamic { state_space, x }) => {
                // Genuinely SISO by definition -- a rational N(s)/D(s) has no matrix
                // generalization the way StateSpace's own (A,B,C,D) does. Reject a Vector input
                // the same way Pid/Vco/Hysteresis do, rather than silently flattening.
                let u = require_all_scalar(&block.name, &input_vals)?;
                *x = state_space.rk4_step(x, &u, dt);
                SignalValue::Scalar(state_space.output(x, &u)[0])
            }
            (BlockKind::StateSpace(_), BlockState::Dynamic { state_space, x }) => {
                // Genuinely MIMO: state_space.inputs()/outputs() are not constrained to 1 --
                // see BlockKind::StateSpace's own doc comment. Inputs flatten the same way
                // CoordinateTransform/Pmsm/cscript's do; the *total* flattened length must
                // match this system's own declared input count exactly (a mismatch can only be
                // known here, not at parse time, since a vector-valued upstream signal's own
                // length isn't visible from netlist text alone).
                let u = flatten(&input_vals);
                let expected = state_space.inputs();
                if u.len() != expected {
                    return Err(DaeError::VectorSignalSizeMismatch {
                        block: block.name.clone(),
                        expected,
                        got: u.len(),
                    });
                }
                *x = state_space.rk4_step(x, &u, dt);
                let y = state_space.output(x, &u);
                if y.len() == 1 {
                    SignalValue::Scalar(y[0])
                } else {
                    SignalValue::Vector(y)
                }
            }
            (
                BlockKind::DiscreteStateSpace { sample_time, .. },
                BlockState::DiscreteDynamic {
                    state_space,
                    x,
                    time_since_sample,
                    last_output,
                },
            ) => {
                // Genuinely MIMO, same flattening rule as BlockKind::StateSpace's own continuous
                // arm above -- but a discrete system's own output is only defined at its own
                // sample instants (see BlockKind::CScript's zero-order-hold gating, reused
                // unchanged here): `last_output` is held on every step this block isn't due.
                let period = match sample_time {
                    SampleTimeSpec::Periodic { period, .. } => *period,
                    SampleTimeSpec::Variable => unreachable!(
                        "general-mna's parse_required_periodic_sample_time already rejected \
                         ts=variable for kind=discretestatespace"
                    ),
                };
                let (due, _) = advance_sample_clock(time_since_sample, Some(period), dt);
                if due {
                    let u = flatten(&input_vals);
                    let expected = state_space.inputs();
                    if u.len() != expected {
                        return Err(DaeError::VectorSignalSizeMismatch {
                            block: block.name.clone(),
                            expected,
                            got: u.len(),
                        });
                    }
                    *x = state_space.discrete_step(x, &u);
                    *last_output = state_space.output(x, &u);
                }
                if last_output.len() == 1 {
                    SignalValue::Scalar(last_output[0])
                } else {
                    SignalValue::Vector(last_output.clone())
                }
            }
            (
                BlockKind::DiscreteTransferFunction { sample_time, .. },
                BlockState::DiscreteDynamic {
                    state_space,
                    x,
                    time_since_sample,
                    last_output,
                },
            ) => {
                // Genuinely SISO, same rejection of a Vector input as the continuous
                // BlockKind::TransferFunction arm above.
                let period = match sample_time {
                    SampleTimeSpec::Periodic { period, .. } => *period,
                    SampleTimeSpec::Variable => unreachable!(
                        "general-mna's parse_required_periodic_sample_time already rejected \
                         ts=variable for kind=discretetf"
                    ),
                };
                let (due, _) = advance_sample_clock(time_since_sample, Some(period), dt);
                if due {
                    let u = require_all_scalar(&block.name, &input_vals)?;
                    *x = state_space.discrete_step(x, &u);
                    *last_output = state_space.output(x, &u);
                }
                SignalValue::Scalar(last_output.first().copied().unwrap_or(0.0))
            }
            (
                BlockKind::DiscretePid {
                    pid,
                    clamp,
                    sample_time,
                },
                BlockState::DiscretePid {
                    state,
                    time_since_sample,
                    last_output,
                    clamped,
                },
            ) => {
                let period = match sample_time {
                    SampleTimeSpec::Periodic { period, .. } => *period,
                    SampleTimeSpec::Variable => unreachable!(
                        "general-mna's parse_required_periodic_sample_time already rejected \
                         ts=variable for kind=discretepid"
                    ),
                };
                let scalars = require_all_scalar(&block.name, &input_vals)?;
                let (lo, hi) = match clamp {
                    PidClamp::Fixed(lo, hi) => (*lo, *hi),
                    PidClamp::Dynamic => (scalars[1], scalars[2]),
                };
                let error = scalars[0];
                let (due, _) = advance_sample_clock(time_since_sample, Some(period), dt);
                if due {
                    // Same tentative-step/reject anti-windup as BlockKind::Pid's own continuous
                    // arm above, adapted to a discrete recursion: step a *copy* of the state,
                    // and only commit it if doing so wouldn't push the output further past
                    // whichever bound it's already saturating against -- the discrete
                    // counterpart to "don't integrate the error further while already clamped."
                    let mut tentative_state = *state;
                    let tentative_output = pid.step(&mut tentative_state, error);
                    let saturating_further = (tentative_output >= hi && error > 0.0)
                        || (tentative_output <= lo && error < 0.0);
                    *clamped = saturating_further;
                    *last_output = if saturating_further {
                        tentative_output.clamp(lo, hi)
                    } else {
                        *state = tentative_state;
                        tentative_output
                    };
                }
                // Held between samples, like the output: a step that holds a clamped sample's
                // output is still answering with something other than the unclamped
                // controller's.
                if let Some(flag) = clamp_flags.get_mut(i) {
                    *flag = *clamped;
                }
                SignalValue::Scalar(*last_output)
            }
            (BlockKind::Vco(_), BlockState::Vco { vco, phase }) => {
                let u = require_all_scalar(&block.name, &input_vals)?;
                *phase = vco.step(*phase, u[0], dt);
                SignalValue::Scalar(*phase)
            }
            (
                BlockKind::PhaseShiftPwm {
                    red,
                    fed,
                    output_names,
                    ..
                },
                BlockState::PhaseShiftPwm { osc, phase },
            ) => {
                let u = require_all_scalar(&block.name, &input_vals)?;
                let freq_command = u[0];
                let phase_offset = u[1];
                let duty = u[2];
                *phase = osc.step(*phase, freq_command, dt);
                let actual_freq = freq_command.clamp(osc.f_min, osc.f_max);
                let theta = (*phase + phase_offset).rem_euclid(1.0);
                let (main, complement) = math_ops::complementary_pwm_with_deadtime(
                    theta,
                    duty,
                    red * actual_freq,
                    fed * actual_freq,
                );
                SignalValue::Scalar(emit_complementary_pair(
                    &mut outputs,
                    output_names,
                    main,
                    complement,
                ))
            }
            (BlockKind::Pmsm { output_names, .. }, BlockState::Pmsm { pmsm, x }) => {
                let flat = flatten(&input_vals);
                *x = pmsm.step(*x, flat[0], flat[1], flat[2], dt);
                let [id, iq, omega_m, theta_e] = *x;
                let full = [id, iq, omega_m, Pmsm::theta_e_wrapped(theta_e)];
                for (name, v) in output_names.iter().zip(full.iter()).skip(1) {
                    outputs.insert(name.clone(), SignalValue::Scalar(*v));
                }
                SignalValue::Scalar(full[0])
            }
            (BlockKind::Hysteresis(_), BlockState::Hysteresis { hysteresis, on }) => {
                let u = require_all_scalar(&block.name, &input_vals)?;
                *on = hysteresis.step(*on, u[0]);
                SignalValue::Scalar(if *on { 1.0 } else { 0.0 })
            }
            (BlockKind::LogicGate(op), _) => {
                // Purely combinational -- no BlockState variant at all (matches `_` above,
                // same as Sum/Gain), recomputed fresh from this step's own inputs every time.
                let u = require_all_scalar(&block.name, &input_vals)?;
                let bits: Vec<bool> = u.iter().map(|&x| as_bool(x)).collect();
                SignalValue::Scalar(from_bool(op.call(&bits)))
            }
            (BlockKind::SrLatch { priority }, BlockState::SrLatch { q }) => {
                let u = require_all_scalar(&block.name, &input_vals)?;
                let (set, reset) = (as_bool(u[0]), as_bool(u[1]));
                *q = srlatch_next(*q, set, reset, *priority);
                SignalValue::Scalar(from_bool(*q))
            }
            (BlockKind::FlipFlop { kind, .. }, BlockState::FlipFlop { q, prev_clk }) => {
                let u = require_all_scalar(&block.name, &input_vals)?;
                let clk = u[0];
                // Input order, fixed by system_builder.rs's own parsing: [clk, data_inputs...,
                // reset?] -- `kind.input_count()` data inputs right after clk, an optional
                // trailing reset beyond that (present iff `u.len()` has one more entry than
                // `1 + kind.input_count()` accounts for).
                let data = &u[1..1 + kind.input_count()];
                let reset_asserted = u.get(1 + kind.input_count()).is_some_and(|&r| as_bool(r));
                if rising_edge(clk, *prev_clk) {
                    let bits: Vec<bool> = data.iter().map(|&x| as_bool(x)).collect();
                    *q = if reset_asserted {
                        false
                    } else {
                        kind.next_state(*q, &bits)
                    };
                }
                *prev_clk = clk;
                SignalValue::Scalar(from_bool(*q))
            }
            (
                BlockKind::Counter {
                    up_down, modulus, ..
                },
                BlockState::Counter { count, prev_clk },
            ) => {
                let u = require_all_scalar(&block.name, &input_vals)?;
                let clk = u[0];
                // Same fixed input order system_builder.rs's own "counter" arm builds:
                // [clk, up_down?, reset?] -- both optional, in that order when both present.
                let mut idx = 1;
                let up_down_asserted = if *up_down {
                    let v = as_bool(u[idx]);
                    idx += 1;
                    v
                } else {
                    true // no up_down= wired: always increments
                };
                let reset_asserted = u.get(idx).is_some_and(|&r| as_bool(r));
                if rising_edge(clk, *prev_clk) {
                    if reset_asserted {
                        *count = 0;
                    } else if up_down_asserted {
                        *count += 1;
                    } else {
                        *count -= 1;
                    }
                    if let Some(m) = modulus {
                        *count = count.rem_euclid(*m as i64);
                    }
                }
                *prev_clk = clk;
                SignalValue::Scalar(*count as f64)
            }
            (
                BlockKind::CScript {
                    output_names,
                    sample_time,
                    xc_count,
                    ..
                },
                BlockState::CScript {
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                },
            ) => {
                // sample_time = None: run every step, exactly like every other dynamic block.
                // sample_time = Some(Periodic{period,offset}): accumulate circuit dt until the
                // current threshold is reached, then run once with the *accumulated* elapsed
                // time as this call's dt (not the much finer circuit dt), and hold the result
                // (zero-order hold) on every step in between -- see BlockKind::CScript's own
                // doc comment for why. sample_time = Some(Variable): identical accumulator
                // mechanics, but the threshold itself (`next_hit_dt`) is whatever the block's
                // own cscript_next_sample_hit last returned, instead of a fixed `period`. This
                // same "due" gating governs xc's own RK4 step too: a block that wants xc to
                // integrate continuously every circuit step should simply leave sample_time
                // unset, the same way any other continuously-evaluated block already works here
                // -- xc never advances on a step this block isn't "due" on, exactly like
                // last_output is held rather than recomputed on those steps.
                let threshold = sample_threshold(sample_time.as_ref(), *next_hit_dt);
                let (due, elapsed) = advance_sample_clock(time_since_sample, threshold, dt);
                if due {
                    // Flattened the same way StateSpace/CoordinateTransform/Pmsm's inputs are --
                    // each declared `inputs=` entry independently scalar or vector, concatenated
                    // in order into the flat array cscript_output/cscript_output_xc/
                    // cscript_derivative already expect. No C ABI change needed for this.
                    let flat = flatten(&input_vals);
                    *last_output = if *xc_count > 0 {
                        // Step xc first, then compute output from the *new* xc -- the same
                        // "step state, then compute output from the updated state" ordering
                        // BlockKind::StateSpace/TransferFunction's own arm above uses.
                        *xc = instance.rk4_step_xc(xc, &flat, elapsed);
                        instance.call_xc(&flat, elapsed, xc, output_names.len())
                    } else {
                        instance.call(&flat, elapsed, output_names.len())
                    };
                    // Optional, always a no-op if cscript_update wasn't exported -- the
                    // dedicated place `state`'s own discrete bookkeeping commits forward to the
                    // next step, called with this same step's already-integrated xc (empty when
                    // xc_count == 0). See cscript_ffi's own module doc comment, "The optional
                    // discrete-state update function."
                    instance.update(&flat, elapsed, xc);
                    if matches!(sample_time, Some(SampleTimeSpec::Variable)) {
                        *next_hit_dt = instance.next_sample_hit(&flat, xc);
                    }
                    // Anything this block published during the calls above (#65), under
                    // `<block>.<name>` so it cannot collide with a block's own name and a
                    // reader can see which block it came from.
                    //
                    // These reach a caller only through an accepted step: `evaluate_blocks`
                    // builds a fresh map each time and only the accepted step's map is handed
                    // to `on_step`, so a rejected trial's values are discarded by construction
                    // rather than by a rule somebody has to remember.
                    for (name, value) in cscript_registry.drain_watches() {
                        outputs
                            .insert(format!("{}.{name}", block.name), SignalValue::Scalar(value));
                    }
                    // And anything it *said*, attributed to it because the engine calls one
                    // block at a time and this is immediately after its own call.
                    reports.extend(cscript_registry.drain_reports().into_iter().map(|r| {
                        BlockReport {
                            block: block.name.clone(),
                            severity: r.severity,
                            name: r.name,
                            message: r.message,
                        }
                    }));
                }
                // The primary value (this block's own name) is last_output[0], inserted below
                // like every other block; any additional declared output_names are inserted
                // here under their own names, so a downstream block can reference them
                // directly via Signal::Block(name) without needing to know they came from a
                // CScript block. Output side stays scalar-only by design (same as
                // CoordinateTransform/Pmsm above) -- see book/dev-guide/src/vector-signals.md,
                // category 10.
                for (name, v) in output_names.iter().zip(last_output.iter()).skip(1) {
                    outputs.insert(name.clone(), SignalValue::Scalar(*v));
                }
                SignalValue::Scalar(last_output.first().copied().unwrap_or(0.0))
            }
            #[cfg(feature = "python")]
            (
                BlockKind::PyBlock {
                    output_names,
                    sample_time,
                    xc_count,
                    ..
                },
                BlockState::PyBlock {
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                },
            ) => {
                // Identical sample_time/xc gating to BlockKind::CScript's own arm above -- see
                // its own comment for the full rationale, unchanged here.
                let threshold = sample_threshold(sample_time.as_ref(), *next_hit_dt);
                let (due, elapsed) = advance_sample_clock(time_since_sample, threshold, dt);
                if due {
                    // Unlike CScript's own flat C array, each declared input keeps its own
                    // scalar/vector shape here -- Python can express "a list of values, each
                    // either a float or an ndarray" naturally, so there's no need to flatten
                    // (see pyblock_ffi's own module doc comment).
                    let py_inputs: Vec<pyblock_ffi::PyInput> = input_vals
                        .iter()
                        .map(|v| match v {
                            SignalValue::Scalar(x) => pyblock_ffi::PyInput::Scalar(*x),
                            SignalValue::Vector(xs) => pyblock_ffi::PyInput::Vector(xs),
                        })
                        .collect();
                    *last_output = if *xc_count > 0 {
                        *xc = instance
                            .rk4_step_xc(xc, t, &py_inputs, elapsed)
                            .map_err(DaeError::PyBlock)?;
                        instance
                            .call_xc(t, elapsed, &py_inputs, xc, output_names.len())
                            .map_err(|e| DaeError::PyBlock(e.in_block(&block.name)))?
                    } else {
                        instance
                            .call(t, elapsed, &py_inputs, output_names.len())
                            .map_err(|e| DaeError::PyBlock(e.in_block(&block.name)))?
                    };
                    // Optional, always a no-op if update() wasn't defined -- see cscript's own
                    // arm above and pyblock_ffi's module doc comment, "The optional
                    // discrete-state update function."
                    if *xc_count > 0 {
                        instance
                            .update_xc(t, elapsed, &py_inputs, xc)
                            .map_err(DaeError::PyBlock)?;
                    } else {
                        instance
                            .update(t, elapsed, &py_inputs)
                            .map_err(DaeError::PyBlock)?;
                    }
                    if matches!(sample_time, Some(SampleTimeSpec::Variable)) {
                        *next_hit_dt = if *xc_count > 0 {
                            instance
                                .next_sample_hit_xc(t, elapsed, &py_inputs, xc)
                                .map_err(DaeError::PyBlock)?
                        } else {
                            instance
                                .next_sample_hit(t, elapsed, &py_inputs)
                                .map_err(DaeError::PyBlock)?
                        };
                    }
                }
                for (name, v) in output_names.iter().zip(last_output.iter()).skip(1) {
                    outputs.insert(name.clone(), SignalValue::Scalar(*v));
                }
                SignalValue::Scalar(last_output.first().copied().unwrap_or(0.0))
            }
            #[cfg(feature = "python")]
            (
                BlockKind::PyFunction {
                    output_names,
                    sample_time,
                    ..
                },
                BlockState::PyFunction {
                    instance,
                    time_since_sample,
                    last_output,
                },
            ) => {
                // Same sample_time gating as every other zero-order-hold block, just for *when*
                // this block is due -- unlike every other gated block, the elapsed time itself
                // is discarded: PyFunctionInstance::call has no dt parameter at all (a pure
                // function has no notion of elapsed time to hand it), so only `due` matters here.
                let due = match sample_time {
                    None => true,
                    // Variable is unreachable here -- rejected at parse time for PyFunction.
                    Some(SampleTimeSpec::Variable) => true,
                    Some(SampleTimeSpec::Periodic { period, .. }) => {
                        advance_sample_clock(time_since_sample, Some(*period), dt).0
                    }
                };
                if due {
                    let py_inputs: Vec<pyblock_ffi::PyInput> = input_vals
                        .iter()
                        .map(|v| match v {
                            SignalValue::Scalar(x) => pyblock_ffi::PyInput::Scalar(*x),
                            SignalValue::Vector(xs) => pyblock_ffi::PyInput::Vector(xs),
                        })
                        .collect();
                    *last_output = instance
                        .call(&py_inputs, output_names.len())
                        .map_err(|e| DaeError::PyBlock(e.in_block(&block.name)))?;
                }
                for (name, v) in output_names.iter().zip(last_output.iter()).skip(1) {
                    outputs.insert(name.clone(), SignalValue::Scalar(*v));
                }
                SignalValue::Scalar(last_output.first().copied().unwrap_or(0.0))
            }
            (
                BlockKind::OctFunc {
                    output_names,
                    sample_time,
                    function,
                    ..
                },
                BlockState::OctFunction {
                    session,
                    time_since_sample,
                    last_output,
                    ..
                },
            ) => {
                // Identical zero-order-hold "due" gating to PyFunction's own arm above -- see
                // its own comment for the full rationale. Same discard-elapsed-time rule too:
                // OctaveSession::call has no dt parameter, a pure function has no notion of
                // elapsed time to hand it.
                let due = match sample_time {
                    None => true,
                    // Variable is unreachable here -- rejected at parse time for OctFunc.
                    Some(SampleTimeSpec::Variable) => true,
                    Some(SampleTimeSpec::Periodic { period, .. }) => {
                        advance_sample_clock(time_since_sample, Some(*period), dt).0
                    }
                };
                if due {
                    // Unlike PyFunction (which keeps each declared input's own scalar/vector
                    // shape, via numpy), octave_ffi::OctaveSession::call takes a flat &[f64] of
                    // literal scalar arguments -- there is no vector-input support for octfunc
                    // (matching this crate's own scalar-only-outputs restriction, and the
                    // literal-numeric-argument protocol octave_ffi's own module doc comment
                    // documents), so every declared input must itself be a Scalar.
                    let flat_inputs = require_all_scalar(&block.name, &input_vals)?;
                    let called =
                        session
                            .borrow_mut()
                            .call(function, &flat_inputs, output_names.len());
                    *last_output = called.map_err(|error| {
                        DaeError::Octave(with_arity(
                            &mut session.borrow_mut(),
                            &block.name,
                            function,
                            flat_inputs.len(),
                            error,
                        ))
                    })?;
                }
                for (name, v) in output_names.iter().zip(last_output.iter()).skip(1) {
                    outputs.insert(name.clone(), SignalValue::Scalar(*v));
                }
                SignalValue::Scalar(last_output.first().copied().unwrap_or(0.0))
            }
            (
                BlockKind::OctBlock {
                    output_names,
                    sample_time,
                    xc_count,
                    function,
                    ..
                },
                BlockState::OctBlock {
                    session,
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                    has_update,
                },
            ) => {
                // Identical sample_time/xc "due" gating to CScript's/PyBlock's own arms above --
                // unlike OctFunc/PyFunction (stateless, elapsed time discarded), this block's
                // own contract functions take `t`/`dt` explicitly (see BlockKind::OctBlock's own
                // file-per-function table), so the accumulated `elapsed` matters here.
                let threshold = sample_threshold(sample_time.as_ref(), *next_hit_dt);
                let (due, elapsed) = advance_sample_clock(time_since_sample, threshold, dt);
                if due {
                    // No vector-input support -- same scalar-only restriction OctFunc already
                    // has (see octave_ffi's own literal-numeric-argument protocol).
                    let flat_inputs = require_all_scalar(&block.name, &input_vals)?;
                    // `args` is [t, dt, u0, u1, ...] -- the exact positional shape every
                    // t/dt-taking contract function expects after its own leading `state`.
                    let mut args = Vec::with_capacity(2 + flat_inputs.len());
                    args.push(t);
                    args.push(elapsed);
                    args.extend_from_slice(&flat_inputs);

                    *last_output = if *xc_count > 0 {
                        // Step xc first (RK4, via <function>_derivative -- pure, never touches
                        // this instance's own opaque state slot), then compute output from the
                        // *new* xc -- same "step state, then compute output from the updated
                        // state" ordering CScript's/PyBlock's own xc arms use. Derivative's own
                        // args exclude t/dt (see the file-per-function table).
                        *xc = session
                            .borrow_mut()
                            .rk4_step_xc_stateful(
                                &format!("{function}_derivative"),
                                instance,
                                xc,
                                &flat_inputs,
                                elapsed,
                            )
                            .map_err(DaeError::Octave)?;
                        session
                            .borrow_mut()
                            .call_stateful(
                                &format!("{function}_output_xc"),
                                instance,
                                &args,
                                Some(xc),
                                output_names.len(),
                            )
                            .map_err(DaeError::Octave)?
                    } else {
                        session
                            .borrow_mut()
                            .call_stateful(function, instance, &args, None, output_names.len())
                            .map_err(DaeError::Octave)?
                    };
                    // Optional, a no-op if <function>_update.m wasn't found at construction --
                    // the dedicated place discrete bookkeeping commits forward to the next step,
                    // same role CScript's/PyBlock's own optional update has.
                    if *has_update {
                        session
                            .borrow_mut()
                            .call_stateful(&format!("{function}_update"), instance, &args, None, 0)
                            .map_err(DaeError::Octave)?;
                    }
                    if matches!(sample_time, Some(SampleTimeSpec::Variable)) {
                        *next_hit_dt = session
                            .borrow_mut()
                            .call_readonly_stateful(
                                &format!("{function}_next_sample_hit"),
                                instance,
                                &args,
                                None,
                                1,
                            )
                            .map_err(DaeError::Octave)?[0];
                    }
                }
                for (name, v) in output_names.iter().zip(last_output.iter()).skip(1) {
                    outputs.insert(name.clone(), SignalValue::Scalar(*v));
                }
                SignalValue::Scalar(last_output.first().copied().unwrap_or(0.0))
            }
            _ => unreachable!("BlockState variant always matches its BlockKind"),
        };
        outputs.insert(block.name.clone(), value);
    }
    Ok((outputs, reports))
}

/// Rejects a `kind=sig2phys` converter that was *wired into* the physical network — i.e. a block
/// whose own name is also used as a node on some element line — before any system is built or any
/// step is solved. See [`DaeError::Sig2PhysUsedAsCircuitNode`] for the full rationale; the short
/// version is that a `Sig2Phys` block has no terminals and stamps nothing, so such a net is an
/// ordinary undriven node that silently solves to `0` instead of failing.
///
/// Call this with the *flattened* statements ([`general_mna::parse_and_flatten`]), so a converter
/// wired inside a `.subckt` body is caught under its final, flattened node name too.
///
/// Node names are compared case-insensitively (ASCII), because the netlist grammar itself treats
/// `A` and `a` as one node — writing `R1 vdrv 0 1k` against a converter declared `VDRV` is the
/// same mistake, and must produce the same error.
pub fn reject_sig2phys_wired_into_circuit(
    statements: &[general_spice_core::ast::Statement],
    blocks: &[BlockInstance],
) -> Result<(), DaeError> {
    // Only `Sig2Phys` blocks are checked, not every block kind: it is the only kind that claims
    // to drive the physical domain at all, so it is the only one anybody is tempted to draw a
    // wire from. (Wiring any *other* block's name as a node is the same silent-zero shape, but
    // rejecting every block/node name collision outright would also reject the harmless, and
    // plausible, habit of naming a `kind=phys2sig` probe after the node it measures.)
    let converters: BTreeMap<String, &str> = blocks
        .iter()
        .filter(|b| matches!(b.kind, BlockKind::Sig2Phys { .. }))
        .map(|b| (b.name.to_ascii_lowercase(), b.name.as_str()))
        .collect();
    if converters.is_empty() {
        return Ok(());
    }
    for statement in statements {
        let general_spice_core::ast::Statement::ElementInstance(element) = statement else {
            continue;
        };
        for node in &element.nodes {
            if let Some(declared) = converters.get(&node.to_ascii_lowercase()) {
                return Err(DaeError::Sig2PhysUsedAsCircuitNode {
                    block: (*declared).to_string(),
                    element: element.name.clone(),
                    node: node.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Refuses, before any step, a diode the netlist and its device cards disagree about (#270):
///
/// - a `D` element with no `kind=ideal_diode` or `kind=ideal_switch` card naming it has no
///   piecewise-linear parameters, and used to reach the solver as an unresolved `<name>_Ioff`
///   symbol ([`DaeError::DiodeWithoutParameters`]);
/// - a `kind=ideal_diode` card naming no `D` element ([`DaeError::UnknownDiodeInput`]), which
///   used to be found only at the first step, with no line.
///
/// Both carry the netlist line of the statement they are about. Names compare without case,
/// as the netlist's do.
pub fn reject_diode_declaration_mismatch<D, S>(
    statements: &[general_spice_core::ast::Statement],
    ideal_diodes: &BTreeMap<String, D>,
    ideal_switches: &BTreeMap<String, S>,
) -> Result<(), DaeError> {
    use general_spice_core::ast::Statement;
    let declared = |name: &str| {
        ideal_diodes.keys().any(|k| k.eq_ignore_ascii_case(name))
            || ideal_switches.keys().any(|k| k.eq_ignore_ascii_case(name))
    };
    let mut elements = Vec::new();
    for statement in statements {
        if let Statement::ElementInstance(element) = statement {
            if element.device_letter == 'D' {
                if !declared(&element.name) {
                    return Err(DaeError::DiodeWithoutParameters {
                        element: element.name.clone(),
                        line: Some(element.span.start),
                    });
                }
                elements.push(element.name.as_str());
            }
        }
    }
    for name in ideal_diodes.keys() {
        if elements.iter().any(|e| e.eq_ignore_ascii_case(name)) {
            continue;
        }
        let line = statements.iter().find_map(|statement| match statement {
            Statement::BlockInstance(card) if card.name.eq_ignore_ascii_case(name) => {
                Some(card.span.start)
            }
            _ => None,
        });
        return Err(DaeError::UnknownDiodeInput {
            name: name.clone(),
            line,
        });
    }
    Ok(())
}

fn resolve_gates(
    gates: &BTreeMap<String, GateBinding>,
    outputs: &BTreeMap<String, SignalValue>,
) -> BTreeMap<String, GateState> {
    gates
        .iter()
        .map(|(switch_name, binding)| (switch_name.clone(), binding.resolve(outputs)))
        .collect()
}

/// How a run interacts with checkpoints — see [`run_transient`].
#[derive(Default)]
pub struct CheckpointControl<'a> {
    /// Continue from this snapshot instead of from `x_initial`/`ic=`/rest. `t_final` is still
    /// absolute simulated time; a checkpoint at or past it yields an empty run.
    pub resume: Option<&'a Checkpoint>,
    /// Hand a fresh snapshot to `on_checkpoint` every time this much simulated time has passed
    /// since the last one (the first interval counts from the run's start). `None`: only the
    /// final snapshot is returned, none are handed out mid-run.
    pub every: Option<f64>,
    /// Receives each mid-run snapshot (see `every`). Typically writes it to a file.
    pub on_checkpoint: Option<&'a mut CheckpointSink<'a>>,
    /// Return the run's final state as a snapshot. Off by default so a run that never asked for
    /// a checkpoint (every pre-existing caller) is unaffected by an escape-hatch block whose
    /// state cannot be snapshotted -- see [`DaeError::CheckpointUnsupportedBlock`].
    pub final_snapshot: bool,
}

/// What [`CheckpointControl::on_checkpoint`] points at.
pub type CheckpointSink<'a> = dyn FnMut(&Checkpoint) -> Result<(), DaeError> + 'a;

/// What a completed run can say about itself, beyond the samples it streamed (#139).
///
/// Returned by [`run_transient`]. Its checkpointing predecessor used to return the final
/// checkpoint alone. A second thing a caller needs is the provenance of every `cscript` library
/// the run loaded: a `lib=` names a file, and nothing in a netlist says what that file was
/// compiled from or with which `-D` defines, so an artifact built at another sweep point loads
/// cleanly and the run exits 0 with somebody else's constants inside the block.
///
/// This engine does **not** judge whether the netlist and the artifact agree — it cannot,
/// without knowing the netlist's own parameters, and a false refusal on a correct deck would be
/// worse than the silence it replaced (#139 records why option 1 was refused). It reports. What
/// that buys is that a mismatch leaves a trace for everyone at once: the CLI user, an analysis
/// script reading the manifest, and a second front end that never heard of a build record.
///
/// Only a run that **completed** produces one. A run that fails has loaded its libraries too,
/// but it has no manifest to carry them and its error is the thing worth reading.
#[derive(Debug, Default)]
pub struct CompletedRun {
    /// The run's final state, when [`CheckpointControl::final_snapshot`] asked for one.
    pub final_checkpoint: Option<Checkpoint>,
    /// Every `cscript` library this run loaded, in path order, with what each can be shown to
    /// be — see [`LibraryProvenance`].
    ///
    /// Empty for a run with no `cscript` block, which is the common case and says exactly that:
    /// nothing was loaded, so there is nothing that could disagree.
    pub libraries: Vec<LibraryProvenance>,
}

/// Per-step values a run computes only for a caller that asked for them.
///
/// Each one is published into the accepted step's output map, under a name no block can have,
/// beside the blocks' own outputs -- the same map, and so the same accepted-step-only guarantee,
/// as a `cscript` block's published values (#65). Opt-in because each costs a map insertion per
/// step, and a run whose caller reads none of them should not pay for any.
#[derive(Debug, Default, Clone)]
pub struct Indicators {
    /// Blocks whose `clamped(NAME)` indicator to publish, under [`clamped_indicator`]`(NAME)`
    /// (#63): `1.0` on a step where the block's output differs from its unclamped value, else
    /// `0.0`.
    ///
    /// - `kind=saturation` and `kind=limit`: the input is past a bound. For a vector input, any
    ///   element is.
    /// - `kind=pid` and `kind=discretepid`: the anti-windup clamp acted -- the step that would
    ///   have pushed the output further past a bound was refused and the output clamped. A
    ///   discrete PID's indicator is decided at each sample and held with its output between
    ///   samples.
    ///
    /// A name that is none of these, or no block at all, publishes nothing: refusing it is the
    /// caller's business, since the caller has the line it was written on.
    pub clamped: BTreeSet<String>,
}

/// The output-map key [`Indicators::clamped`] publishes `block`'s indicator under, spelled
/// exactly as the rule quantity a deck writes: `clamped(NAME)`.
pub fn clamped_indicator(block: &str) -> String {
    format!("clamped({block})")
}

/// Adds an accepted step's indicators to the outputs `on_step` receives.
///
/// After the step is accepted and after `prev_outputs` is taken, not inside `evaluate_blocks`:
/// every entry of the output map is also copied, twice per step, into the symbol environment
/// the MNA system is evaluated against (`scalar_only`), and kept as the next step's
/// `prev_outputs` and in a checkpoint. An indicator is none of the circuit's business, so it
/// reaches the caller and nothing else. Measured, publishing four indicators from inside
/// `evaluate_blocks` cost about $1.4\,\mu\text{s}$ per step in the fold alone.
fn publish_indicators(
    outputs: &mut BTreeMap<String, SignalValue>,
    keys: &[Option<String>],
    flags: &[bool],
) {
    for (key, &on) in keys.iter().zip(flags) {
        if let Some(key) = key {
            outputs.insert(key.clone(), SignalValue::Scalar(if on { 1.0 } else { 0.0 }));
        }
    }
}

// The empty defaults a [`TransientRun`] starts from. `const`-constructible, so a run that names
// no devices or blocks borrows these rather than allocating its own.
static NO_DIODES: BTreeMap<String, IdealDiode> = BTreeMap::new();
static NO_SWITCHES: BTreeMap<String, IdealSwitch> = BTreeMap::new();
static NO_GATES: BTreeMap<String, GateBinding> = BTreeMap::new();
static NO_EXPECTED_DEFINES: BTreeMap<String, Vec<String>> = BTreeMap::new();
static NO_INDICATORS: Indicators = Indicators {
    clamped: BTreeSet::new(),
};

/// One transient run, described once (#189).
///
/// The engine's entry point used to take this description as a parameter list, repeated by
/// each of six `simulate_transient_with_blocks*` functions and forwarded positionally from one
/// to the next, with a new function for every new option. The owner's decision was one request
/// object. The run is described here, the closures go in [`TransientCallbacks`], and
/// [`run_transient`] is the one entry point. The optional behaviours (a step cap, checkpoints,
/// indicators) are fields with defaults, so a new option is a new field rather than a seventh
/// function.
///
/// Start from [`TransientRun::new`], which names what every run needs and leaves the circuit
/// with no devices, no blocks and no gates, then set what the run has:
///
/// ```ignore
/// let trace = TransientRun::new(netlist, Dialect::Ngspice, 1e-3, TimeStep::Fixed(1e-6))
///     .with_devices(&diodes, &ideal_switches)
///     .with_blocks(&blocks, &gates)
///     .shared_r_on(0.1)
///     .trace()?;
/// ```
///
/// The fields are public, so a struct literal with `..TransientRun::new(...)` works too.
/// [`crate::simulate_transient_gated`] and [`crate::simulate_closed_loop_run`], the two
/// fixed-step engines whose gates come from closures, take the same request.
pub struct TransientRun<'a> {
    /// The netlist text.
    pub source: &'a str,
    pub dialect: Dialect,
    /// The piecewise-linear diodes, by element name.
    pub diodes: &'a BTreeMap<String, IdealDiode>,
    /// The ideal switches, by element name.
    pub ideal_switches: &'a BTreeMap<String, IdealSwitch>,
    /// The block graph.
    pub blocks: &'a [BlockInstance],
    /// Which block drives each switch's gate.
    pub gates: &'a BTreeMap<String, GateBinding>,
    /// The on-resistance every gated-on ideal switch shares. `0.0` in [`TransientRun::new`],
    /// which is what `general_mna::build_system` reports for a deck with no switch.
    pub shared_r_on: f64,
    /// The initial state, or `None` for the deck's own `ic=` values and rest.
    pub x_initial: Option<&'a [f64]>,
    /// The end of the run, in absolute simulated time.
    pub t_final: f64,
    /// Fixed or adaptive stepping. See [`TimeStep`].
    pub step: TimeStep,
    /// How many accepted adaptive steps the run may take before it fails as
    /// [`DaeError::AdaptiveStepStalled`]. [`ADAPTIVE_STEP_HARD_CAP`] by default.
    pub max_adaptive_steps: usize,
    /// Resuming from, writing and returning checkpoints. None of them by default.
    pub checkpoints: CheckpointControl<'a>,
    /// Per-step values to publish beside the blocks' outputs. None by default.
    pub indicators: &'a Indicators,
    /// For each `cscript` block whose card said `expect=`, the defines it stated, each
    /// `NAME=VALUE` (#155). Checked against the build record beside the block's library before
    /// the first step; see [`crate::build_record`]. Empty by default.
    pub expected_defines: &'a BTreeMap<String, Vec<String>>,
}

impl<'a> TransientRun<'a> {
    /// A run of `source` to `t_final` with `step`, with no devices, no blocks, no gates,
    /// `shared_r_on = 0.0`, the deck's own initial state and every optional behaviour off.
    pub fn new(source: &'a str, dialect: Dialect, t_final: f64, step: TimeStep) -> Self {
        TransientRun {
            source,
            dialect,
            diodes: &NO_DIODES,
            ideal_switches: &NO_SWITCHES,
            blocks: &[],
            gates: &NO_GATES,
            shared_r_on: 0.0,
            x_initial: None,
            t_final,
            step,
            max_adaptive_steps: ADAPTIVE_STEP_HARD_CAP,
            checkpoints: CheckpointControl::default(),
            indicators: &NO_INDICATORS,
            expected_defines: &NO_EXPECTED_DEFINES,
        }
    }

    /// The run's diodes and ideal switches.
    pub fn with_devices(
        mut self,
        diodes: &'a BTreeMap<String, IdealDiode>,
        ideal_switches: &'a BTreeMap<String, IdealSwitch>,
    ) -> Self {
        self.diodes = diodes;
        self.ideal_switches = ideal_switches;
        self
    }

    /// The run's block graph and the gate each switch reads from it.
    pub fn with_blocks(
        mut self,
        blocks: &'a [BlockInstance],
        gates: &'a BTreeMap<String, GateBinding>,
    ) -> Self {
        self.blocks = blocks;
        self.gates = gates;
        self
    }

    /// See [`TransientRun::shared_r_on`](#structfield.shared_r_on).
    pub fn shared_r_on(mut self, shared_r_on: f64) -> Self {
        self.shared_r_on = shared_r_on;
        self
    }

    /// Start from this state rather than the deck's own.
    pub fn x_initial(mut self, x_initial: Option<&'a [f64]>) -> Self {
        self.x_initial = x_initial;
        self
    }

    /// See [`TransientRun::max_adaptive_steps`](#structfield.max_adaptive_steps).
    pub fn max_adaptive_steps(mut self, max_adaptive_steps: usize) -> Self {
        self.max_adaptive_steps = max_adaptive_steps;
        self
    }

    /// See [`CheckpointControl`].
    pub fn checkpoints(mut self, checkpoints: CheckpointControl<'a>) -> Self {
        self.checkpoints = checkpoints;
        self
    }

    /// The defines each `cscript` block's `expect=` stated, keyed by block name (#155). See
    /// [`crate::build_record`].
    pub fn expected_defines(mut self, expected: &'a BTreeMap<String, Vec<String>>) -> Self {
        self.expected_defines = expected;
        self
    }

    /// See [`Indicators`].
    pub fn indicators(mut self, indicators: &'a Indicators) -> Self {
        self.indicators = indicators;
        self
    }

    /// Runs it and keeps every accepted step, for a caller that wants the whole run back.
    ///
    /// The whole trace is held in memory. A run whose length is not known to be small should
    /// use [`run_transient`] and keep only what it needs: one real run drove a 14 GB machine
    /// into swap through exactly this kind of buffering.
    pub fn trace(self) -> Result<Vec<TransientWithBlocksStep>, DaeError> {
        let mut trace = Vec::new();
        run_transient(
            self,
            TransientCallbacks::on_step(|t, point, outputs| {
                trace.push((t, point, outputs));
                Ok(())
            }),
        )?;
        Ok(trace)
    }
}

/// What [`run_transient`] calls back into while it runs (#189).
///
/// Kept apart from [`TransientRun`], which describes the run, because these are what the caller
/// does with it. Both are generic rather than boxed, so a closure is inlined into the step loop
/// as it was when they were parameters.
pub struct TransientCallbacks<R, S> {
    /// What a `cscript` block said during a step (#65), delivered **only for a step that is
    /// accepted** and immediately before `on_step` for it. A rejected adaptive step re-runs the
    /// whole block graph, so a report delivered as it happened would describe a step that never
    /// took place, and the block cannot know which it was, while the loop can.
    pub on_report: R,
    /// Called once per accepted step, in order, with `(t, point, outputs)`. Returning `Err`
    /// ends the run with that error.
    pub on_step: S,
}

/// The `on_report` of a caller with nothing to do with a block's reports.
fn ignore_report(_: BlockReport) {}

impl<S> TransientCallbacks<fn(BlockReport), S>
where
    S: FnMut(f64, OperatingPoint, BTreeMap<String, SignalValue>) -> Result<(), DaeError>,
{
    /// Only `on_step`; a block's reports are dropped.
    pub fn on_step(on_step: S) -> Self {
        TransientCallbacks {
            on_report: ignore_report,
            on_step,
        }
    }
}

impl<R, S> TransientCallbacks<R, S> {
    /// The same callbacks, with `on_report` receiving a block's reports.
    pub fn with_reports<R2: FnMut(BlockReport)>(self, on_report: R2) -> TransientCallbacks<R2, S> {
        TransientCallbacks {
            on_report,
            on_step: self.on_step,
        }
    }
}

/// Runs a transient with every ideal switch's gate resolved from a [`GateBinding`] each step.
/// The one transient entry point (#189); see [`TransientRun`] for what a run is and
/// [`TransientCallbacks`] for what it calls back into.
///
/// There is no separate "closed-loop" entry point for a block-driven loop: a device gated by a
/// plain [`BlockKind::Hysteresis`] and one gated by a `Sum`-`Pid`-[`BlockKind::PhaseShiftPwm`]
/// chain that happens to read a [`BlockKind::Phys2Sig`] are resolved by exactly the same loop
/// below. Every [`GateBinding`] is `Block(name)`, reading whatever `name`'s current output
/// happens to be. `run.step` picks fixed or adaptive timing; see [`TimeStep`] and
/// [`AdaptiveConfig`]. Adaptive mode here cannot reuse [`step_control::adaptive_step`] directly
/// (that assumes a `dt`-independent `system`): this circuit's gate states, and so its `system`,
/// are themselves a function of `dt` through the block graph, so a rejected trial has to redo
/// block evaluation *and* gate resolution at the smaller `dt`, not just re-solve the same
/// system. See the retry loop below.
///
/// Holds nothing beyond one step's own data: a caller that writes each row out as it arrives
/// never pays for a full in-memory trace. [`TransientRun::trace`] is the caller that does.
///
/// Optionally *starts from* a [`Checkpoint`], hands one out every so often, and returns the
/// run's final state as one: see [`CheckpointControl`] and `checkpoint`'s module doc. A
/// `cscript` block whose library does not export the checkpoint state contract (the
/// `cscript_state_size`/`_write`/`_read` triple) is refused at the first snapshot as
/// [`DaeError::CheckpointUnsupportedBlock`], *not* up front, so a run that never asks for a
/// checkpoint is unaffected by its presence. `octblock` and `pyblock` need no opt-in.
pub fn run_transient<R, S>(
    run: TransientRun<'_>,
    callbacks: TransientCallbacks<R, S>,
) -> Result<CompletedRun, DaeError>
where
    R: FnMut(BlockReport),
    S: FnMut(f64, OperatingPoint, BTreeMap<String, SignalValue>) -> Result<(), DaeError>,
{
    let TransientRun {
        source,
        dialect,
        diodes,
        ideal_switches,
        blocks,
        gates,
        shared_r_on,
        x_initial,
        t_final,
        step,
        max_adaptive_steps,
        mut checkpoints,
        indicators,
        expected_defines,
    } = run;
    let TransientCallbacks {
        mut on_report,
        mut on_step,
    } = callbacks;
    // Before anything is parsed or solved: a capture declared `after=error` that does not reach
    // the end of this run. Every deprecated wrapper delegates here, so one call covers them all.
    check_wave_coverage(blocks, t_final)?;
    let statements =
        general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;
    let deck_hash = crate::checkpoint::deck_hash(&[
        &statements,
        &dialect,
        &blocks,
        &diodes,
        &ideal_switches,
        &gates,
        &shared_r_on,
    ]);

    // A CScript, CoordinateTransform, or Pmsm block's own `.name` is only its *primary* output
    // alias; `output_names` may also register extra named outputs (see evaluate_blocks' arms
    // for all three) that a gate binding is just as free to reference directly -- all need to
    // count as "known" here, or a valid netlist referencing one of those extra names gets
    // rejected before it ever runs.
    let block_names = block_index_by_name(blocks)?;

    // Structural check first: a `Sig2Phys` converter is a reference *target*, never a device with
    // terminals, so wiring one into the netlist as a node is a model error that must be reported
    // before anything else is examined -- otherwise it solves silently to `V(<name>) = 0`.
    reject_sig2phys_wired_into_circuit(&statements, blocks)?;

    for (switch_name, binding) in gates {
        for needed in binding.source_blocks().into_iter().flatten() {
            let Some(&idx) = block_names.get(needed) else {
                return Err(DaeError::UnknownBlockInput(needed.to_string()));
            };
            // A GateBinding's target must be an explicit domain=voltage Sig2Phys converter,
            // never a raw control block directly and never a domain=current Sig2Phys either --
            // an ideal switch's gate is itself a voltage, so it shares the same Signal-to-PS
            // boundary a V-source's own magnitude uses (see BlockKind::Sig2Phys's own doc
            // comment); no separate gate-only converter type exists. This also correctly
            // rejects naming a CScript/CoordinateTransform/Pmsm block's own *extra* output
            // alias directly (block_names maps those to the same index, whose kind is never
            // Sig2Phys), so no separate check is needed for that case.
            if !matches!(
                blocks[idx].kind,
                BlockKind::Sig2Phys {
                    domain: PhysicalDomain::Voltage
                }
            ) {
                return Err(DaeError::GateTargetNotSig2Voltage {
                    gate: switch_name.clone(),
                    block: needed.to_string(),
                    found_kind: block_kind_name(&blocks[idx].kind),
                });
            }
        }
    }

    // Derive this step's (every step's -- the graph's shape never changes mid-run) causal
    // evaluation order up front, before any block state or circuit system is built: a cycle is
    // a model error the caller should hear about immediately, not partway through a possibly
    // long transient.
    let order = topological_order(blocks)?;

    // Only used to learn the system's `unknowns` ordering/count for the pre-first-step
    // `point_prev` below and the default `x_initial` — no step is solved with it. Solving one
    // would perturb `x_prev` away from `x_initial` before the real first step even runs, a
    // real behavioral difference from `simulate_transient_gated` for the plain
    // fixed/PWM case (caught by exactly that mismatch: this function must reduce to identical
    // numbers as that one whenever no block reads a `BlockKind::Phys2Sig`).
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

    // Signal-to-PS enforcement for a `V`/`I` source's own literal value: `general-mna` already
    // accepts a bare symbol there (`Expression::Symbol`), stamped verbatim into that source's
    // own `input_values` entry -- a genuinely time-varying `TransientFunction` source uses this
    // too, with the symbol set to the source's *own* element name (`sym == name`, resolved via
    // `system.transient_sources`, an entirely separate mechanism this check must not confuse
    // with a block-driven source). Any *other* symbol is a block-driven source candidate: it
    // must name a declared block, and that block must be a `Sig2Phys` converter of the matching
    // domain (never a raw control block directly, and never the wrong domain) -- source element
    // names are always their own SPICE device letter (`V`/`I`) by construction, which is what
    // picks the expected domain below. V/I source stamps never depend on switch state, so
    // checking `system0` once here is representative of every later per-step rebuild.
    for (name, expr) in system0.inputs().iter().zip(system0.input_values()) {
        let general_mna::Expression::Symbol(sym) = expr else {
            continue;
        };
        if sym == name || system0.transient_sources().contains_key(name) {
            continue;
        }
        let Some(&idx) = block_names.get(sym.as_str()) else {
            continue;
        };
        // The device letter of the source's own name, not of its path: inside a `.subckt` the
        // flattened name is `X1.Vs`, whose first letter is the instance's `X` (#264). The last
        // segment is the card's own name.
        let device = name.rsplit('.').next().unwrap_or(name);
        let expected = match device.chars().next() {
            Some('V') | Some('v') => (
                BlockKind::Sig2Phys {
                    domain: PhysicalDomain::Voltage,
                },
                "sig2phys(domain=voltage)",
            ),
            Some('I') | Some('i') => (
                BlockKind::Sig2Phys {
                    domain: PhysicalDomain::Current,
                },
                "sig2phys(domain=current)",
            ),
            _ => continue,
        };
        if blocks[idx].kind != expected.0 {
            return Err(DaeError::SourceNotSig2PhysicalConverter {
                source: name.clone(),
                block: sym.clone(),
                expected_kind: expected.1,
                found_kind: block_kind_name(&blocks[idx].kind),
            });
        }
    }

    let mut x_prev = crate::resolve_initial_state(&system0, &all_diodes0, x_initial)?;
    let mut point_prev = OperatingPoint {
        unknowns: system0.unknowns().into(),
        x: x_prev.clone(),
        diode_names: Arc::from([]),
        diode_z: Vec::new(),
        diode_raw_ioff: Vec::new(),
        scheme: crate::Scheme::Dc,
    };
    let mut x_prev_prev: Option<Vec<f64>> = None;
    let mut x_prev3: Option<Vec<f64>> = None;

    let mut cscript_registry = CScriptRegistry::new();
    // Resolved to block indices once, so a step looks a block's key up by position. Left empty
    // when nothing was asked for, which is what makes the indicators free for such a run.
    let clamp_keys: Vec<Option<String>> = if indicators.clamped.is_empty() {
        Vec::new()
    } else {
        blocks
            .iter()
            .map(|b| {
                // Only a block that can clamp: any other has no flag to publish, and a key
                // for it would read as "never clamped" rather than as a question with no answer.
                let can_clamp = matches!(
                    b.kind,
                    BlockKind::Saturation(_)
                        | BlockKind::MathFn3(continuous_blocks::MathFn3::Limit)
                        | BlockKind::Pid { .. }
                        | BlockKind::DiscretePid { .. }
                );
                (can_clamp && indicators.clamped.contains(&b.name))
                    .then(|| clamped_indicator(&b.name))
            })
            .collect()
    };
    let mut clamp_flags: Vec<bool> = vec![false; clamp_keys.len()];
    #[cfg(feature = "python")]
    let mut pyblock_registry = pyblock_ffi::PyBlockRegistry::new();
    #[cfg(feature = "python")]
    let mut pyfunction_registry = pyblock_ffi::PyFunctionRegistry::new();
    // Spawned lazily, the first time a BlockKind::OctFunc block is actually encountered below --
    // see octave_ffi's own module doc comment for why paying octave-cli's own real startup cost
    // (~158 ms, measured) should never happen for a run that doesn't use kind=octfunc at all.
    // Shared (via Rc::clone into every BlockState::OctFunction instance) rather than one process
    // per block instance -- this is the stateless/pyfunc-style case, so every octfunc block in
    // one run talks to the same octave-cli session.
    let mut octave_session: Option<std::rc::Rc<std::cell::RefCell<octave_ffi::OctaveSession>>> =
        None;
    // Which directories have already been addpath'd into the shared session -- addpath itself
    // is harmless to repeat, but there's no reason to pay the round trip twice for two block
    // instances whose .m files happen to live in the same directory.
    let mut octave_paths_added: std::collections::BTreeSet<std::path::PathBuf> =
        std::collections::BTreeSet::new();
    let mut block_states: Vec<BlockState> = Vec::with_capacity(blocks.len());
    for b in blocks {
        // `b.ic` is `general-mna`'s already-resolved, already-validated initial state (see
        // `BlockInstance::ic`'s own doc comment for the per-kind layout); `None` is the start
        // from rest every block had before `ic=` existed. The length is re-checked here only
        // because a `BlockInstance` can also be hand-built, bypassing the netlist parser.
        let initial_state = |states: usize| -> Result<Vec<f64>, DaeError> {
            match &b.ic {
                None => Ok(vec![0.0; states]),
                Some(ic) if ic.len() == states => Ok(ic.clone()),
                Some(ic) => Err(DaeError::BlockInitialConditionLength {
                    block: b.name.clone(),
                    expected: states,
                    got: ic.len(),
                }),
            }
        };
        let dynamic = |state_space: StateSpace| -> Result<BlockState, DaeError> {
            let x = initial_state(state_space.states())?;
            Ok(BlockState::Dynamic { state_space, x })
        };
        let state = match &b.kind {
            BlockKind::Pid { pid, .. } => dynamic(pid.to_state_space())?,
            BlockKind::StateSpace(ss) => dynamic(ss.clone())?,
            BlockKind::TransferFunction(tf) => dynamic(tf.to_state_space())?,
            BlockKind::DiscreteStateSpace { ss, sample_time } => {
                let (period, offset) = match sample_time {
                    SampleTimeSpec::Periodic { period, offset } => (*period, *offset),
                    SampleTimeSpec::Variable => unreachable!(
                        "general-mna's parse_required_periodic_sample_time already rejected \
                         ts=variable for kind=discretestatespace"
                    ),
                };
                // Held until the block's own first sample hit (only observable with a nonzero
                // `offset`): what the declared state alone puts out, so a block started settled
                // doesn't glitch through zero first.
                let x = initial_state(ss.states())?;
                BlockState::DiscreteDynamic {
                    last_output: ss.output(&x, &vec![0.0; ss.inputs()]),
                    x,
                    // Same `period - offset` convention as BlockKind::CScript's own init below
                    // -- guarantees the first evaluate_blocks call is due at t=offset.
                    time_since_sample: period - offset,
                    state_space: ss.clone(),
                }
            }
            BlockKind::DiscreteTransferFunction { tf, sample_time } => {
                let (period, offset) = match sample_time {
                    SampleTimeSpec::Periodic { period, offset } => (*period, *offset),
                    SampleTimeSpec::Variable => unreachable!(
                        "general-mna's parse_required_periodic_sample_time already rejected \
                         ts=variable for kind=discretetf"
                    ),
                };
                let state_space = tf.to_state_space();
                let x = initial_state(state_space.states())?;
                BlockState::DiscreteDynamic {
                    last_output: state_space.output(&x, &[0.0]),
                    x,
                    time_since_sample: period - offset,
                    state_space,
                }
            }
            BlockKind::DiscretePid {
                pid, sample_time, ..
            } => {
                let (period, offset) = match sample_time {
                    SampleTimeSpec::Periodic { period, offset } => (*period, *offset),
                    SampleTimeSpec::Variable => unreachable!(
                        "general-mna's parse_required_periodic_sample_time already rejected \
                         ts=variable for kind=discretepid"
                    ),
                };
                let int_state = initial_state(1)?[0];
                BlockState::DiscretePid {
                    state: DiscretePidState {
                        int_state,
                        ..DiscretePidState::default()
                    },
                    time_since_sample: period - offset,
                    // The integrator's own contribution at zero error -- see DiscreteDynamic above.
                    last_output: pid.ki * int_state,
                    clamped: false,
                }
            }
            BlockKind::Vco(vco) => BlockState::Vco {
                vco: *vco,
                phase: initial_state(1)?[0],
            },
            BlockKind::PhaseShiftPwm { osc, .. } => BlockState::PhaseShiftPwm {
                osc: *osc,
                phase: initial_state(1)?[0],
            },
            BlockKind::Pmsm { pmsm, .. } => {
                let x0 = initial_state(4)?;
                BlockState::Pmsm {
                    pmsm: *pmsm,
                    x: [x0[0], x0[1], x0[2], x0[3]],
                }
            }
            BlockKind::Hysteresis(hysteresis) => BlockState::Hysteresis {
                hysteresis: *hysteresis,
                on: initial_state(1)?[0] >= 0.5,
            },
            // LogicGate needs no BlockState at all -- purely combinational, falls through to
            // the `_ => BlockState::Stateless` catch-all below, same as Sum/Gain.
            BlockKind::SrLatch { .. } => BlockState::SrLatch {
                q: initial_state(1)?[0] >= 0.5,
            },
            // prev_clk starts at 0.0 (clk below threshold) -- matches every other dynamic
            // block's own "starts at rest" convention, and means a clk that's already high on
            // the very first step is correctly treated as a rising edge (0.0 -> high counts),
            // not silently missed.
            BlockKind::FlipFlop { .. } => BlockState::FlipFlop {
                q: initial_state(1)?[0] >= 0.5,
                prev_clk: 0.0,
            },
            BlockKind::Counter { .. } => BlockState::Counter {
                count: initial_state(1)?[0] as i64,
                prev_clk: 0.0,
            },
            BlockKind::CScript {
                lib,
                output_names,
                sample_time,
                xc_count,
            } => {
                // xc_count == 0: the plain, single-function contract (cscript_output),
                // unchanged from before xc existed. xc_count > 0: the continuous-state
                // contract (cscript_derivative/cscript_output_xc instead) -- see
                // cscript_ffi::CScriptRegistry::{instantiate,instantiate_xc}'s own doc
                // comments for exactly which symbols each requires.
                let mut instance = if *xc_count > 0 {
                    cscript_registry.instantiate_xc(lib)
                } else {
                    cscript_registry.instantiate(lib)
                }
                .map_err(DaeError::CScript)?;
                // So a fatal signal inside the library names this block (#272).
                instance.set_block_name(&b.name);
                if matches!(step, TimeStep::Adaptive(_)) && !instance.supports_clone() {
                    return Err(DaeError::CScriptRequiresCloneForAdaptiveStep {
                        block_name: b.name.clone(),
                    });
                }
                if matches!(sample_time, Some(SampleTimeSpec::Variable))
                    && !instance.supports_next_sample_hit()
                {
                    return Err(
                        DaeError::CScriptRequiresNextSampleHitForVariableSampleTime {
                            block_name: b.name.clone(),
                        },
                    );
                }
                // If the library declares its own arity, hold the netlist to it. Without this
                // the two are only documented to agree: `in_len`/`out_len` are passed through
                // as whatever the netlist said, and a library that disagrees indexes past the
                // end of a buffer it was handed. That is a silent memory error, not a failed
                // run, and it is the reason `cscript_arity` exists. Checked once here, before
                // any step, with the same discipline as the two checks above.
                if let Some(declared) = instance.declared_arity() {
                    let netlist_inputs = b.inputs.len();
                    let netlist_outputs = output_names.len();
                    let inputs_disagree = declared.inputs.is_some_and(|n| n != netlist_inputs);
                    let outputs_disagree = declared.outputs.is_some_and(|n| n != netlist_outputs);
                    if inputs_disagree || outputs_disagree {
                        return Err(DaeError::CScriptArityMismatch {
                            block_name: b.name.clone(),
                            declared_inputs: declared.inputs,
                            declared_outputs: declared.outputs,
                            netlist_inputs,
                            netlist_outputs,
                        });
                    }
                }
                // The defines the card stated with `expect=`, against the build record beside
                // the library that actually loaded (#155). Before any step, like the arity: a
                // block built from other constants would otherwise run to the end and exit 0.
                if let Some(expected) = expected_defines.get(&b.name) {
                    let provenance = cscript_registry
                        .loaded()
                        .into_iter()
                        .find(|p| p.declared == *lib)
                        .expect("the library this block was just instantiated from is loaded");
                    match crate::build_record::check(expected, provenance.build_record.as_deref()) {
                        Ok(crate::build_record::RecordCheck::Agrees) => {}
                        Ok(crate::build_record::RecordCheck::Unreadable(why)) => {
                            on_report(BlockReport {
                                block: b.name.clone(),
                                // GSIM_WARNING: nothing was checked, and the run goes on.
                                severity: 1,
                                name: crate::build_record::BUILD_RECORD_UNREADABLE.to_string(),
                                message: format!(
                                    "block `{}` states with `expect=` the defines `{}` was built \
                                     with, and {why}, so they were not checked",
                                    b.name,
                                    provenance.resolved.display()
                                ),
                            });
                        }
                        Err(reason) => {
                            return Err(DaeError::CScriptBuildRecordDisagrees {
                                block_name: b.name.clone(),
                                artifact: provenance.resolved.clone(),
                                reason,
                            });
                        }
                    }
                }
                BlockState::CScript {
                    instance,
                    // Periodic{period, offset}: initialized to `period - offset` (not 0.0, and
                    // deliberately not an infinite sentinel -- that would poison the first
                    // call's `elapsed` value into +inf once `dt` is added to it below) --
                    // `offset == 0.0` (the default when `to=` is omitted) makes this `period`
                    // itself, guaranteeing the first evaluate_blocks call is always "due"
                    // (time_since_sample + dt >= period trivially) exactly like every
                    // `ts=`/`freq=`-using netlist already behaved before `to=` could exist at
                    // all; a nonzero `offset` delays that first hit to `t=offset` instead.
                    // Variable/None: `0.0` -- Variable's own threshold is `next_hit_dt` (itself
                    // seeded to `0.0` below), so this is unconditionally due on the first call
                    // too, the same convention.
                    time_since_sample: match sample_time {
                        Some(SampleTimeSpec::Periodic { period, offset }) => period - offset,
                        Some(SampleTimeSpec::Variable) | None => 0.0,
                    },
                    next_hit_dt: 0.0,
                    last_output: vec![0.0; output_names.len()],
                    // Starts at rest, matching every other dynamic block's own convention
                    // (Pid/StateSpace/TransferFunction/Pmsm/Vco all start their own state at
                    // zero too).
                    xc: vec![0.0; *xc_count],
                }
            }
            #[cfg(feature = "python")]
            BlockKind::PyBlock {
                path,
                output_names,
                sample_time,
                xc_count,
            } => {
                // Same xc_count == 0 / > 0 contract split as CScript's own arm above; no
                // "requires clone" upfront check here -- pyblock_ffi's own clone is generic
                // (Python's copy.deepcopy), no author opt-in needed, so it's never missing.
                let instance = if *xc_count > 0 {
                    pyblock_registry.instantiate_xc(path)
                } else {
                    pyblock_registry.instantiate(path)
                }
                .map_err(DaeError::PyBlock)?;
                if matches!(sample_time, Some(SampleTimeSpec::Variable))
                    && !instance.supports_next_sample_hit()
                {
                    return Err(
                        DaeError::PyBlockRequiresNextSampleHitForVariableSampleTime {
                            block_name: b.name.clone(),
                        },
                    );
                }
                BlockState::PyBlock {
                    instance,
                    // Same rationale as CScript's own construction arm above.
                    time_since_sample: match sample_time {
                        Some(SampleTimeSpec::Periodic { period, offset }) => period - offset,
                        Some(SampleTimeSpec::Variable) | None => 0.0,
                    },
                    next_hit_dt: 0.0,
                    last_output: vec![0.0; output_names.len()],
                    xc: vec![0.0; *xc_count],
                }
            }
            // A netlist declaring kind=pyblock against a build with the `python` feature off --
            // see DaeError::PythonSupportNotCompiledIn's own doc comment.
            #[cfg(not(feature = "python"))]
            BlockKind::PyBlock { .. } => {
                return Err(DaeError::PythonSupportNotCompiledIn {
                    block_name: b.name.clone(),
                });
            }
            #[cfg(feature = "python")]
            BlockKind::PyFunction {
                path,
                function,
                output_names,
                sample_time,
            } => {
                // Genuinely separate registry from pyblock's own -- see
                // BlockKind::PyFunction's own doc comment for why this isn't just PyBlock with
                // xc_count implicitly 0.
                let instance = pyfunction_registry
                    .instantiate(path, function)
                    .map_err(DaeError::PyBlock)?;
                BlockState::PyFunction {
                    instance,
                    // Variable is unreachable here -- rejected at parse time for PyFunction
                    // (see BlockKind::PyFunction's own doc comment) -- so only Periodic/None
                    // ever appear; same rationale as CScript's own construction arm above.
                    time_since_sample: match sample_time {
                        Some(SampleTimeSpec::Periodic { period, offset }) => period - offset,
                        Some(SampleTimeSpec::Variable) | None => 0.0,
                    },
                    last_output: vec![0.0; output_names.len()],
                }
            }
            #[cfg(not(feature = "python"))]
            BlockKind::PyFunction { .. } => {
                return Err(DaeError::PythonSupportNotCompiledIn {
                    block_name: b.name.clone(),
                });
            }
            BlockKind::OctFunc {
                path,
                function,
                output_names,
                sample_time,
                ..
            } => {
                // Spawn the shared session on first use, not eagerly -- see its own `let mut
                // octave_session` declaration above.
                let session = match &octave_session {
                    Some(s) => s.clone(),
                    None => {
                        let s = octave_ffi::OctaveSession::spawn().map_err(DaeError::Octave)?;
                        let s = std::rc::Rc::new(std::cell::RefCell::new(s));
                        octave_session = Some(s.clone());
                        s
                    }
                };
                // Octave requires the .m file to be on its own path and the file name to match
                // the function name (see octave_ffi's own module doc comment) -- addpath once
                // per unique containing directory, not once per block instance.
                let dir = match path.canonicalize() {
                    Ok(abs_file) => abs_file
                        .parent()
                        .map(std::path::Path::to_path_buf)
                        .unwrap_or_else(|| std::path::PathBuf::from(".")),
                    // A .m file that doesn't (yet) resolve via canonicalize -- fall back to its
                    // own literal parent, relative to this process's own current directory
                    // (which octave-cli inherits unchanged, since it's spawned with no explicit
                    // current_dir override). Calling into a function this session genuinely
                    // can't find then surfaces naturally as an ordinary Octave-side "undefined
                    // function" DaeError::Octave(OctaveError::Runtime) at call time, rather than
                    // failing here at construction time.
                    Err(_) => path
                        .parent()
                        .map(std::path::Path::to_path_buf)
                        .unwrap_or_else(|| std::path::PathBuf::from(".")),
                };
                if octave_paths_added.insert(dir.clone()) {
                    session
                        .borrow_mut()
                        .add_path(&dir)
                        .map_err(DaeError::Octave)?;
                }
                // #123: `path=` did not select the file that runs. Octave resolves a name
                // against its whole search path with the working directory first, so a netlist
                // naming `path=./other/dbl2.m function=dbl2` ran `./dbl2.m` when one existed --
                // a complete waveform, exit 0, computed by a file the netlist never mentioned.
                //
                // Two checks, in the order that gives the better message. The filesystem
                // answers the first without a round trip; `which` answers the second
                // authoritatively, because it is the same resolution the call will use.
                let declared =
                    path.canonicalize()
                        .map_err(|_| DaeError::OctFunctionFileMissing {
                            block_name: b.name.clone(),
                            path: path.clone(),
                        })?;
                let resolved = session
                    .borrow_mut()
                    .which(function)
                    .map_err(DaeError::Octave)?;
                // An empty answer means the name resolves to nothing, which fails later with
                // Octave's own "undefined function" naming the function rather than the file --
                // a better message than anything this could write, so it is left alone.
                if !resolved.is_empty()
                    && std::path::Path::new(&resolved)
                        .canonicalize()
                        .ok()
                        .as_deref()
                        != Some(declared.as_path())
                {
                    return Err(DaeError::OctFunctionResolvesToAnotherFile {
                        block_name: b.name.clone(),
                        declared,
                        resolved,
                    });
                }
                // #276: Octave runs a function file's first function under the file's name,
                // whatever its `function` line says, so `function=foo` on a `foo.m` defining
                // `bar` ran `bar` and said nothing. Not refused -- the file is what runs -- but
                // said, before the first step.
                if let Some(defined) = std::fs::read_to_string(&declared)
                    .ok()
                    .as_deref()
                    .and_then(octave_ffi::defined_function_name)
                {
                    if defined != *function {
                        on_report(BlockReport {
                            block: b.name.clone(),
                            severity: 1,
                            name: OCT_FUNCTION_NAME_DIFFERS.to_string(),
                            message: format!(
                                "block `{}` names the function `{function}`, and {} defines \
                                 `{defined}`; Octave runs the file's function under the file's \
                                 name, so `{defined}` is what runs",
                                b.name,
                                path.display()
                            ),
                        });
                    }
                }
                BlockState::OctFunction {
                    session,
                    // Same rationale as PyFunction's own construction arm above.
                    time_since_sample: match sample_time {
                        Some(SampleTimeSpec::Periodic { period, offset }) => period - offset,
                        Some(SampleTimeSpec::Variable) | None => 0.0,
                    },
                    last_output: vec![0.0; output_names.len()],
                }
            }
            BlockKind::OctBlock {
                path,
                function,
                output_names,
                sample_time,
                xc_count,
            } => {
                // OctBlock's own per-instance state genuinely lives inside the shared Octave
                // session (see BlockState::OctBlock's own doc comment) -- a rejected trial step
                // under TimeStep::Adaptive would silently persist its own state-mutating calls
                // with no way to roll them back, since block_states.clone() never clones the
                // Octave-side state at all. Unconditional restriction; see
                // DaeError::OctBlockDoesNotSupportAdaptiveStep's own doc comment.
                if matches!(step, TimeStep::Adaptive(_)) {
                    return Err(DaeError::OctBlockDoesNotSupportAdaptiveStep {
                        block_name: b.name.clone(),
                    });
                }
                // Spawn the shared session on first use, not eagerly -- same shared session
                // every other Octave-hosted block kind in this run uses (see OctFunc's own
                // construction arm above for the full rationale).
                let session = match &octave_session {
                    Some(s) => s.clone(),
                    None => {
                        let s = octave_ffi::OctaveSession::spawn().map_err(DaeError::Octave)?;
                        let s = std::rc::Rc::new(std::cell::RefCell::new(s));
                        octave_session = Some(s.clone());
                        s
                    }
                };
                // Unlike OctFunc's own `path` (a single .m file), OctBlock's `path` is already
                // the directory containing every `<function>_<role>.m` file (see
                // BlockKind::OctBlock's own doc comment, the file-per-function table) -- addpath
                // this directory itself, once per unique directory, not once per instance.
                let dir = match path.canonicalize() {
                    Ok(abs_dir) => abs_dir,
                    // A directory that doesn't (yet) resolve via canonicalize -- fall back to
                    // its own literal path, relative to this process's own current directory.
                    // Any file this session genuinely can't find then surfaces as a clear
                    // OctBlockMissingRequiredFile error below (checked directly against the
                    // filesystem, not deferred to Octave's own "undefined function").
                    Err(_) => path.clone(),
                };
                let required = |role: &str| -> Result<(), DaeError> {
                    let expected_path = dir.join(format!("{function}_{role}.m"));
                    if expected_path.is_file() {
                        Ok(())
                    } else {
                        Err(DaeError::OctBlockMissingRequiredFile {
                            block_name: b.name.clone(),
                            expected_path,
                        })
                    }
                };
                // <function>_start.m is always required.
                required("start")?;
                if *xc_count > 0 {
                    // The xc_count > 0 contract: <function>_derivative.m/_output_xc.m instead
                    // of the plain <function>.m -- same split CScript's own xc_count has.
                    required("derivative")?;
                    required("output_xc")?;
                } else {
                    // The plain contract's own output function is named exactly `<function>.m`,
                    // not `<function>_output.m` -- checked directly rather than via the
                    // `required` closure above (which always appends a `_<role>` suffix).
                    let expected_path = dir.join(format!("{function}.m"));
                    if !expected_path.is_file() {
                        return Err(DaeError::OctBlockMissingRequiredFile {
                            block_name: b.name.clone(),
                            expected_path,
                        });
                    }
                }
                if matches!(sample_time, Some(SampleTimeSpec::Variable))
                    && !dir.join(format!("{function}_next_sample_hit.m")).is_file()
                {
                    return Err(
                        DaeError::OctBlockRequiresNextSampleHitForVariableSampleTime {
                            block_name: b.name.clone(),
                        },
                    );
                }
                let has_update = dir.join(format!("{function}_update.m")).is_file();

                if octave_paths_added.insert(dir.clone()) {
                    session
                        .borrow_mut()
                        .add_path(&dir)
                        .map_err(DaeError::Octave)?;
                }
                // The same hole `octfunc` had (#123), and #123 asks for it to be checked here
                // too. The file checks above prove the directory holds what the contract needs;
                // they cannot prove Octave will *call* those files, because the name is still
                // resolved against the whole search path with the working directory first. A
                // `ctrl_start.m` in the directory the solver was launched from shadows this
                // block's own, and every file check above still passes.
                //
                // `<function>_start.m` is enough to catch it: all of this block's files live in
                // one directory, so a shadow that reaches one reaches the rest.
                let start = format!("{function}_start");
                let resolved = session
                    .borrow_mut()
                    .which(&start)
                    .map_err(DaeError::Octave)?;
                let declared = dir.join(format!("{start}.m"));
                if !resolved.is_empty()
                    && std::path::Path::new(&resolved).canonicalize().ok()
                        != declared.canonicalize().ok()
                {
                    return Err(DaeError::OctFunctionResolvesToAnotherFile {
                        block_name: b.name.clone(),
                        declared: declared.canonicalize().unwrap_or(declared),
                        resolved,
                    });
                }
                // Initialize this instance's own state slot once, at construction -- the same
                // "first-touch" convention PyBlock's own instantiate() already uses (calling
                // `start()` immediately, not deferred to the first evaluate_blocks call).
                session
                    .borrow_mut()
                    .call_start(function, &b.name)
                    .map_err(DaeError::Octave)?;
                BlockState::OctBlock {
                    session,
                    instance: b.name.clone(),
                    // Same rationale as CScript's/PyBlock's own construction arms above.
                    time_since_sample: match sample_time {
                        Some(SampleTimeSpec::Periodic { period, offset }) => period - offset,
                        Some(SampleTimeSpec::Variable) | None => 0.0,
                    },
                    next_hit_dt: 0.0,
                    last_output: vec![0.0; output_names.len()],
                    xc: vec![0.0; *xc_count],
                    has_update,
                }
            }
            _ => BlockState::Stateless,
        };
        block_states.push(state);
    }

    let mut prev_diode_raw_ioff: BTreeMap<String, f64> = BTreeMap::new();
    let mut prev_segments: Option<Vec<Segment>> = None;
    let mut prev_gate_states: Option<BTreeMap<String, GateState>> = None;
    let mut ringing_cooldown: u32 = 0;
    // The assembled system, kept across steps. Its only time-varying input is the `GateState`
    // half of `states`, so between two gate edges every rebuild produced a system equal to the
    // one before it. See the same cache in `simulate_transient_gated`.
    //
    // The per-system caches are held *in this same slot* rather than beside it, so that
    // replacing the system cannot leave them behind: a stale `EvaluationCache` would serve the
    // previous gate configuration's conductances without erroring. See `SystemCaches`.
    let mut built: Option<(
        general_mna::MnaSystem,
        BTreeMap<String, IdealDiode>,
        SystemCaches,
    )> = None;
    // Empty on the first step, matching every dynamic block's own "starts at rest" convention
    // -- any Signal::BlockPrev reference resolves to 0.0 before any block has ever produced an
    // output.
    let mut prev_outputs: BTreeMap<String, SignalValue> = BTreeMap::new();

    let mut accepted_steps: usize = 0;
    let mut t = 0.0;
    let mut step_index = 0usize;
    // A block whose period is below the step actually taken (#183), reported once per block.
    let mut too_fast = SamplePeriodWatch::new(blocks);
    let mut dt_next: Option<f64> = None;
    // What the final snapshot records as the controller's next step -- only the adaptive arm
    // sets it, so a fixed-step run's checkpoint carries `None`, as documented on `Checkpoint`.
    let mut dt_next_final: Option<f64> = None;

    if let Some(ckpt) = checkpoints.resume {
        if ckpt.deck_hash != deck_hash || ckpt.unknowns != system0.unknowns() {
            return Err(DaeError::CheckpointDeckMismatch {
                unknowns_in_checkpoint: ckpt.unknowns.clone(),
                unknowns_in_deck: system0.unknowns().to_vec(),
            });
        }
        restore_block_states(blocks, &mut block_states, ckpt)?;
        x_prev = ckpt.x_prev.clone();
        x_prev_prev = ckpt.x_prev_prev.clone();
        x_prev3 = ckpt.x_prev3.clone();
        point_prev = OperatingPoint {
            unknowns: system0.unknowns().into(),
            x: ckpt.point_prev.x.clone(),
            diode_names: ckpt.point_prev.diode_names.as_slice().into(),
            diode_z: ckpt.point_prev.diode_z.clone(),
            diode_raw_ioff: ckpt.point_prev.diode_raw_ioff.clone(),
            scheme: crate::Scheme::Dc,
        };
        prev_diode_raw_ioff = ckpt.prev_diode_raw_ioff.clone();
        prev_segments = ckpt.prev_segments.as_ref().map(|v| {
            v.iter()
                .map(|s| match s {
                    0 => Segment::Breakdown,
                    1 => Segment::Leakage,
                    _ => Segment::Forward,
                })
                .collect()
        });
        prev_gate_states = ckpt.prev_gate_states.as_ref().map(|m| {
            m.iter()
                .map(|(k, on)| (k.clone(), if *on { GateState::On } else { GateState::Off }))
                .collect()
        });
        ringing_cooldown = ckpt.ringing_cooldown;
        prev_outputs = ckpt
            .prev_outputs
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    match v {
                        SignalSnapshot::Scalar(x) => SignalValue::Scalar(*x),
                        SignalSnapshot::Vector(x) => SignalValue::Vector(x.clone()),
                    },
                )
            })
            .collect();
        accepted_steps = ckpt.accepted_steps;
        step_index = ckpt.step_index;
        dt_next = ckpt.dt_next;
        t = ckpt.t;
    }

    // Everything a snapshot needs, gathered in one place so the mid-run and final captures
    // cannot drift apart. Borrows only what it reads; the loop's own variables stay in scope.
    let snapshot = |block_states: &[BlockState],
                    t: f64,
                    accepted_steps: usize,
                    step_index: usize,
                    dt_next: Option<f64>,
                    ringing_cooldown: u32,
                    x_prev: &[f64],
                    x_prev_prev: &Option<Vec<f64>>,
                    x_prev3: &Option<Vec<f64>>,
                    point_prev: &OperatingPoint,
                    prev_diode_raw_ioff: &BTreeMap<String, f64>,
                    prev_segments: &Option<Vec<Segment>>,
                    prev_gate_states: &Option<BTreeMap<String, GateState>>,
                    prev_outputs: &BTreeMap<String, SignalValue>|
     -> Result<Checkpoint, DaeError> {
        Ok(Checkpoint {
            deck_hash,
            unknowns: system0.unknowns().to_vec(),
            t,
            accepted_steps,
            step_index,
            dt_next,
            ringing_cooldown,
            x_prev: x_prev.to_vec(),
            x_prev_prev: x_prev_prev.clone(),
            x_prev3: x_prev3.clone(),
            point_prev: PointSnapshot {
                x: point_prev.x.clone(),
                diode_names: point_prev.diode_names.to_vec(),
                diode_z: point_prev.diode_z.clone(),
                diode_raw_ioff: point_prev.diode_raw_ioff.clone(),
            },
            prev_diode_raw_ioff: prev_diode_raw_ioff.clone(),
            prev_segments: prev_segments.as_ref().map(|v| {
                v.iter()
                    .map(|s| match s {
                        Segment::Breakdown => 0,
                        Segment::Leakage => 1,
                        Segment::Forward => 2,
                    })
                    .collect()
            }),
            prev_gate_states: prev_gate_states.as_ref().map(|m| {
                m.iter()
                    .map(|(k, g)| (k.clone(), *g == GateState::On))
                    .collect()
            }),
            prev_outputs: prev_outputs
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        match v {
                            SignalValue::Scalar(x) => SignalSnapshot::Scalar(*x),
                            SignalValue::Vector(x) => SignalSnapshot::Vector(x.clone()),
                        },
                    )
                })
                .collect(),
            blocks: snapshot_block_states(blocks, block_states)?,
            element_currents: Vec::new(),
        })
    };
    let mut last_checkpoint_t = t;

    match step {
        TimeStep::Fixed(dt) => {
            let steps = ((t_final - t) / dt).round() as usize;
            for _ in 0..steps {
                t += dt;

                // A block's own failure is a failure *at a step*, so it carries the step and
                // the instant -- see `SolveLocation::at` for why it carries no switch
                // configuration: the gates are resolved from these very outputs, two lines
                // below, so at this point this step's configuration is the thing that could
                // not be computed.
                #[cfg(feature = "probe_phases")]
                let _blocks_start = std::time::Instant::now();
                // What a crash inside a C-script library reports as its instant (#272).
                cscript_ffi::crash_report::set_step(step_index, t);
                let (mut outputs, reports) = evaluate_blocks(
                    blocks,
                    &order,
                    &mut block_states,
                    StepInputs {
                        point_prev: &point_prev,
                        prev_outputs: &prev_outputs,
                        t,
                        dt,
                        cscript_registry: &cscript_registry,
                        clamp_flags: &mut clamp_flags,
                    },
                )
                .map_err(|error| error.at_step(SolveLocation::at(step_index, t)))?;
                #[cfg(feature = "probe_phases")]
                crate::probe::add(&crate::probe::BLOCKS, _blocks_start.elapsed());
                let gate_states = resolve_gates(gates, &outputs);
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
                    let (system, all_diodes) = crate::build_with_ideal_switches(
                        &statements,
                        dialect,
                        diodes,
                        &states,
                        shared_r_on,
                    )
                    .map_err(|error| error.at_step(SolveLocation::at(step_index, t)))?;
                    let caches = SystemCaches::for_system(&system);
                    built = Some((system, all_diodes, caches));
                }
                let (system, all_diodes, caches) = built
                    .as_mut()
                    .expect("built on the first step and on a gate change");
                let system = &*system;
                let all_diodes = &*all_diodes;
                debug_assert!(
                    {
                        let (fresh, fresh_diodes) = crate::build_with_ideal_switches(
                            &statements, dialect, diodes, &states, shared_r_on,
                        )
                        .expect("the same build that succeeded above");
                        &fresh == system && &fresh_diodes == all_diodes
                    },
                    "the cached MNA system differs from a freshly built one: something other than the \
                     gate states feeds the build"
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
                        extra_values: &scalar_only(&outputs),
                        extra_values_prev: &scalar_only(&prev_outputs),
                        gates: &gate_states,
                        caches,
                    },
                    dt,
                    forced,
                    t,
                )?;
                ringing_cooldown = crate::next_ringing_cooldown(
                    ringing_cooldown,
                    used_backward_euler,
                    fresh_reason,
                );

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
                prev_outputs = outputs.clone();
                publish_indicators(&mut outputs, &clamp_keys, &clamp_flags);
                #[cfg(feature = "probe_phases")]
                let _period_start = std::time::Instant::now();
                too_fast.check(blocks, dt, step_index, t, &mut on_report);
                #[cfg(feature = "probe_phases")]
                crate::probe::add(&crate::probe::PERIOD, _period_start.elapsed());
                for report in reports {
                    on_report(report);
                }
                match on_step(t, point, outputs) {
                    Ok(()) => {}
                    // A cooperative stop: leave the loop the ordinary way so the final
                    // checkpoint below is still built from this step's state.
                    Err(DaeError::StopRequested) => {
                        step_index += 1;
                        break;
                    }
                    Err(other) => return Err(other),
                }
                step_index += 1;
                if let (Some(every), Some(on_checkpoint)) =
                    (checkpoints.every, checkpoints.on_checkpoint.as_deref_mut())
                {
                    if t - last_checkpoint_t >= every {
                        last_checkpoint_t = t;
                        on_checkpoint(&snapshot(
                            &block_states,
                            t,
                            accepted_steps,
                            step_index,
                            None,
                            ringing_cooldown,
                            &x_prev,
                            &x_prev_prev,
                            &x_prev3,
                            &point_prev,
                            &prev_diode_raw_ioff,
                            &prev_segments,
                            &prev_gate_states,
                            &prev_outputs,
                        )?)?;
                    }
                }
            }
        }
        TimeStep::Adaptive(config) => {
            let mut dt_next = dt_next.unwrap_or(config.dt_init);
            while t < t_final {
                let mut dt = dt_next.min(t_final - t);
                // Clamp to the earliest predicted discrete-block/gate-edge event so a trial step
                // lands (approximately) exactly on it, instead of stepping past it and only
                // detecting the change after the fact via `gate_changed` -- the fix for silently
                // missed edges when `dt_max` approaches or exceeds the switching period (see
                // `earliest_next_event_dt`'s own doc comment). This can only shrink `dt` here;
                // the inner LTE-retry loop below may shrink it further via
                // `attempt.suggested_dt_next` on rejection, but never grows it back past this
                // clamp within the same outer iteration. Landing exactly on a predicted event
                // takes priority over `config.dt_min` -- missing an edge is worse than one small
                // out-of-target step; the `1e-15` floor just avoids a zero/negative-dt retry loop
                // from float noise when we're already sitting on the event.
                if let Some(event_dt) =
                    earliest_next_event_dt(blocks, &block_states, &prev_outputs, t)
                {
                    dt = dt.min(event_dt.max(1e-15));
                }
                loop {
                    let mut trial_block_states = block_states.clone();
                    let t_candidate = t + dt;
                    cscript_ffi::crash_report::set_step(step_index, t_candidate);
                    let (mut outputs, reports) = evaluate_blocks(
                        blocks,
                        &order,
                        &mut trial_block_states,
                        StepInputs {
                            point_prev: &point_prev,
                            prev_outputs: &prev_outputs,
                            t: t_candidate,
                            dt,
                            // The adaptive path, where a trial step can be rejected -- the
                            // exact case that makes the host, and not the block, the right
                            // place to hold a published value until a step is accepted.
                            cscript_registry: &cscript_registry,
                            clamp_flags: &mut clamp_flags,
                        },
                    )
                    .map_err(|error| error.at_step(SolveLocation::at(step_index, t_candidate)))?;
                    let gate_states = resolve_gates(gates, &outputs);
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
                        let (system, all_diodes) = crate::build_with_ideal_switches(
                            &statements,
                            dialect,
                            diodes,
                            &states,
                            shared_r_on,
                        )
                        .map_err(|error| {
                            error.at_step(SolveLocation::at(step_index, t_candidate))
                        })?;
                        let caches = SystemCaches::for_system(&system);
                        built = Some((system, all_diodes, caches));
                    }
                    let (system, all_diodes, caches) = built
                        .as_mut()
                        .expect("built on the first step and on a gate change");
                    let system = &*system;
                    let all_diodes = &*all_diodes;
                    debug_assert!(
                        {
                            let (fresh, fresh_diodes) = crate::build_with_ideal_switches(
                                &statements, dialect, diodes, &states, shared_r_on,
                            )
                            .expect("the same build that succeeded above");
                            &fresh == system && &fresh_diodes == all_diodes
                        },
                        "the cached MNA system differs from a freshly built one: something other than the \
                         gate states feeds the build"
                    );
                    let attempt = step_control::lte_attempt(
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
                            extra_values: &scalar_only(&outputs),
                            extra_values_prev: &scalar_only(&prev_outputs),
                            gates: &gate_states,
                            caches,
                        },
                        dt,
                        forced,
                        &config,
                        t,
                    )?;

                    if !attempt.accept {
                        dt = attempt.suggested_dt_next;
                        continue;
                    }

                    ringing_cooldown = crate::next_ringing_cooldown(
                        ringing_cooldown,
                        attempt.used_backward_euler,
                        fresh_reason,
                    );

                    block_states = trial_block_states;
                    t = t_candidate;
                    dt_next = attempt.suggested_dt_next;
                    prev_outputs = outputs.clone();
                    publish_indicators(&mut outputs, &clamp_keys, &clamp_flags);
                    prev_segments = Some(classify_segments(&attempt.point));
                    prev_gate_states = Some(gate_states);
                    prev_diode_raw_ioff = attempt
                        .point
                        .diode_names
                        .iter()
                        .cloned()
                        .zip(attempt.point.diode_raw_ioff.iter().copied())
                        .collect();
                    x_prev3 = x_prev_prev
                        .replace(std::mem::replace(&mut x_prev, attempt.point.x.clone()));
                    point_prev = attempt.point.clone();
                    // `dt` is the step this attempt took -- the accepted one, after every clamp
                    // and every rejection -- which is what makes this "when it happened" rather
                    // than a prediction from `dt_init` or `dt_max`.
                    #[cfg(feature = "probe_phases")]
                    let _period_start = std::time::Instant::now();
                    too_fast.check(blocks, dt, step_index, t, &mut on_report);
                    #[cfg(feature = "probe_phases")]
                    crate::probe::add(&crate::probe::PERIOD, _period_start.elapsed());
                    for report in reports {
                        on_report(report);
                    }
                    match on_step(t, attempt.point, outputs) {
                        Ok(()) => {}
                        Err(DaeError::StopRequested) => {
                            accepted_steps += 1;
                            step_index += 1;
                            break;
                        }
                        Err(other) => return Err(other),
                    }
                    accepted_steps += 1;
                    step_index += 1;
                    if accepted_steps > max_adaptive_steps {
                        return Err(DaeError::AdaptiveStepStalled {
                            steps_taken: accepted_steps,
                            t_reached: t,
                            t_final,
                        });
                    }
                    if let (Some(every), Some(on_checkpoint)) =
                        (checkpoints.every, checkpoints.on_checkpoint.as_deref_mut())
                    {
                        if t - last_checkpoint_t >= every {
                            last_checkpoint_t = t;
                            on_checkpoint(&snapshot(
                                &block_states,
                                t,
                                accepted_steps,
                                step_index,
                                Some(dt_next),
                                ringing_cooldown,
                                &x_prev,
                                &x_prev_prev,
                                &x_prev3,
                                &point_prev,
                                &prev_diode_raw_ioff,
                                &prev_segments,
                                &prev_gate_states,
                                &prev_outputs,
                            )?)?;
                        }
                    }
                    break;
                }
            }
            dt_next_final = Some(dt_next);
        }
    }
    // Read once, here, rather than per block call: the registry caches by path, so this is
    // every distinct library the run actually loaded -- not one entry per block that used one.
    let libraries = cscript_registry
        .loaded()
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    if !checkpoints.final_snapshot {
        return Ok(CompletedRun {
            final_checkpoint: None,
            libraries,
        });
    }
    let final_checkpoint = snapshot(
        &block_states,
        t,
        accepted_steps,
        step_index,
        dt_next_final,
        ringing_cooldown,
        &x_prev,
        &x_prev_prev,
        &x_prev3,
        &point_prev,
        &prev_diode_raw_ioff,
        &prev_segments,
        &prev_gate_states,
        &prev_outputs,
    )?;
    Ok(CompletedRun {
        final_checkpoint: Some(final_checkpoint),
        libraries,
    })
}

/// The run described by the ten arguments, collected into a `Vec`.
#[deprecated(
    since = "0.18.0",
    note = "use `TransientRun::new(..).with_devices(..).with_blocks(..).trace()` (#189)"
)]
#[allow(clippy::too_many_arguments)]
pub fn simulate_transient_with_blocks(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, IdealSwitch>,
    blocks: &[BlockInstance],
    gates: &BTreeMap<String, GateBinding>,
    shared_r_on: f64,
    x_initial: Option<&[f64]>,
    t_final: f64,
    step: TimeStep,
) -> Result<Vec<TransientWithBlocksStep>, DaeError> {
    TransientRun::new(source, dialect, t_final, step)
        .with_devices(diodes, ideal_switches)
        .with_blocks(blocks, gates)
        .shared_r_on(shared_r_on)
        .x_initial(x_initial)
        .trace()
}

/// [`simulate_transient_with_blocks`] with a cap on the adaptive steps.
#[deprecated(
    since = "0.18.0",
    note = "use `TransientRun::new(..).max_adaptive_steps(n).trace()` (#189)"
)]
#[allow(clippy::too_many_arguments)]
pub fn simulate_transient_with_blocks_capped(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, IdealSwitch>,
    blocks: &[BlockInstance],
    gates: &BTreeMap<String, GateBinding>,
    shared_r_on: f64,
    x_initial: Option<&[f64]>,
    t_final: f64,
    step: TimeStep,
    max_adaptive_steps: usize,
) -> Result<Vec<TransientWithBlocksStep>, DaeError> {
    TransientRun::new(source, dialect, t_final, step)
        .with_devices(diodes, ideal_switches)
        .with_blocks(blocks, gates)
        .shared_r_on(shared_r_on)
        .x_initial(x_initial)
        .max_adaptive_steps(max_adaptive_steps)
        .trace()
}

/// [`run_transient`], streamed to `on_step`.
#[deprecated(
    since = "0.18.0",
    note = "use `run_transient(run, TransientCallbacks::on_step(..))` (#189)"
)]
#[allow(clippy::too_many_arguments)]
pub fn simulate_transient_with_blocks_streamed(
    source: &str,
    dialect: Dialect,
    diodes: &BTreeMap<String, IdealDiode>,
    ideal_switches: &BTreeMap<String, IdealSwitch>,
    blocks: &[BlockInstance],
    gates: &BTreeMap<String, GateBinding>,
    shared_r_on: f64,
    x_initial: Option<&[f64]>,
    t_final: f64,
    step: TimeStep,
    max_adaptive_steps: usize,
    on_step: impl FnMut(f64, OperatingPoint, BTreeMap<String, SignalValue>) -> Result<(), DaeError>,
) -> Result<(), DaeError> {
    run_transient(
        TransientRun::new(source, dialect, t_final, step)
            .with_devices(diodes, ideal_switches)
            .with_blocks(blocks, gates)
            .shared_r_on(shared_r_on)
            .x_initial(x_initial)
            .max_adaptive_steps(max_adaptive_steps),
        TransientCallbacks::on_step(on_step),
    )
    .map(|_| ())
}

/// [`simulate_transient_with_blocks_streamed`] with checkpoints and a block's reports.
#[deprecated(
    since = "0.18.0",
    note = "use `run_transient` with `TransientRun::checkpoints` and \
            `TransientCallbacks { on_report, on_step }` (#189)"
)]
#[allow(clippy::too_many_arguments)]
pub fn simulate_transient_with_blocks_checkpointed<'a>(
    source: &'a str,
    dialect: Dialect,
    diodes: &'a BTreeMap<String, IdealDiode>,
    ideal_switches: &'a BTreeMap<String, IdealSwitch>,
    blocks: &'a [BlockInstance],
    gates: &'a BTreeMap<String, GateBinding>,
    shared_r_on: f64,
    x_initial: Option<&'a [f64]>,
    t_final: f64,
    step: TimeStep,
    max_adaptive_steps: usize,
    checkpoints: CheckpointControl<'a>,
    on_report: impl FnMut(BlockReport),
    on_step: impl FnMut(f64, OperatingPoint, BTreeMap<String, SignalValue>) -> Result<(), DaeError>,
) -> Result<CompletedRun, DaeError> {
    run_transient(
        TransientRun::new(source, dialect, t_final, step)
            .with_devices(diodes, ideal_switches)
            .with_blocks(blocks, gates)
            .shared_r_on(shared_r_on)
            .x_initial(x_initial)
            .max_adaptive_steps(max_adaptive_steps)
            .checkpoints(checkpoints),
        TransientCallbacks { on_report, on_step },
    )
}

/// [`simulate_transient_with_blocks_checkpointed`] with [`Indicators`].
#[deprecated(
    since = "0.18.0",
    note = "use `run_transient` with `TransientRun::indicators` (#189)"
)]
#[allow(clippy::too_many_arguments)]
pub fn simulate_transient_with_blocks_indicated<'a>(
    source: &'a str,
    dialect: Dialect,
    diodes: &'a BTreeMap<String, IdealDiode>,
    ideal_switches: &'a BTreeMap<String, IdealSwitch>,
    blocks: &'a [BlockInstance],
    gates: &'a BTreeMap<String, GateBinding>,
    shared_r_on: f64,
    x_initial: Option<&'a [f64]>,
    t_final: f64,
    step: TimeStep,
    max_adaptive_steps: usize,
    checkpoints: CheckpointControl<'a>,
    indicators: &'a Indicators,
    on_report: impl FnMut(BlockReport),
    on_step: impl FnMut(f64, OperatingPoint, BTreeMap<String, SignalValue>) -> Result<(), DaeError>,
) -> Result<CompletedRun, DaeError> {
    run_transient(
        TransientRun::new(source, dialect, t_final, step)
            .with_devices(diodes, ideal_switches)
            .with_blocks(blocks, gates)
            .shared_r_on(shared_r_on)
            .x_initial(x_initial)
            .max_adaptive_steps(max_adaptive_steps)
            .checkpoints(checkpoints)
            .indicators(indicators),
        TransientCallbacks { on_report, on_step },
    )
}

/// Every block's own state as a [`BlockSnapshot`], in block order — see `checkpoint`'s own
/// module doc comment for which variants are refused and why.
fn snapshot_block_states(
    blocks: &[BlockInstance],
    block_states: &[BlockState],
) -> Result<Vec<(String, BlockSnapshot)>, DaeError> {
    blocks
        .iter()
        .zip(block_states)
        .map(|(b, state)| {
            let snap = match state {
                BlockState::Stateless => BlockSnapshot::Stateless,
                BlockState::Dynamic { x, .. } => BlockSnapshot::Dynamic { x: x.clone() },
                BlockState::DiscreteDynamic {
                    x,
                    time_since_sample,
                    last_output,
                    ..
                } => BlockSnapshot::DiscreteDynamic {
                    x: x.clone(),
                    time_since_sample: *time_since_sample,
                    last_output: last_output.clone(),
                },
                BlockState::DiscretePid {
                    state,
                    time_since_sample,
                    last_output,
                    ..
                } => BlockSnapshot::DiscretePid {
                    int_state: state.int_state,
                    int_prev_e: state.int_prev_e,
                    filt_state: state.filt_state,
                    filt_prev_v: state.filt_prev_v,
                    time_since_sample: *time_since_sample,
                    last_output: *last_output,
                },
                BlockState::Vco { phase, .. } | BlockState::PhaseShiftPwm { phase, .. } => {
                    BlockSnapshot::Phase(*phase)
                }
                BlockState::Pmsm { x, .. } => BlockSnapshot::Pmsm { x: x.to_vec() },
                BlockState::Hysteresis { on, .. } => BlockSnapshot::Bit(*on),
                BlockState::SrLatch { q } => BlockSnapshot::Bit(*q),
                BlockState::FlipFlop { q, prev_clk } => BlockSnapshot::FlipFlop {
                    q: *q,
                    prev_clk: *prev_clk,
                },
                BlockState::Counter { count, prev_clk } => BlockSnapshot::Counter {
                    count: *count,
                    prev_clk: *prev_clk,
                },
                BlockState::CScript {
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                } => {
                    // Opt-in: only a library exporting the state triple can be read. Refused
                    // here, at the first snapshot, so a run that never asks for one is
                    // unaffected -- see `checkpoint`'s module doc comment.
                    if !instance.supports_state_io() {
                        return Err(DaeError::CheckpointUnsupportedBlock {
                            block: b.name.clone(),
                            kind: "cscript",
                        });
                    }
                    BlockSnapshot::CScript {
                        time_since_sample: *time_since_sample,
                        next_hit_dt: *next_hit_dt,
                        last_output: last_output.clone(),
                        xc: xc.clone(),
                        state: instance.state_bytes().map_err(DaeError::CScript)?,
                    }
                }
                BlockState::OctBlock {
                    session,
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                    ..
                } => BlockSnapshot::OctBlock {
                    time_since_sample: *time_since_sample,
                    next_hit_dt: *next_hit_dt,
                    last_output: last_output.clone(),
                    xc: xc.clone(),
                    state: session
                        .borrow_mut()
                        .save_state(instance)
                        .map_err(DaeError::Octave)?,
                },
                BlockState::OctFunction {
                    time_since_sample,
                    last_output,
                    ..
                } => BlockSnapshot::SampledFunction {
                    time_since_sample: *time_since_sample,
                    last_output: last_output.clone(),
                },
                #[cfg(feature = "python")]
                BlockState::PyFunction {
                    time_since_sample,
                    last_output,
                    ..
                } => BlockSnapshot::SampledFunction {
                    time_since_sample: *time_since_sample,
                    last_output: last_output.clone(),
                },
                #[cfg(feature = "python")]
                BlockState::PyBlock {
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                } => BlockSnapshot::PyBlock {
                    time_since_sample: *time_since_sample,
                    next_hit_dt: *next_hit_dt,
                    last_output: last_output.clone(),
                    xc: xc.clone(),
                    state: instance.pickle_state().map_err(DaeError::PyBlock)?,
                },
            };
            Ok((b.name.clone(), snap))
        })
        .collect()
}

/// The inverse of [`snapshot_block_states`]: overwrites the freshly constructed (from the
/// netlist) `block_states` with the checkpoint's. The deck hash has already matched, so a
/// shape mismatch here means a corrupted file, reported as such rather than indexed past.
fn restore_block_states(
    blocks: &[BlockInstance],
    block_states: &mut [BlockState],
    ckpt: &Checkpoint,
) -> Result<(), DaeError> {
    let corrupt = |name: &str| {
        DaeError::CheckpointFormat(format!(
            "block '{name}': the checkpoint's state does not match this block's kind"
        ))
    };
    if ckpt.blocks.len() != blocks.len() {
        return Err(DaeError::CheckpointFormat(format!(
            "checkpoint holds {} block state(s), deck declares {}",
            ckpt.blocks.len(),
            blocks.len()
        )));
    }
    for ((b, state), (name, snap)) in blocks.iter().zip(block_states).zip(&ckpt.blocks) {
        if *name != b.name {
            return Err(corrupt(&b.name));
        }
        match (state, snap) {
            (BlockState::Stateless, BlockSnapshot::Stateless) => {}
            (BlockState::Dynamic { x, .. }, BlockSnapshot::Dynamic { x: sx })
                if x.len() == sx.len() =>
            {
                x.clone_from(sx);
            }
            (
                BlockState::DiscreteDynamic {
                    x,
                    time_since_sample,
                    last_output,
                    ..
                },
                BlockSnapshot::DiscreteDynamic {
                    x: sx,
                    time_since_sample: st,
                    last_output: so,
                },
            ) if x.len() == sx.len() => {
                x.clone_from(sx);
                *time_since_sample = *st;
                last_output.clone_from(so);
            }
            (
                BlockState::DiscretePid {
                    state,
                    time_since_sample,
                    last_output,
                    ..
                },
                BlockSnapshot::DiscretePid {
                    int_state,
                    int_prev_e,
                    filt_state,
                    filt_prev_v,
                    time_since_sample: st,
                    last_output: so,
                },
            ) => {
                *state = DiscretePidState {
                    int_state: *int_state,
                    int_prev_e: *int_prev_e,
                    filt_state: *filt_state,
                    filt_prev_v: *filt_prev_v,
                };
                *time_since_sample = *st;
                *last_output = *so;
            }
            (BlockState::Vco { phase, .. }, BlockSnapshot::Phase(p))
            | (BlockState::PhaseShiftPwm { phase, .. }, BlockSnapshot::Phase(p)) => {
                *phase = *p;
            }
            (BlockState::Pmsm { x, .. }, BlockSnapshot::Pmsm { x: sx }) if sx.len() == 4 => {
                x.copy_from_slice(sx);
            }
            (BlockState::Hysteresis { on, .. }, BlockSnapshot::Bit(b)) => *on = *b,
            (BlockState::SrLatch { q }, BlockSnapshot::Bit(b)) => *q = *b,
            (
                BlockState::FlipFlop { q, prev_clk },
                BlockSnapshot::FlipFlop {
                    q: sq,
                    prev_clk: sp,
                },
            ) => {
                *q = *sq;
                *prev_clk = *sp;
            }
            (
                BlockState::Counter { count, prev_clk },
                BlockSnapshot::Counter {
                    count: sc,
                    prev_clk: sp,
                },
            ) => {
                *count = *sc;
                *prev_clk = *sp;
            }
            (
                BlockState::OctFunction {
                    time_since_sample,
                    last_output,
                    ..
                },
                BlockSnapshot::SampledFunction {
                    time_since_sample: st,
                    last_output: so,
                },
            ) => {
                *time_since_sample = *st;
                last_output.clone_from(so);
            }
            #[cfg(feature = "python")]
            (
                BlockState::PyFunction {
                    time_since_sample,
                    last_output,
                    ..
                },
                BlockSnapshot::SampledFunction {
                    time_since_sample: st,
                    last_output: so,
                },
            ) => {
                *time_since_sample = *st;
                last_output.clone_from(so);
            }
            #[cfg(feature = "python")]
            (
                BlockState::PyBlock {
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                },
                BlockSnapshot::PyBlock {
                    time_since_sample: st,
                    next_hit_dt: sn,
                    last_output: so,
                    xc: sxc,
                    state: bytes,
                },
            ) => {
                instance.restore_state(bytes).map_err(DaeError::PyBlock)?;
                *time_since_sample = *st;
                *next_hit_dt = *sn;
                last_output.clone_from(so);
                xc.clone_from(sxc);
            }
            (
                BlockState::CScript {
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                },
                BlockSnapshot::CScript {
                    time_since_sample: st,
                    next_hit_dt: sn,
                    last_output: so,
                    xc: sxc,
                    state: bytes,
                },
            ) => {
                // The deck hash covers the `lib=` path, not the library's contents: a `.so`
                // rebuilt without the triple since the checkpoint was written is caught here.
                if !instance.supports_state_io() {
                    return Err(DaeError::CheckpointUnsupportedBlock {
                        block: b.name.clone(),
                        kind: "cscript",
                    });
                }
                instance.restore_state(bytes).map_err(DaeError::CScript)?;
                *time_since_sample = *st;
                *next_hit_dt = *sn;
                last_output.clone_from(so);
                xc.clone_from(sxc);
            }
            (
                BlockState::OctBlock {
                    session,
                    instance,
                    time_since_sample,
                    next_hit_dt,
                    last_output,
                    xc,
                    ..
                },
                BlockSnapshot::OctBlock {
                    time_since_sample: st,
                    next_hit_dt: sn,
                    last_output: so,
                    xc: sxc,
                    state: bytes,
                },
            ) => {
                // Overwrites the slot `call_start` just initialised at construction.
                session
                    .borrow_mut()
                    .load_state(instance, bytes)
                    .map_err(DaeError::Octave)?;
                *time_since_sample = *st;
                *next_hit_dt = *sn;
                last_output.clone_from(so);
                xc.clone_from(sxc);
            }
            _ => return Err(corrupt(&b.name)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod sample_clock_tests {
    use super::{advance_sample_clock, SAMPLE_HIT_EPS};

    /// The carry is bounded by one period, in both directions, however far the step overshoots.
    ///
    /// This is the clamp's own test because the behaviour it prevents is not observable from a
    /// fixed-step run: there, a block whose period is below the step fires once per step either
    /// way, and the banked remainder is invisible in the trace. It becomes visible only when the
    /// step later drops below the period -- an adaptive run whose circuit got easier, or a
    /// checkpoint resumed at a finer step -- and is then spent as a burst of back-to-back hits.
    /// Asserting the invariant here catches it without having to construct that sequence.
    #[test]
    fn the_sample_carry_never_exceeds_one_period() {
        let period = 1e-3;
        let dt = 1e-2; // ten times the period: nine periods of unpayable debt per step
        let mut carry = period;
        for step in 0..10_000 {
            let (due, elapsed) = advance_sample_clock(&mut carry, Some(period), dt);
            assert!(
                due,
                "a block whose period is below the step must run on every step"
            );
            assert!(
                (elapsed - period).abs() < 1e-18,
                "told {elapsed}, not its period"
            );
            assert!(
                carry <= period + SAMPLE_HIT_EPS,
                "after {step} steps the carry is {carry}, more than one period ({period}): the \
                 unpayable remainder is accumulating and would be spent as a burst of hits if \
                 the step later dropped below the period"
            );
            assert!(
                carry >= 0.0,
                "the carry went negative at step {step}: {carry}"
            );
        }
    }

    /// The hits track the true multiples of the period, with the error bounded by one step and
    /// never accumulating -- the whole point of carrying the remainder rather than discarding it.
    #[test]
    fn hits_track_the_multiples_of_the_period_without_drifting() {
        let period = 2.5e-3;
        let dt = 1e-3; // 2.5 steps per period: never lands exactly
        let mut carry = period; // the always-due-first convention
        let mut t = 0.0;
        let mut hits = Vec::new();
        for _ in 0..1_000 {
            t += dt;
            if advance_sample_clock(&mut carry, Some(period), dt).0 {
                hits.push(t);
            }
        }

        let expected = (t / period).floor() as usize;
        assert!(
            hits.len().abs_diff(expected) <= 1,
            "{} hits in {t} s at a {period} s period; expected about {expected}",
            hits.len()
        );
        for (k, hit) in hits.iter().enumerate().skip(1) {
            let ideal = period * k as f64;
            assert!(
                (hit - ideal).abs() <= dt + 1e-12,
                "hit {k} at {hit} has drifted more than one step from {ideal}"
            );
        }
    }

    /// No threshold at all: a block with no `sample_time` is due every step and told the step.
    #[test]
    fn a_block_with_no_period_runs_every_step() {
        let mut carry = 0.0;
        let (due, elapsed) = advance_sample_clock(&mut carry, None, 7e-6);
        assert!(due);
        assert_eq!(elapsed, 7e-6);
        assert_eq!(carry, 0.0, "a block with no period must not accumulate one");
    }
}

#[cfg(test)]
mod next_pwm_edge_dt_tests {
    use super::next_pwm_edge_dt;

    /// The exact bug this guards against: once the adaptive loop lands a step precisely on a
    /// threshold (the whole point of `earliest_next_event_dt`), `theta_now == threshold` to
    /// float precision on the very next call. Naively that reads as "0 away," which an outer
    /// `.max(1e-15)` clamp turns into a real near-zero step instead of an error -- and since
    /// theta barely advances in a step that small, the SAME threshold reads as ~0 again next
    /// call too: an unbounded near-zero-dt stall that grows the in-memory row buffer without
    /// limit until the process (and, in the real run that found this, the whole machine) runs
    /// out of memory. Asserts the fixed behavior directly: landing exactly on `duty` must report
    /// "a full period away," not "already there."
    #[test]
    fn landing_exactly_on_a_threshold_reports_a_full_period_not_zero() {
        let freq = 600_000.0;
        let duty = 0.4;
        let red_frac = 0.0;
        let fed_frac = 0.0;
        let dt = next_pwm_edge_dt(duty, duty, red_frac, fed_frac, freq)
            .expect("finite freq must always report a next-edge estimate");
        let half_period = 0.5 / freq;
        assert!(
            dt > half_period,
            "landing exactly on duty's own threshold must report ~a full period away \
             ({half_period:.3e}s expected), not ~0 (got {dt:.3e}s) -- ~0 is exactly the bug \
             that stalled the adaptive loop and exhausted memory on a real run",
        );
    }

    /// Same case for the `red_frac` threshold (the other edge `Pwm`/`PhaseShiftPwm` compare
    /// against), landed a few `f64::EPSILON`-scale ULPs *past* the exact instant (real
    /// floating-point accumulation can produce this just as easily as landing exactly on it) --
    /// with `duty` set to the SAME threshold so there's only one edge in play, isolating this
    /// from the (correct, separately-tested) case where a genuinely different, nearer threshold
    /// exists.
    #[test]
    fn landing_a_few_ulps_past_a_threshold_also_reports_a_full_period_not_zero() {
        let freq = 300_000.0;
        let red_frac = 0.1;
        let theta_now = red_frac + 4.0 * f64::EPSILON;
        let dt = next_pwm_edge_dt(theta_now, red_frac, red_frac, 0.0, freq)
            .expect("finite freq must always report a next-edge estimate");
        let half_period = 0.5 / freq;
        assert!(
            dt > half_period,
            "landing a few ULPs past red_frac must report ~a full period away \
             ({half_period:.3e}s expected), not ~0 (got {dt:.3e}s)",
        );
    }

    /// Normal, non-degenerate cases stay essentially unchanged: a threshold genuinely ahead of
    /// `theta_now` reports (approximately) the real distance to it, not a full period.
    #[test]
    fn a_threshold_genuinely_ahead_reports_the_real_distance() {
        let freq = 100_000.0; // period = 10us
        let theta_now = 0.1;
        let duty = 0.4; // 0.3 of a period ahead
        let dt = next_pwm_edge_dt(theta_now, duty, 0.0, 0.0, freq).unwrap();
        let expected = 0.3 / freq;
        assert!(
            (dt - expected).abs() < 1e-9 / freq,
            "expected ~{expected:.3e}s, got {dt:.3e}s"
        );
    }
}

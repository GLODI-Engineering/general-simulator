# `dae-runtime`: circuit assembly and the transient loop

The crate where a netlist becomes numbers: it assembles a circuit's linear MNA system (built
by `general-mna`, including its `'D'` stamp) together with PWL device segments (from
`pwl-devices`) into one Linear Complementarity Problem, solves it (`lcp-solver`), and steps the
result through time. `crates/dae-runtime/src/lib.rs`'s module doc states the invariant this
whole repo exists for: "No Newton-Raphson, no voltage limiting, anywhere in this crate."

## The job boundary, stated and defended

`AGENTS.md`'s "Project boundaries" section assigns this repo exactly two jobs, and everything
in this crate is one of them:

1. **LCP-based mode selection for piecewise-linear devices** — deciding, once per timestep,
   which linear segment of every PWL device is active.
2. **Compiling continuous blocks into descriptor-DAE fragments** of the same
   `A x + K dx/dt = B u` shape circuits use — and, since the format-unification work, also
   *evaluating* the block graph over time (what the blocks *are* and how they parse lives in
   `general-mna`'s `block_graph`; see below).

Everything adjacent is deliberately someone else's: netlist parsing stays in
`general-spice-core` (`dae-runtime` receives an already-parsed, already hierarchy-flattened
statement list — `DaeError::Parse` merely wraps `general_mna::parse_and_flatten`'s failure),
and linear-device MNA stamping (R, C, L, V, I, G, E, F, H) plus numeric Schur-complement
reduction stays in `general-mna` (`MnaBuilder::build_statements` is called once, then the
result is *used* — never re-derived). The boundary is not cosmetic: it is what keeps the
numerically risky part of this project small enough to verify against hand-derived results
(see `verification-discipline.md`).

## Module map

- **`lib.rs`** — the core fold and the diode-only transient loop. The module doc's "generic
  Thevenin/LCP fold" derivation belongs to `lcp-formulation.md`; in one sentence here: each
  diode `k` is stamped as a fixed conductance `{k}_G` (pinned at the canonical reference slope
  `g_off`) plus a per-instance current-source symbol `{k}_Ioff`, which makes the whole linear
  system `A0` genuinely fixed, with every segment's nonlinearity pushed into the `max(0, ...)`
  `z` terms — and since the system is linear in those `Ioff` terms, substituting
  `V_k(z)` into each diode's guard equations *is* the LCP `(M, q)` this crate hands to
  `lcp_solver::solve`. Around that fold: `solve_dc` (diode-only DC operating point),
  `simulate_transient` (diode-only transient; `Scheme::Trapezoidal` most steps,
  `Scheme::BackwardEuler` for the very first step and after any LCP-resolved mode change —
  `dae-integration.md` covers why), `resolve_initial_state` (an explicit `x_initial` always
  wins; otherwise the netlist's own `ic=` values are honored via
  `general_mna::MnaSystem::initial_state`, which *assigns* them rather than solving a
  constrained operating point around them — see the 2026-09-11 journal entry),
  `solve_dc_with_ideal_switches`/`simulate_transient_gated` (gated-on switch
  stamped as a plain `r_on` switch reusing `general-mna`'s switch mechanism; gated-off switch
  folded into the LCP exactly like a diode, via
  `IdealSwitch::body_diode_for_drain_source_stamping` — `crate-pwl-devices.md` has the
  node-order history), plus the pieces every transient path shares: `Segment` classification
  from resolved `(z1, z2)`, `is_ringing` (trapezoidal's Nyquist-frequency oscillation
  signature — three consecutive sign-alternating, non-shrinking values of the same unknown,
  first caught as a ±3000 V oscillation on a nearly-floating switch node in
  `crates/dae-runtime/examples/llc_validation.rs`; full story in `ringing-and-fallback.md`),
  `RINGING_COOLDOWN_STEPS` (three backward-Euler steps after any fallback, because one
  corrective step re-fixed the *value* but not the *settledness* trapezoidal's derivation
  assumes), and `step_with_fallback`, the one function both loops use to pick the scheme —
  reasons known *before* solving (first step, a just-changed gate state, an active cooldown)
  force backward Euler up front; a diode-segment change or ringing, only detectable *after*
  trying trapezoidal, redoes the step with backward Euler.
- **`block_graph.rs`** — the block-graph transient loop (`run_transient`, which takes a
  `TransientRun` and a `TransientCallbacks`; see [below](#one-request-object)), and the
  evaluator for the
  `general_mna::block_graph` types. Its module doc states the ownership split: `general-mna`
  owns *what these types are* and *parsing them out of source text*
  (`general_mna::build_system`); this module owns *evaluating the graph over time*
  (`BlockState`, `evaluate_blocks`, `topological_order`). Also here: gate resolution
  (`resolve_gates` — every `GateBinding` is `Block(name)`, on while the named block's current
  output is `>= 0.5`), the sampled-data co-simulation order (read the previous circuit step's
  measurement → evaluate the whole graph once in the causal order `topological_order` derives
  → resolve gate states → solve the circuit step), `reject_sig2phys_wired_into_circuit` (a
  `sig2phys` converter's name used as a circuit node used to silently read `V(node) = 0`; now
  rejected up front, in both modes, with `DaeError::Sig2PhysUsedAsCircuitNode`), and
  `ADAPTIVE_STEP_HARD_CAP` (10,000,000 accepted adaptive steps — see `DaeError::
  AdaptiveStepStalled`). Causality and cycles are `block-graph-causality.md` /
  `block-graph-cycles.md`; the per-block RK4 convention is `block-graph-rk4.md`.
- **`element_currents.rs`** — the current through every element that is not an MNA branch
  (`R`, `C`, `D`, ideal switch, `I`, `G`, `F`), evaluated after each accepted step by whoever
  writes the run (the CLI does). A linear element's current is read back from its own stamp,
  built alone by `general-mna`, so no value is parsed twice; a capacitor's is the integrator's
  companion current for the step's `Scheme`, which every `OperatingPoint` now records in its
  `scheme` field; a diode's or a switch's is its active segment's, from the step's LCP solution.
  The module doc derives why these satisfy KCL at every step, and so why
  $\sum_k v_k i_k = 0$ row by row.
- **`element_powers.rs`** — the power every element absorbs, $p_k = (v_{p_k} - v_{n_k})\,i_k$,
  for each element whose current is recorded: a branch unknown (`V`, `L`, `E`, `H`) or one of
  `element_currents`'s. Stateless, so a checkpoint carries nothing for it; the passive sign
  convention makes one step's powers sum to zero (Tellegen), which the module doc states.
- **`step_control.rs`** — how a run picks its step size: `TimeStep::Fixed(dt)` (unchanged
  since before this module existed) or `TimeStep::Adaptive(AdaptiveConfig)`,
  local-truncation-error-driven, with `reltol`/`abstol` forming the per-unknown error scale
  `abstol + reltol * max(|x_trap|, |x_be|)` — the module doc notes, rather than hides, the
  simplification of one scalar `abstol` for voltages and currents alike where SPICE has
  `VNTOL`/`ABSTOL`. The user-facing half is `book/user-guide/src/time-stepping.md`.
- **`closed_loop.rs`** — `simulate_closed_loop_run` and `sawtooth_carrier`: a lighter
  fixed-topology convenience (a `Sum`-then-`Pid`-then-duty-comparator controller wired around
  a circuit's ideal switches, the one case it was first built for), kept for simple direct
  callers. Its module doc is explicit that this is *not* a closed-loop "mode": it is a
  sampled-data co-simulation — the controller reads the circuit's previous-step measurement,
  steps its own dynamics (RK4), and the result decides this step's gates before the circuit
  step solves — "literally how a real digital PID+PWM controller in an actual converter
  works." The general block-graph loop in `block_graph.rs` replaced it for the CLI, which uses
  the general path unconditionally for every ideal-switch-containing transient run.
- **`topology.rs`** — extracts each `D` element's two terminal node names from the caller's
  already-parsed (and per `general_mna::hierarchy::flatten`, already hierarchy-resolved)
  statement list. `general-mna` parses the same information internally but doesn't expose
  per-device topology in its public API; operating on the caller's own `statements` rather
  than re-parsing raw text is what keeps a diode declared inside a `.subckt` body visible
  under its flattened, dotted-path name (`X1.D1`) — a fresh from-scratch text re-parse would
  never see it. It also owns the `DeviceTable` the fold reads those terminals through: one
  entry per piecewise-linear device holding its input column and its two terminal unknowns as
  *indices*, derived once per built system instead of re-derived from strings on every step.
  It validates against the unknown order, the input order and the device names it came from,
  because a stale index is not an error anyone sees — it would read another unknown's voltage
  as a device's own terminal.
- **`linsolve.rs`** — the circuit-facing side of the dense solve that folds a circuit's linear
  part into the LCP, plus the caches that keep its work across steps (`SystemCaches`). The
  elimination itself is `general-mna`'s `factor`, an LU with partial pivoting whose factorisation
  a caller can keep; the Gauss-Jordan that used to live here was deleted once there was a
  factorisation to reuse instead.
  Still hand-rolled rather than `faer`, and `docs/architecture.md` holds that as a *condition* —
  once the circuit-facing crates need it — rather than a standing commitment. The number there is
  why it has not come due: the factorisation is 0.4% of a run at MNA order 48.

- **`diagnostic.rs`** — the L4 half of the output contract: a `DaeError` as a record a tool can
  branch on, built from the variant's own data rather than from its `Display`. One exhaustive
  `match` with no `_` arm maps each of the thirty-seven variants to a `code`, a `stage`, a
  `severity`, the netlist half of `where`, and its own named `fields`; a new variant with no code
  is therefore a compile error. `variant_path` lives here too, and is what replaced the CLI's
  scrape of Rust's `Debug` output. `REGISTRY` defines every code the program raises once, with
  its stage, severity and summary, and `UsageError` is the CLI's own failures in the same
  vocabulary (#195). `docs/contract/solve-codes.json` is generated from the registry, and
  `scripts/check-diagnostic-codes.sh` gates it against the mappings in this file. See
  [the L4 section of this engine's output-contract note](output-contract.md#l4--diagnostics).

- **`solve_location.rs`** — where in a run a failure happened: the step index, the solver time,
  and which piecewise-linear devices were conducting or blocking in the configuration that
  failed. Attached by `DaeError::at_step`, which `fold_and_solve` applies to every failure out of
  the fold — one place, so a failure from a code path added later is located too. The two halves
  of a configuration are kept apart because they are known to different standards: a gate
  command is exact for the failing step, while a diode's segment is the one the *previous*
  accepted step resolved, this step's own segments being exactly what failed to be computed. A
  device in no known state is omitted rather than guessed, and a solve that is not a step of a
  run at all — a single operating point — is given no location rather than step zero. The
  fold's last act is to check the state it solved for: a non-finite unknown is
  `DaeError::NonFiniteState`, located the same way (#199, GOTCHA-007). A matrix whose pivot
  search met a `NaN` or infinite entry never gets that far: `general-mna` refuses it, and the
  fold reports `DaeError::NonFiniteMatrix`, naming the unknown of the column it was met in
  (#220).

## One request object

A transient run is described once, as a `TransientRun`, and run by `run_transient`
([#189](https://github.com/GLODI-Engineering/general-simulator/issues/189)). Before, the
description was a parameter list repeated by six `simulate_transient_with_blocks*` functions,
each forwarding it positionally to the next, with a new function for every new option. The
owner's decision was one request object:

- **`TransientRun`** holds what the run is: the source, the dialect, the diodes and switches,
  the blocks and gates, `shared_r_on`, the initial state, `t_final` and the step. The optional
  behaviours are fields with defaults: `max_adaptive_steps` (`ADAPTIVE_STEP_HARD_CAP`),
  `checkpoints` (none) and `indicators` (none). `TransientRun::new(source, dialect, t_final,
  step)` starts with no devices and no blocks, and builder methods set the rest.
- **`TransientCallbacks`** holds what the caller does with it: `on_step` for each accepted step
  and `on_report` for a block's reports. Both are generic, not boxed, so a closure is inlined
  into the step loop as it was when it was a parameter.
- **`TransientRun::trace`** runs it and keeps every step, for a caller that wants the whole run
  back. It is the only caller that buffers.
- The two fixed-step engines whose gates come from closures share the request:
  `simulate_transient_gated(run, gate_signal)` and
  `simulate_closed_loop_run(run, ClosedLoopController, ClosedLoopCallbacks)`. Each panics on an
  adaptive step, or on blocks, gates, checkpoints or indicators, which it would otherwise
  ignore.

The old functions stay for one release as `#[deprecated]` wrappers that build a `TransientRun`
and call the new API. `tests/transient_run_request.rs` holds each wrapper to a bit-identical run.
They are removed in the release after. The public API changed, so the next crates.io release is a
minor bump.

## Indicators: values a run computes only when asked

`TransientRun::indicators` names per-step values that are not any block's output, published into each
accepted step's output map beside the blocks' own, under a name no block can have. The one
indicator so far is `clamped(NAME)` (#63), which the CLI's rule engine reads as an ordinary
quantity. It is $1$ on a step where the block's output differs from its unclamped value, else $0$:

- `kind=saturation`, `kind=limit`: the input is past a bound, compared directly rather than as
  output $\ne$ input, which a `NaN` input would make true.
- `kind=pid`, `kind=discretepid`: the anti-windup branch was taken -- `saturating_further` in
  `evaluate_blocks`, the condition the clamp already computes. A discrete PID keeps the flag in
  its `BlockState` and holds it between samples with its output. The flag is not in a
  checkpoint, so after a resume it reads $0$ until the next sample.

It is a separate entry point rather than a new parameter for the reason `_capped` is: no
existing caller changes. `evaluate_blocks` writes each flag into a per-block slice, which is
empty when nothing was asked, so a run that asked for nothing does one failed bounds check per
clamping block per step and nothing else. The flags reach the output map only after the step is
accepted and after `prev_outputs` is taken (`publish_indicators`). The first version inserted
them inside `evaluate_blocks`, and four indicators then cost about $1.4\,\mu\text{s}$ per step
in the fold alone: every output-map entry is copied into the symbol environment the MNA system is
evaluated against, twice per step, and an indicator is none of the circuit's business.

Measured with `probe_phases` on a buck with a `pid`, a `saturation`, a `limit` and a
`discretepid`, at $\Delta t = 10\,\text{ns}$ for 200,000 steps, six runs per build. The
changed region is the block-graph evaluation (`blocks=`), timed against the fold in the same
run. With no `clamped(...)` in the deck it was 29.2% of the fold before the change (runs
28.7-29.7%) and 29.8% after (29.2-30.1%), about 2 ms of a 275 ms region, at the size of the
run-to-run spread. Asking for all four indicators leaves the fold unchanged. The whole run then
takes about $0.85\,\mu\text{s}$ per step longer than the same deck with four `per_period` rules
on `I(L1)` instead (2.06 s against 1.89 s, four runs each, same build). That cost is the four
map insertions and the CLI's per-step passes over a map four entries longer.

The runtime publishes nothing for a name that is not a clamping block. Refusing such a name is
the CLI's job (`rules::check_clamped`), because the CLI has the line the card was written on.

## Where the rest of the story lives

This chapter is orientation. The depth is elsewhere: `lcp-formulation.md` (the fold into
`(M, q)`), `dae-integration.md` (trapezoidal vs backward Euler), `ringing-and-fallback.md`
(the detection and the cooldown), `switch-model-diodes.md` / `switch-model-ideal-switch.md`
(the endogenous vs exogenous mode split), `block-graph-descriptor.md` /
`block-graph-causality.md` / `block-graph-cycles.md` / `block-graph-rk4.md` (the block graph
itself), `python-blocks.md` / `octave-blocks.md` (the escape-hatch contracts the evaluator
invokes), and `measurements-architecture.md` (why `kind=measure` is deliberately *not* part
of this crate).

## Source material this was adapted from

- `crates/dae-runtime/src/lib.rs` — module doc, `DaeError`, `Scheme`, `solve_dc`,
  `simulate_transient`, `resolve_initial_state`, `Segment`/`classify_segments`, `is_ringing`,
  `RINGING_COOLDOWN_STEPS`, `step_with_fallback`, the ideal-switch entry points.
- `crates/dae-runtime/src/block_graph.rs` — module doc, `reject_sig2phys_wired_into_circuit`,
  `resolve_gates`, `run_transient` and its request and callbacks structs,
  `ADAPTIVE_STEP_HARD_CAP`.
- `crates/dae-runtime/src/step_control.rs`, `closed_loop.rs`, `topology.rs`, `linsolve.rs`,
  `diagnostic.rs`, `solve_location.rs` — module docs.
- `AGENTS.md` — "Project boundaries".
- `docs/journal/2026-09.md` — the 2026-09-11 `ic=` solve→assignment entry.

## Checkpoint and resume (`checkpoint.rs`)

`TransientRun::checkpoints` takes a `CheckpointControl` with three things in it: the run can
*start from* a `Checkpoint`, hand one to a callback every so much simulated time, and return the
final state as one. Its default is none of the three, so a run that does not ask is unchanged.

The design rule is that a snapshot is exactly the loop-carried state and nothing else — the
`snapshot` closure inside the loop and `restore_block_states` are the two places to read, and
they are deliberately written as a mirror pair. Two details matter for the bit-identity
guarantee:

- The loop's own `step_index` is saved and restored, so a resumed run's first step is not
  treated as "the first step of a run" (which forces backward Euler). Combined with the saved
  $x_{k-1}$, the resumed step is an ordinary trapezoidal continuation.
- The fixed-step arm computes its step count from `t_final - t`, and `t` itself is restored
  exactly, so the sequence of `t += dt` additions — and hence every rounding — is the one the
  uninterrupted run performed.

`Checkpoint::deck_hash` is a hand-rolled FNV-1a over the `Debug` rendering of the flattened
statements, dialect, blocks, models, gates and shared on-resistance — not `DefaultHasher`,
whose output is not stable across Rust versions and would make a file from one toolchain refuse
under another. A hash mismatch or an `unknowns` mismatch is `DaeError::CheckpointDeckMismatch`.

The final snapshot is opt-in (`CheckpointControl::final_snapshot`) rather than unconditional
for one reason: a `cscript` whose library does not export the checkpoint state contract cannot
be snapshotted, and that must only surface when a checkpoint was actually asked for. The first
cut of this feature returned a final snapshot always and broke every `cscript` CLI test — a
good illustration of why the refusal is lazy, not up front.

The escape hatches each carry their opaque state as bytes in `BlockSnapshot`:

- `pyblock` — `pickle`, no opt-in.
- `octblock` — `OctaveSession::save_state`/`load_state`: the `__gs_state.<name>` slot is copied
  to a scratch variable, `save('-binary', ...)`d to a temporary file under `std::env::temp_dir`
  (unique per process, child and call), read into Rust and deleted; `load` is the mirror. It
  rides the same marker-framed call protocol as every other session method, so an Octave-side
  failure is an ordinary `OctaveError::Runtime` and the session survives. No opt-in.
- `cscript` — `CScriptInstance::state_bytes`/`restore_state` over the
  `cscript_state_size`/`_write`/`_read` triple, resolved in `CScriptLibrary::load` as one
  `Option<StateIo>` so a partial set cannot exist past load time (it is a `MissingSymbol`
  naming the absent one). `supports_state_io()` is the up-front check the snapshot arm makes
  before refusing with `CheckpointUnsupportedBlock`. The restore arm re-checks it, because the
  deck hash covers the `lib=` path, not the `.so`'s contents.

The `CScript`/`OctBlock` variants were appended to `BlockSnapshot` after `PyBlock`; postcard
encodes a variant as its index, so every existing file decodes unchanged and `FORMAT_VERSION`
stayed at 1.

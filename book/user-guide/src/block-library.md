# Block library overview

Every `kind=` value the parser accepts is one row of the table below: the electrical PWL
devices, the signal-domain blocks, the two physical/signal converters that cross between them,
and the three kinds the CLI reads itself and strips before the solver sees the file (`rule`,
`port` and `measure`). The table is generated from the parser by
`scripts/generate-block-library.py`, and `scripts/gates.sh` fails when a kind is added to the
parser without a row, so the list cannot fall behind it. Each row links to the kind's entry in
the [Component Reference](component-reference.md), which has its parameters, its inputs and
outputs, its errors and a worked example.

The organizing idea, stated once so it doesn't surprise you later: **each block does one job
and is wired to the others by the caller.** An error signal is a `sum` block's own output, a
frequency-modulated PWM carrier is `sum -> pid -> sum -> pspwm` — there is no monolithic
"PID controller with built-in PWM" block, and there never will be: `general-mna/src/block_graph.rs`'s
module doc comment is explicit that a fused block "bakes a specific topology together," which
is the one thing the block graph exists to avoid. The same idea is why the waveform-arithmetic
function library (`cos`, `sin`, `atan2`, `if`, `limit`, ...) is one row of this table rather
than one row per function — see `sources-and-math.md`.

A `sig2phys` converter's output is consumed by *name* (as a `V`/`I` source's literal or a
gate's `ctrl=`), never wired into a node.

<!-- generated:block-kinds (scripts/generate-block-library.py) — do not edit by hand -->

91 `kind=` values, generated from the parser by `scripts/generate-block-library.py`.

| `kind=` | What it is | Library | Explained in |
|---|---|---|---|
| `ideal_diode` | a 3-segment PWL diode (breakdown / leakage / forward), the default when `kind=` is omitted. | Electrical devices | [PWL devices](pwl-devices.md) |
| `ideal_switch` | a gated-on channel (`r_on`) that falls back to its body diode when gated off; its gate is bound by `gate=` (see Gate Binding). | Electrical devices | [PWL devices](pwl-devices.md), [Gate Binding](component-reference.md#gate-binding) |
| `pid` | closed-loop error compensation with a filtered derivative and anti-windup. | Control / Continuous | [PID Controller](component-reference.md#pid-controller) |
| `statespace` | an arbitrary continuous-time linear block given directly as `(A, B, C, D)` matrices. | Control / Continuous | [State-Space](component-reference.md#state-space) |
| `tf` | a single-input single-output block given as a rational $N(s)/D(s)$. | Control / Continuous | [Transfer Function](component-reference.md#transfer-function) |
| `vco` | a bare, standalone oscillator producing a `[0, 1)` ramp from a frequency input. | Control / Continuous | [VCO (Voltage-Controlled Oscillator)](component-reference.md#vco-voltage-controlled-oscillator) |
| `discretepid` | the discrete-domain counterpart to `PID Controller`. | Control / Discrete | [Discrete PID Controller](component-reference.md#discrete-pid-controller) |
| `discretestatespace` | the discrete-domain counterpart to `StateSpace` — a plain linear recursion. | Control / Discrete | [Discrete State-Space](component-reference.md#discrete-state-space) |
| `discretetf` | the discrete-domain counterpart to `Transfer Function` — $Y(z)/U(z) = N(z)/D(z)$. | Control / Discrete | [Discrete Transfer Function](component-reference.md#discrete-transfer-function) |
| `clarke`, `clarkeinv`, `park`, `parkinv`, `clarkepark`, `clarkeparkinv` | one of the six Clarke/Park three-phase coordinate transforms. | Coordinate Transforms | [Coordinate Transform (Clarke/Park)](component-reference.md#coordinate-transform-clarkepark) |
| `phys2sig` | the only way a circuit quantity enters the signal domain. | Electrical Interface | [Phys2Sig (Physical-to-Signal Converter)](component-reference.md#phys2sig-physical-to-signal-converter) |
| `sig2phys` | the only legal way a signal-domain block's output drives a `V`/`I` source's magnitude or an ideal switch's gate. | Electrical Interface | [Sig2Phys (Signal-to-Physical Converter)](component-reference.md#sig2phys-signal-to-physical-converter) |
| `cscript` | call into a user-supplied, precompiled native shared library once per (block-local) step — an escape hatch for stateful behavior no existing block covers. | Extensibility | [CScript](component-reference.md#cscript) |
| `octblock` | call into a user-supplied, *stateful* Octave-compatible function once per step -- the Octave-hosted counterpart to `BlockKind::PyBlock`, and the stateful sibling of `BlockKind::OctFunc` (not a mode of it -- see that variant's own doc comment for the stateless contract this one deliberately does not share). | Extensibility | [OctBlock](component-reference.md#octblock) |
| `octfunc` | call a plain, stateless, named Octave-compatible function once per step. | Extensibility | [OctFunc](component-reference.md#octfunc) |
| `pyblock` | call into a user-supplied, stateful Python function once per step — the Python-hosted counterpart to `BlockKind::CScript`. | Extensibility | [PyBlock](component-reference.md#pyblock) |
| `pyfunc` | call a plain, stateless, named Python function once per step. | Extensibility | [PyFunction](component-reference.md#pyfunction) |
| `counter` | a clocked up/down counter. | Logic | [Counter](component-reference.md#counter) |
| `dff`, `jkff`, `tff` | an edge-triggered D/JK/T flip-flop. | Logic | [Flip-Flop](component-reference.md#flip-flop) |
| `hysteresis` | a bang-bang/hysteresis-band comparator. | Logic | [Hysteresis (Schmitt Trigger)](component-reference.md#hysteresis-schmitt-trigger) |
| `and`, `or`, `xor`, `nand`, `nor`, `xnor`, `not` | a combinational digital logic gate. | Logic | [Logic Gate](component-reference.md#logic-gate) |
| `srlatch` | a level-triggered set/reset latch. | Logic | [SR Latch](component-reference.md#sr-latch) |
| `pmsm` | a nonlinear permanent-magnet synchronous motor model. | Machines | [PMSM (Permanent-Magnet Synchronous Motor)](component-reference.md#pmsm-permanent-magnet-synchronous-motor) |
| `pwm` | fixed-frequency, duty-driven, active-high complementary PWM. | Power Electronics | [PWM Modulator 1](component-reference.md#pwm-modulator-1) |
| `pspwm` | frequency+phase+duty-driven, active-high complementary PWM with its own internal oscillator. | Power Electronics | [PWM Modulator 2 (Phase-Shift PWM)](component-reference.md#pwm-modulator-2-phase-shift-pwm) |
| `const` | a fixed reference value — a setpoint, bias, or offset that doesn't vary with time. | Sources | [Constant](component-reference.md#constant) |
| `filewave` | a measured waveform — an oscilloscope capture, or a table a microcontroller printed over a serial link — as a source the solver can drive a circuit with, and as a reference a run can be graded against. | Sources | [File-Backed Source (filewave)](component-reference.md#file-backed-source-filewave) |
| `pwc` | a time schedule that holds a constant value between its breakpoints — reference schedules and step tests. | Sources | [Piecewise-Constant Source (pwc)](component-reference.md#piecewise-constant-source-pwc) |
| `pwl` | a time waveform linearly interpolated between breakpoints — real SPICE PWL semantics in the signal domain. | Sources | [Piecewise-Linear Source (pwl)](component-reference.md#piecewise-linear-source-pwl) |
| `time` | the current simulated time as a signal — the block-diagram "clock" source. | Sources | [Time](component-reference.md#time) |
| `sinwave`, `pulsewave`, `expwave`, `sffmwave` | the electrical domain's four non-PWL time-varying source forms, reusable as zero-input signal references. | Sources | [Waveform Sources (sinwave / pulsewave / expwave / sffmwave)](component-reference.md#waveform-sources-sinwave--pulsewave--expwave--sffmwave) |
| `gain` | scales its single input — a plain factor, or a full matrix-vector product. | Sources / Math operations | [Gain](component-reference.md#gain) |
| `product` | multiplies all its inputs together. | Sources / Math operations | [Product](component-reference.md#product) |
| `saturation` | clamps its single input to a symmetric ±limit. | Sources / Math operations | [Saturation](component-reference.md#saturation) |
| `sum` | weighted sum of its inputs, one sign per input — e.g. an error junction. | Sources / Math operations | [Sum](component-reference.md#sum) |
| `table` | linear interpolation through a fixed `(x, y)` table. | Sources / Math operations | [Table Lookup](component-reference.md#table-lookup) |
| `atan2`, `anglewrap`, `hypot`, `max`, `min`, `pow`, `pwr`, `pwrs` | one of the eight two-argument real functions — `atan2`/`hypot`/`pow` family, `min`/`max`, `anglewrap` — as a stateless block. | Sources / Math operations | [Waveform Arithmetic Functions (binary)](component-reference.md#waveform-arithmetic-functions-binary) |
| `if`, `limit` | a threshold select (`if`) and a clamp (`limit`) — the two three-argument functions. | Sources / Math operations | [Waveform Arithmetic Functions (ternary: if, limit)](component-reference.md#waveform-arithmetic-functions-ternary-if-limit) |
| `abs`, `acos`, `acosh`, `asin`, `asinh`, `atan`, `atanh`, `buf`, `ceil`, `cos`, `cosh`, `exp`, `floor`, `int`, `inv`, `ln`, `log10`, `round`, `sgn`, `sin`, `sinh`, `sqrt`, `tan`, `tanh`, `u`, `uramp` | one of the 26 single-argument real functions — trig, exponential/log, rounding, sign, step — as a stateless block. | Sources / Math operations | [Waveform Arithmetic Functions (unary)](component-reference.md#waveform-arithmetic-functions-unary) |
| `rule` | a condition watched during the run (a rating, a bound, a balance), reported as a pair of edge events with a severity and an action; observes only, except `action=stop`. | Run checks (read by the CLI, never by the solver) | [Rules and ratings](rules-and-ratings.md) |
| `port` | a declared power port, a voltage and a current, that a run's power and efficiency are computed from. | Run checks (read by the CLI, never by the solver) | [Ports and efficiency](ports-and-efficiency.md) |
| `measure` | an ngspice `.measure`-style computation over the completed trace, written to `<netlist stem>.log`. | Run checks (read by the CLI, never by the solver) | [`kind=measure`](measurements.md) |

<!-- /generated:block-kinds -->

Two rows are worth reading before you write your first netlist: `ideal_switch` (its
`(drain, source)` node-order convention — `pwl-devices.md` says "read this before wiring a
switch") and `sig2phys` (nothing else may appear in a gate's `ctrl=` or a source's literal
field; `gate-bindings.md`'s "Two real errors worth knowing before you hit them" section is the
short version).

## Where the table comes from

- the `match kind` in general-mna's `build_kind` (`src/system_builder.rs`): one arm per kind,
  and the fall-through that resolves the math functions, logic gates and flip-flops by name
  through `continuous-blocks`;
- the `BlockKind` variant each arm builds, and the `<!-- component -->` doc comment on that
  variant in general-mna's `src/block_graph.rs`, which gives the row its purpose, its library
  and its Component Reference link;
- `crates/general-simulator-cli/src/rules.rs` and `measure.rs`, for the three kinds the CLI
  strips;
- a short hand-written list in the generator for the kinds no Component Reference entry
  documents, which the generator checks against the parser in both directions.

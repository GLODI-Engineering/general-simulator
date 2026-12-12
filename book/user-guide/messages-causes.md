# What usually causes each diagnostic code

Hand-written source for the *What usually causes it* paragraphs of the generated
`src/messages.md`. One `## <code>` section per code, the code exactly as the registries spell it;
everything else on the page (stage, severity, summary, hint) comes from the registries and is not
repeated here.

`scripts/generate-messages.py --check` fails when a section names a code no registry declares,
and when a code general-simulator raises has no section. A gsim-core code may have none; its hint
is exported by gsim-core itself.

Write for the person who has just seen the code: the usual mistake first, then what to change.

## adaptive-step-stalled

The adaptive step controller kept shrinking the step and took more than `--max-steps` accepted
steps (10,000,000 by default) without reaching `--tfinal`. Usual causes: an `--abstol` carried
over from a circuit with much larger or smaller signals, so the error estimate is never met; or
a switching circuit whose edges the controller resolves over and over. A fixed step (`--dt`) is
the usual cure for a switching converter; see [Fixed vs. adaptive time stepping](time-stepping.md).

## algebraic-loop

Blocks read each other's outputs within the same step, so no evaluation order exists: a `sum`
feeding a `pid` whose output feeds the same `sum`, or a block reading its own output. The message
lists the loop, block by block. Break it by reading one block's previous output, `prev:<name>`,
somewhere in the loop: a one-sample delay that turns it into sampled feedback. See
[Signals](signals.md).

## bad-value

A flag was given a value it does not accept, for example `--mode ac`. The
message says what the flag accepts. `general-simulator --help` lists every flag with its values.
`--mode dc` is also refused this way for a deck that needs blocks evaluated: an ideal switch,
whose gate is block-driven, or a source whose value is a `kind=sig2phys` converter's output.

## block-initial-condition-length

A block was built with an `ic=` whose length differs from its number of states. A netlist cannot
reach this code (general-mna checks the same thing when it reads the line, and names the line);
it comes from a program that builds blocks directly through the Rust API.

## build

The netlist parsed, but a statement in it cannot be turned into circuit equations: an element
general-mna has no stamp for, an element with the wrong number of nodes, an unknown parameter on
a device card, two elements with the same name, a current-controlled source naming an element
that carries no branch current, a `K` naming an unknown inductor, or a `.IC` aimed at something
the netlist does not have. The message names the element and, usually, the line.

## build-warning

Assembling the circuit noticed something it did not apply, and went on: typically a `.param`
that nothing reads and that could not be parsed, or a `.NODESET`, which this simulator does not
use. The run is otherwise unaffected; read the message to confirm the ignored line was not
meant to matter.

## c-script

A `kind=cscript` block's library could not be loaded or called: the `lib=` path does not exist or
is not a shared library for this platform, it was built for another architecture, or it does not
export a function the block needs (the message names the symbol, and which functions the block's
`xc_count` requires). When `lib=` has no suffix, the
message lists every platform name that was tried and why each was refused. See
[The CScript escape hatch](cscript.md).

## c-script-arity-mismatch

The library exports `cscript_arity`, and the number of inputs or outputs it declares differs
from what the netlist wires to the block (`in=`/`inputs=`, `outputs=`). Usually the C source and
the netlist were edited separately. Without this check the mismatch would be an out-of-bounds
array access in C, so it is refused before the first step.

## c-script-build-record-disagrees

The block states with `expect=` the defines its library was built with, and the build record
beside the library says otherwise, or there is no record. The usual cause is a library left over
from a build with other parameters: rebuild it from the deck's current values, or correct
`expect=` if the deck is what is out of date. See [The CScript escape hatch](cscript.md).

## c-script-build-record-unreadable

The block states `expect=`, and the build record beside its library exists but could not be
read: a format this engine does not understand, or a damaged file. Nothing was checked, and the
run went on. Regenerate the record with the build step that wrote it.

## c-script-requires-clone-for-adaptive-step

The run uses adaptive stepping (no `--dt`), which may reject a trial step and retry it, and the
block's library does not export `cscript_clone`, so its state cannot be copied before the trial.
Run with a fixed step (`--dt`), or add `cscript_clone` to the library.

## c-script-requires-next-sample-hit-for-variable-sample-time

The block declares `ts=variable`, so it decides when it is next sampled, and its library does
not export `cscript_next_sample_hit`, the function that says when. Export it, or give the block a
fixed `ts=`.

## checkpoint-deck-mismatch

`--resume` was given a checkpoint written by a different netlist: an element, block or device
was added, removed or renamed since the checkpoint was taken, so the unknowns no longer line up.
The message gives both unknown counts. Resume from a checkpoint taken from this same netlist, or
start the run again. See [Checkpoint and resume](checkpoint-resume.md).

## checkpoint-format

The file given to `--resume` is not a checkpoint, is truncated, or was written by a version of
general-simulator whose checkpoint format this one does not read.

## checkpoint-io

A checkpoint could not be read or written: the `--checkpoint-out` directory does not exist or is
not writable, the disk is full, or the `--resume` file does not exist.

## checkpoint-unsupported-block

The run asks for a checkpoint (`--checkpoint-out`), and it has a block whose state cannot be
saved: a `kind=cscript` whose library exports none of `cscript_state_size`, `cscript_state_write`
and `cscript_state_read`, so its state is a C object only that library can lay out. Add the
three functions, or run without a checkpoint. Nothing is written partially.

## diode-without-parameters

A `D` element has no `kind=ideal_diode` card naming it, so it has no piecewise-linear
parameters. A `D` line carries only its two nodes; the parameters are on a separate card with
the same name:

```text
D1 2 0 idealdiodemodel
D1 kind=ideal_diode g_on=100 g_off=0 v_f=0.4 v_breakdown=-100 g_breakdown=0
```

The record names the element and its line. The run is refused before any step, in both modes.

## duplicate-block-name

Two blocks share one name, so a reference to it could mean either. Usually a block copied and
not renamed; the collision can also be with an extra output name a block declares
(`outputs=` of a `cscript`, the outputs of a transform, `pmsm`, `pwm` or `pspwm`).

## duty-out-of-range

A `pwm` or `pspwm` block was driven with a duty outside $[0, 1]$, and clamped it. Reported once
per block. Usually a controller with no output limit; give the `pid` a clamp, or put a
`saturation` before the modulator.

## evaluate

An expression in the netlist could not be evaluated: it names a symbol that nothing defines (a
misspelt `.param`, or a parameter whose own default reads an undefined name; the message follows
the chain to the name to fix), it divides by zero, or it takes the square root of a negative
number.

## gate-target-not-sig2-voltage

An ideal switch's `ctrl=` names a block that is not a `kind=sig2phys` converter with
`domain=voltage`: usually the `pwm`, `pid` or comparator block itself. A gate is a voltage, so the
signal must cross into the circuit through a converter. Add `kind=sig2phys domain=voltage
in=<block>` and name that in `ctrl=`. See [Gate bindings](gate-bindings.md).

## incompatible-flags

Two flags were given that cannot both apply, and the message says why: `--dt` together with
an adaptive-step flag (`--dt-max`, `--reltol`...), a checkpoint flag under `--mode dc`, or
`--out-every` with `--format samples`.

## initial-condition

The netlist's `ic=` values cannot all be met at once: a loop of capacitors whose declared
voltages do not sum to zero, a capacitor with an `ic=` across an ideal voltage source of another
value, or inductors in series declaring different currents. Remove the conflicting `ic=`, or make
the values agree.

## io

Writing this run's output failed: the `--out` or `--events` path is in a directory that does not
exist or is not writable, the disk is full, or the program reading stdout closed it early.

## lcp

The solver that decides which diodes and switches conduct found no consistent combination at
this step. The usual causes are in the circuit, not the solver: an inductor current with nowhere
to go when its switch opens (no freewheeling diode, no snubber), two ideal devices in a loop with
no resistance between them, or a voltage source shorted through conducting devices. The message
says whether the very first configuration already had no solution (a deck problem) or the run had
moved before failing (a problem at this instant), and the record gives the step and time.

## linear

The circuit matrix is singular: some node voltage or branch current is not determined by the
netlist. The usual causes are a floating node (connected only through capacitors, or not at
all), a voltage source shorted by another voltage source or a loop of them, or inductors in series
with no other path. Add a large resistor to ground on the floating node, or remove the redundant
source.

## missing-value

A flag that takes a value was given last, with nothing after it (`--tfinal` at the end of the
line), or no netlist path was given at all.

## non-finite-block-output

A block produced `NaN` or an infinite value, and the run was stopped there rather than feed it
into the circuit. Usual causes: a division by a signal that reaches zero, `ln` or `sqrt` of a
signal that goes negative, an unstable `tf` or `statespace`, or a script block returning garbage.
The record names the block and the time. When the value would drive the circuit through a
`sig2phys` converter, the record still names the block that produced it, with the converter in
`fields.converter`, and the process exits 4.

## non-finite-matrix

The circuit matrix holds an infinite or `NaN` entry. Almost always an infinite conductance: a
resistor of value zero, or an ideal switch with `r_on=0`, both stamped as $1/R = \infty$. Give the
resistance a small finite value instead.

## non-finite-state

A step solved and some unknowns came out `NaN` or infinite, so the run was stopped rather than
write them as a waveform. The record names the unknowns. The causes are those of
`non-finite-matrix` that the factorisation could not see, such as an overflow from a very large
source across a very large resistance. The process exits 4.

## oct-block-does-not-support-adaptive-step

A `kind=octblock` block's state lives inside the shared Octave session and cannot be rolled back
when an adaptive step is rejected. Run with a fixed step (`--dt`).

## oct-block-missing-required-file

A `kind=octblock` block's `path=` directory lacks one of the `.m` files its contract requires; the
message names the file it looked for. Usually a misspelt `function=`, or `path=` pointing at the
wrong directory. See [The Octave escape hatch](octave-blocks.md).

## oct-block-requires-next-sample-hit-for-variable-sample-time

A `kind=octblock` block declares `ts=variable` and its directory has no
`<function>_next_sample_hit.m` to say when it is next sampled. Add the file, or give the block a
fixed `ts=`.

## oct-function-file-missing

A `kind=octfunc` block's `path=` names a file that does not exist, usually a typo. It is refused
rather than run, because the function name alone might resolve to another file on Octave's path.

## oct-function-resolves-to-another-file

A `kind=octfunc` block names one file, and Octave would run a different one with the same
function name, usually a copy in the current working directory, which Octave searches first.
Rename or remove the other file, or run from another directory.

## oct-function-name-differs

A warning, and the run goes on. A `kind=octfunc` block's `function=` names one function and its
file's `function` line defines another. Octave runs a function file's first function under the
file's name, so the file's function is what runs. Make the two names agree.

## octave

The Octave interpreter failed: `octave-cli` is not on `PATH` (install Octave, or put it on
`PATH`), the Octave process died, or the block's function raised an error, which the message
quotes. When an `octfunc` function takes a different number of parameters from the inputs the
block wires, the message starts with both counts. See
[The Octave escape hatch](octave-blocks.md).

## parse

The netlist, or a line the CLI reads itself (`kind=rule`, `kind=port`, `kind=measure`), could not
be read: a syntax error, an unknown `kind=`, a field a kind does not accept, or a missing
required field. The message names the line. See [Grammar overview](netlist-grammar.md) and the
[Component Reference](component-reference.md).

A current rating (`i_max=`, `i_sat=`) on a resistor, capacitor, diode or ideal switch is refused
the same way. The run writes that element's current as an `I(name)` column, but a rule reads only
the currents the solver solves for (`V`, `L`, `E`, `H`). Rate a zero-volt source in series with
the element instead. See [Rules and ratings](rules-and-ratings.md).

## py-block

A `kind=pyblock` or `kind=pyfunc` block failed: its `.py` file could not be loaded, it does not
define the function the block needs, or the function raised an exception, which the message
quotes. Two cases are named rather than quoted as Python's `TypeError`: `output` returning a
different number of values from the outputs the block declares (`fields.reason` is
`output-count`, with `declared` and `returned`), and a function defined with the wrong parameters,
where the message adds how the engine calls it. See [The Python escape hatch](python-blocks.md).

## py-block-requires-next-sample-hit-for-variable-sample-time

A Python block declares `ts=variable` and its `.py` file does not define `next_sample_hit`, the
function that says when it is next sampled. Define it, or give the block a fixed `ts=`.

## python-support-not-compiled-in

The netlist has a `kind=pyblock` or `kind=pyfunc` block, and this binary was built without Python
support, as the release binaries are. `general-simulator --capabilities` says `python=no` for such
a binary. Build one with `cargo build --release -p general-simulator-cli --features python`.

## sample-period-below-step

A sampled block's `ts=` is shorter than the solver step, so it runs once per step, slower than
asked. Reduce `--dt` below the block's period, or lengthen `ts=`. See
[Fixed vs. adaptive time stepping](time-stepping.md).

## sig2phys-used-as-circuit-node

A `kind=sig2phys` converter's name is used as a node on an element line. A converter has no
terminals: it is consumed by name, as a source's value (`V1 a 0 VDRV`) or a switch's `ctrl=`.
Wired as a node, it would be an undriven node silently solving to 0 V.

## source-not-sig2-physical-converter

A `V` or `I` source's value names a block that is not a `kind=sig2phys` converter of the right
domain (`domain=voltage` for `V`, `domain=current` for `I`): usually the controller block itself.
Put a converter between the block and the source and name the converter. A source inside a
`.subckt` is checked the same way, under its flattened name (`X1.Vs`).

## stop-requested

A `kind=rule` with `action=stop` fired and the run ended cleanly before `--tfinal`. Not a
failure: the event stream says which rule and when, and the final checkpoint is still written, so
the run can be resumed once the rule is adjusted. The process exits 3. See
[Rules and ratings](rules-and-ratings.md).

## table-input-out-of-range

A `kind=table` block was read below its first or above its last point and held the end value.
Reported once per block. Extend the table, or check the signal driving it.

## unknown-block-input

A block reads a signal that no block or measured quantity produces: a misspelt block name in
`in=`/`inputs=`, a reference to a block that was deleted, or a `ctrl=` naming nothing. Block order
in the file does not matter.

## unknown-diode-input

A `kind=ideal_diode` card gives parameters for a device the netlist has no `D` element for:
usually a misspelt name, a `--devices` file naming a device the netlist does not have, or a
diode element that was deleted while its card was kept. The record names the card and, when the
card is in the netlist, its line. The opposite case, a diode with no card, is
`diode-without-parameters`.

## unknown-flag

An argument is not a flag this program knows (often a typo, or a flag from another simulator),
or a flag came before the netlist path, which must come first:
`general-simulator <netlist> [OPTIONS]`.

## unreadable-file

A file named on the command line could not be read: the netlist or `--devices` path does not
exist (relative paths are taken from the current directory), or it is not readable.

## vector-signal-not-supported

A block that takes a scalar was given a vector signal, or `sum`/`product` was given a mix of
scalars and vectors. The developer guide's *Vector signals* chapter lists which blocks accept
vectors and under what rule.

## vector-signal-size-mismatch

Two vector signals feeding one block have different lengths, or a vector's length differs from
the size the block declares (a matrix `gain`'s column count, a `statespace`'s input count).

## wave-capture-too-short

A `kind=filewave` block declares `after=error`, and its file ends before `--tfinal`. Refused
before the first step, because past its last sample the source would hold a flat line. Shorten
the run, capture more data, or choose `after=hold`, `repeat` or `zero`. See
[Measured waveforms](measured-waveforms.md).

# Command-line flags

```text
general-simulator <netlist> [OPTIONS]
```

`<netlist>` is the one required positional argument, the `.cir` file to run, and it comes first.
Every flag is optional. The tables below are the CLI's own `--help`, regenerated from it by
`scripts/generate-cli-reference.py`; `scripts/gates.sh` fails when a flag is added to `--help`
and not here. The sections after them explain the flags that need more than a line.

<!-- generated:cli-flags (scripts/generate-cli-reference.py) — do not edit by hand -->

Generated from `general-simulator --help` by `scripts/generate-cli-reference.py`: 29 arguments, in the help text's own groups and words.

### Usage

| Argument | What it does | Default |
| --- | --- | --- |
| `<netlist>` | The .cir deck to run. Required, and positional: it comes first. Device and block declarations may sit in the same file or in a separate --devices file. |  |

### Analysis

| Argument | What it does | Default |
| --- | --- | --- |
| `--mode dc\|transient` | `dc` solves a single operating point; `transient` runs the resolved timestep loop. | `dc` |
| `--tfinal T` | End time in seconds, under --mode transient. | `1.0` |

### Time stepping

Fixed or adaptive -- these two groups are mutually exclusive.

| Argument | What it does | Default |
| --- | --- | --- |
| `--dt DT` | Fix the step size. Deterministic and exactly reproducible; the right choice while a deck is being developed. |  |
| `--dt-max T`, `--dt-min T`, `--dt-init T` | Adaptive bounds, used when --dt is omitted. |  |
| `--reltol R`, `--abstol A` | Adaptive local-truncation-error tolerances. --abstol has to match your own circuit's signal magnitudes: a value carried over from a smaller circuit drives the step size into the ground. |  |
| `--max-steps N` | Cap on accepted adaptive steps, after which the run aborts rather than growing its in-memory trace without limit. Adaptive only. | `10000000` |

### Output

| Argument | What it does | Default |
| --- | --- | --- |
| `--format csv\|raw\|samples` | `csv` prints to stdout; `raw` writes a binary SPICE rawfile, which ngspice and PySpice read; `samples` writes a .gsim_samples container. Pick `samples` for a long run you intend to look at. The other two are row-major, so plotting five of seventy signals means reading and parsing all seventy, and showing one millisecond out of two hundred means scanning from the start. `samples` stores each signal separately with a min/max pyramid over it, so a viewer reads a screen's worth of points whatever the run's length. | `csv` |
| `--out <path>` | Destination for --format raw and --format samples. Ignored for csv, which always goes to stdout -- redirect it. |  |
| `--out-every N` | Write only every Nth resolved point. Thins the file, never the computation: every step is still taken and kind=measure still sees every point. A stride is safe when it is far narrower than the narrowest feature you intend to see, and lossy in a way nothing can detect when it is not: an overshoot between two kept points is simply absent from the file. Resolving a 46 ns transition at a 40 fs step, --out-every 1000 still leaves 2500 points across it and loses nothing real. Thinning a 20 ms run of a switching converter by the same factor loses the switching. When the feature is comparable to the step, or you do not know, use --format samples: it keeps both extremes of every interval, at about 3% of the run's size. Cannot be combined with --format samples -- the stride would remove the peaks before the pyramid could record them, and the file would still look complete. | `1` |
| `--currents all\|branches` | Which currents a transient run writes. `all` adds, after the solved unknowns, I(&lt;name&gt;) for every resistor, capacitor, diode, ideal switch, current source and G/F source: the current through it, first terminal to second, computed from each step's solution (a capacitor's by the step's own integration formula, so it agrees with the charge). `branches` writes only the currents the solver solves for (V, L, E, H), one column per element being a lot of columns on a large deck that only needs its voltages. kind=measure can name any column written; a rule, a rating and a kind=port read every current either way. | `all` |
| `--powers none\|all` | Whether a transient run writes element powers. `all` adds, after the currents, P(&lt;name&gt;) for every element whose current the run records (V, L, E, H and every element --currents all lists): the power it absorbs, the voltage from its first terminal to its second times its current, so a resistor reads positive and a delivering source negative, and one step's powers sum to zero. kind=measure can name P(&lt;name&gt;) either way, so type=avg out=P(V1) works without the columns being written. | `none` |

### Events

| Argument | What it does | Default |
| --- | --- | --- |
| `--events <path>` | Where the JSONL event stream goes. | `<netlist stem>.events.jsonl` |
| `--events-text <path>` | Where its human-readable twin goes. Moves independently of --events. A path given to --events is emptied at the start of every run. Otherwise both are written only for a netlist that declares rules. | `<netlist stem>.events.txt` |
| `--progress` | Write a record:"progress" line to the event stream every 0.5 s of wall-clock time, and once when the run ends: the simulated time reached, --tfinal and the step. Needs a stream (--events, or a netlist that declares rules) and --mode transient. |  |
| `--fail-on <severity>` | The lowest severity that makes this process exit 2: info, warning, error or fatal. A rule that ends the run still exits 3, and a non-finite state still exits 4, whatever this is set to. | `error` |

### Checkpoints

| Argument | What it does | Default |
| --- | --- | --- |
| `--checkpoint-out <file>` | Write the run's complete state at --tfinal, so a later run can --resume it and continue bit-identically. |  |
| `--checkpoint-every T` | Also rewrite that file every T seconds of simulated time, so a killed run loses at most T. |  |
| `--resume <file>` | Continue from a checkpoint. --tfinal stays absolute, and a checkpoint only loads into the deck it came from. |  |

### Other

| Argument | What it does | Default |
| --- | --- | --- |
| `--devices <file>` | Read PWL-device and block declarations from a second file instead of the netlist itself. |  |
| `--capabilities` | Print what *this* binary can run, as key=value lines, and exit. `python=yes\|no` is the one that cannot be answered any other way: a release build is deliberately built without the `python` feature, and this help text says `kind=pyblock needs --features python` whatever this binary is. `cscript_include=` names a directory holding the C-script header when this binary has one to name, and is absent when it has not. |  |
| `--cscript-header` | Print `gsim_cscript.h` -- the ABI a `kind=cscript` block implements -- to stdout, and exit. Redirect it beside the source you are compiling and you need no `-I` at all. The text is embedded in this binary, so it works however this binary was installed. |  |
| `-h`, `--help` | Print this help. |  |
| `-V`, `--version` | Print the version. |  |

<!-- /generated:cli-flags -->

A few facts the help text has no room for:

- `--devices` is rarely needed: a netlist is normally one self-contained file, and the module
  doc comment on `crates/general-simulator-cli/src/main.rs` says why.
- `--max-steps` ends the run with `adaptive-step-stalled` when it trips. Each accepted step holds
  a row in memory for the rest of the run, so a stalled controller would otherwise grow memory
  without limit. A `--dt` run takes a precomputed number of steps and cannot stall this way. See
  [Fixed vs. adaptive time stepping](time-stepping.md).
- `--events` also receives the diagnostic record a failed run writes. A path that cannot be
  created is an error.
- `--checkpoint-out`, `--checkpoint-every` and `--resume` are transient only: with `--mode dc`
  they are refused as `incompatible-flags`. See [Checkpoint and resume](checkpoint-resume.md).
- `--fail-on` is explained with the rules it applies to, in
  [Rules and ratings](rules-and-ratings.md).
- `--help`, `--version`, `--capabilities` and `--cscript-header` print to stdout and exit 0.
  Asking for help is not a misuse, so it does not go to stderr with a failing status the way a
  wrong argument does. `--version` prints the program name, `general-simulator`, not the
  crate's.

Those four are read before the positional `<netlist>`, because every argument is otherwise a
path to this CLI: before they existed, `general-simulator --version` answered
`error: reading --version: No such file or directory` with status 1. Anything probing the binary
to decide whether it works read that as a broken solver — the VS Code front end's own discovery
did, and rejected every binary it was pointed at.

For the same reason a flag typed *before* the netlist now names itself rather than blaming a
missing file:

```text
$ general-simulator --tfinal 1e-3
error: unrecognized argument '--tfinal', or a flag given before the netlist.
The netlist path comes first: general-simulator <netlist> [OPTIONS]
Run `general-simulator --help` for the full list.
```

`--dt` and any of `--dt-max`/`--dt-min`/`--dt-init`/`--reltol`/`--abstol` are mutually
exclusive — pick fixed-step or adaptive stepping, not both. Omitting `--dt` entirely selects
adaptive stepping, the default, the same local-truncation-error approach every real SPICE-family
tool uses by default when only the run length is given.

## `--capabilities`: what *this* binary can run

```console
$ general-simulator --capabilities
program=general-simulator
version=0.9.0
python=no
octave=subprocess
cscript=load-only
```

**`python` is the one that cannot be answered any other way.** `kind=pyblock` and `kind=pyfunc`
need a `--features python` build, and the release workflow deliberately does **not** publish one
— linking against one specific libpython would make it a worse download. So a user who
downloads a release, or who follows a `cargo build --release -p general-simulator-cli` line in a
front end's own setting description, ends up with an engine that silently excludes the two
most-used extensibility blocks, and until this flag existed the only way to find out was to draw
a sheet, press Run and read `PythonSupportNotCompiledIn`.

`--help` cannot answer it: its NOTES section says *"kind=pyblock and kind=pyfunc need a
`--features python` build of this binary"* whatever this binary is, so a front end scraping that
text learns nothing about the binary in front of it.

To get one that can:

```bash
cargo build --release -p general-simulator-cli --features python
```

which needs a discoverable Python with its shared library.

**The three extensibility languages answer three different kinds of question, and the values say
which kind:**

| key | value | what kind of fact it is |
| --- | --- | --- |
| `python` | `yes` / `no` | a property of this **build**. Nothing but a rebuild changes it. |
| `octave` | `subprocess` | a property of the **design**: `octave-ffi` spawns `octave-cli` and never links against Octave, so this binary is always able to *try*. Whether that program is on `PATH` is a question about the machine, which no build can answer. |
| `cscript` | `load-only` | a property of the **contract**: this binary loads a shared library and never invokes a compiler. A caller that wants a `.so` built has to build it. |

Every line is `key=value`, nothing else — no banner, no prose, no blank lines. That is so a
front end never has to regex text a reword would break, and so a new key can be added without
breaking a reader that does not know it. Parse it in four lines:

```bash
python=$(general-simulator --capabilities | sed -n 's/^python=//p')
[ "$python" = yes ] || echo "this engine cannot run a Python block"
```

## `--out-every`: when the timestep and the useful output rate differ

`--out-every N` writes every Nth resolved point and skips the rest. It affects **serialization
only**:

- every step is still taken, so the solution is bit-identical to the same run without the flag;
- `kind=measure` still sees every point, so measurement results are unchanged (decimating a
  measurement's input would change its *answer*, not just its size);
- `--out-every 1`, the default, is byte-for-byte the behaviour from before the flag existed.

Point 0 is always written. After that it is simply every Nth, so the final point appears only if
its index lands on the stride.

It counts *resolved points*, not time, so under adaptive stepping the spacing of the rows follows
the solver's own step decisions rather than a fixed interval of simulated time
(GLODI-Engineering/general-simulator#110 asks whether a time-based `--out-dt` should exist beside
it). Under `--dt` the two are the same thing.

**It cannot be combined with `--format samples`, and the combination is refused.** Both flags
answer "this run is too big to look at". A stride keeps one point per interval and drops the
rest; the samples format keeps the minimum and maximum of every interval. Applied together the
stride removes the peaks before the pyramid can record them, and what comes out is a container
with a complete pyramid over an incomplete run — indistinguishable from a complete file. See
[Runs too large to open](large-runs.md) for which to reach for.

### When a stride is safe

A stride is safe exactly when it is far narrower than the narrowest feature you intend to see.
The ZVS case below is the safe end by three orders of magnitude. Thinning a 20 ms run of a
switching converter by the same factor is the unsafe end: a switching overshoot is one or two
steps wide, so it falls between kept points and leaves no trace. When the feature is comparable
to the step, or you do not know, use `--format samples`.

### Why this is needed

The integration step and the rate you need to *look* at the answer can legitimately differ by
orders of magnitude. The case this was added for: verifying zero-voltage switching requires a
step below the hard discharge time of the switching node, `r_on * C_oss` — 0.4 ps at 1 mΩ and
400 pF. A larger step walks clean over the discharge, and soft and hard switching become
indistinguishable, which is a silent and very convincing failure.

A 150 ns commutation window at that step is 3.75 million points. At ~55 columns that is about
2.5 GB of CSV — for a measurement that needs a few thousand points. The run is affordable to
compute and not to write down:

```bash
general-simulator zvs.cir --mode transient --tfinal 150e-9 --dt 4e-14 --out-every 1000
```

3750 rows, 40 ps apart — still 2500× finer than the ~46 ns transition being resolved.

### What it is not

Not a substitute for a coarser `--dt`, and not adaptive stepping. Adaptive stepping would
lengthen the step exactly across the flat dead band where the discharge is about to happen,
which is the opposite of what a case like the above needs; `--out-every` keeps the guaranteed
uniform step and thins only the record of it.


## `--events`: asking for the event stream instead of finding it

The two event files default to the netlist's own directory, which is right when you run the
binary by hand and wrong for every tool. A front end compiles a schematic in memory and writes
the `.cir` into a temporary directory; both files were then created inside it and deleted with
it, so every event of every run was discarded — and nothing could have read them without
reconstructing the `<deck>.events.*` convention from the outside.

```bash
general-simulator buck.cir --mode transient --tfinal 2e-3 --dt 1e-8 \
  --events /tmp/run-17/events.jsonl --events-text /tmp/run-17/events.txt > /tmp/run-17/wave.csv
```

The two move independently on purpose: a tool reads the JSONL and a person reads the text, and a
caller that redirects one should not be handed the other somewhere it never looks.

A path whose directory does not exist is an error naming the path, and the run does not start.
Losing the diagnostics channel in silence is the failure these flags exist to fix, so it is not
something they will do themselves.

The path given to `--events` is emptied as soon as the run starts, whatever the deck declares, so
running the same deck twice into one path leaves only the second run's records. A run that ends
with nothing to report leaves the file there, empty: an empty stream means "this run said
nothing", never "an earlier run's records".

### `--progress`: how far a long run has got

Under `--format raw` and `--format samples` stdout carries nothing until the run ends. With
`--progress`, the event stream gets a line every half second of wall-clock time, and one more when
the run ends:

```json
{"record":"progress","time":0.25980,"t_final":1.0,"step":25979}
```

`time / t_final` is the fraction of the run done. The final record carries where the run ended,
whether it finished, stopped or failed, and comes before the summary and any diagnostic. Without
the flag nothing changes. It needs a stream to write into, so give it `--events <path>` (or run a
deck that declares rules), and it only applies to `--mode transient`. Either mistake is refused
before the run as `incompatible-flags`.

### A failure goes into the stream too

When a run fails, the stream named by `--events` also receives one `"record": "diagnostic"`
line — the failure as a record a tool can branch on, beside the sentence on stderr:

```json
{"record":"diagnostic","stage":"solve","code":"wave-capture-too-short","severity":"error",
 "where":{"element":"CMD"},"fields":{"covered":1e-6,"source":"capture.csv","t_final":0.001},
 "message":"block `CMD` reads `capture.csv`, which ends at 1 µs, but the run goes to 1 ms. ..."}
```

`code` is the stable part and the one to branch on; `message` is for a person and nothing parses
it. Every code, with what usually causes it, is listed in
[Messages and diagnostic codes](messages.md). The full specification, the vocabulary and recorded examples are the L4 diagnostics contract
in `gsim-core`; this engine's own codes are declared in `docs/contract/solve-codes.json`, and the
developer guide's [note on how this engine implements the output
contract](../../dev-guide/src/output-contract.md) says where each record is written and which
fields it fills.

**The command line's own failures have records too.** A flag the binary does not know, a flag
with no value or a value it does not accept, two flags that cannot apply together, and an input
file it cannot read are written to the `--events` stream as `unknown-flag`, `missing-value`,
`bad-value`, `incompatible-flags` and `unreadable-file`, with the flag, value or path in
`fields`. A card the CLI cannot parse is `parse`, and an output file it cannot write is `io`, the
same codes the engine uses.

**A failure that happened while a step was being solved says which step.** Its record carries a
`when` — `{"time": 5.0e-4, "step": 499}` — and, where the devices' states are known, a
`fields.conducting` and `fields.blocking` naming which switches and diodes were in which state.
The sentence on stderr ends with the same thing in words, after a `--`:

```text
error: Linear: the circuit matrix is singular at column 1: some node or branch is not
determined by the netlist (a floating node, a shorted voltage source, or two inductors in
series with no path to ground) -- at t = 500 us, step 499, DSW1 and DSW2 were conducting
and nothing was blocking
```

So every documented error sentence in this book is the *beginning* of what a transient run
prints for it: the failure first, then where it happened. A failure raised before the first step
— an unreadable netlist, a deck refused on inspection — has no step and says nothing after the
`--`, because there is no instant to report rather than a zero to print. The time is printed to
six significant figures; the record's own `when.time` carries the full value, which is what a
displayer should put its marker at.

Two ways to get one, and no third: pass `--events <path>`, or run a deck that declares a
`kind=rule` card, which opens `<netlist stem>.events.jsonl` anyway and gets the record appended
to it. A failing run that did neither writes no file — a binary that scattered logs beside every
netlist it was pointed at would be a worse neighbour than one that only talks to stderr.

## `--format`: CSV, SPICE rawfile, or samples

`--format csv` (the default, and the only format this crate produced before `--format raw`
existed) prints `t,V(node1),V(node2),...,<block names>` to stdout, one row per resolved point —
see [Reading the output](reading-output.md) for the full column layout.

`--format raw` writes the *same data* — same columns, same values, same row order — as a binary
SPICE **rawfile** instead: the format `ngspice` and the wider SPICE-tooling ecosystem (including
Python readers such as PySpice and `spicelib`) read and write, for interoperability with tooling
that expects it rather than a CSV. Because a binary format has nowhere sensible to go on a
terminal, `--format raw` always writes to a file:

- `--out <path>` names it explicitly, or
- if `--out` is omitted, it defaults to `<netlist stem>.raw` next to the input file (e.g.
  `general-simulator buck.cir --mode transient --format raw` writes `buck.raw`).

`--format samples` writes the same data again, into a `.gsim_samples` container: each signal
stored separately, with a precomputed min/max pyramid over it, so a plot reads a screen's worth
of points rather than the whole run. It follows the same file rule as `--format raw` — `--out
<path>`, or `<netlist stem>.gsim_samples` beside the input. Reach for it when a run is large
enough that opening it is the problem; [Runs too large to open](large-runs.md) has the measured
numbers and says why `--out-every` is not the same thing.

`--out` given alongside `--format csv` is accepted but ignored — CSV output is always to stdout.

See [Reading the output](reading-output.md) for exactly what "same data" means (the variable
set/type mapping, and the `t` → `time` rename SPICE's own convention expects) and
`crates/general-simulator-cli/src/raw_format.rs`'s own module doc comment for the exact byte
layout, verified against the real format spec and cross-validated against two independent Python
readers (`tests/raw-output-python/`).

## `--mode dc` and block-driven gates

Every ideal switch gate in this crate is block-driven (`gate=block ctrl=<sig2phys-voltage-name>`, resolved
by reading the named block's current output each step — see the module doc comment on
`crates/general-simulator-cli/src/main.rs`). A `.op`-style DC operating point (`--mode dc`) has
no notion of a block's time-stepped state at all, so any netlist declaring an ideal switch is rejected
under `--mode dc` with a specific error naming the device, not run with some fixed/default gate
state — use `--mode transient` instead.

## Source material this was adapted from
- `crates/general-simulator-cli/src/main.rs`: `help()`, which the flag tables are generated from, and
  the argument-parsing code.
- `crates/general-simulator-cli/src/raw_format.rs`'s module doc comment (rawfile format detail).

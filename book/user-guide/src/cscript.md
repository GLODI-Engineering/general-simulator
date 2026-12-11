# The CScript escape hatch

`kind=cscript` loads a user-supplied, precompiled native shared library (`.so`/`.dylib`/`.dll`)
and calls into it once per step. It exists for genuinely stateful block behavior that none of
`continuous-blocks`'s own blocks cover — an integrator with a custom nonlinearity, a lookup table
built once at startup from a file, a bit-exact port of an existing embedded control algorithm.
Reach for it only once you've checked the [Component Reference](component-reference.md) and
confirmed nothing there already does what you need; composing `pid`/`statespace`/`tf`/the
waveform-arithmetic blocks is almost always simpler to get right and doesn't require compiling
anything.

**This is the one place in the whole workspace where arbitrary native code loads into the
process.** Calling into a `.so` you (or someone else) compiled is unsafe by construction —
in-process, full host privileges, capable of corrupting memory or crashing the process outright.
This is an accepted, bounded risk of an explicitly opt-in feature (you name your own `.so` in
your own netlist), not something sandboxed away — treat a `kind=cscript lib=` line the same way
you'd treat running any other native binary you didn't audit yourself.

## The C-side contract, summarized

Full detail (including every edge case) lives in `crates/cscript-ffi/src/lib.rs`'s own module
doc comment — this section is the "what do I need to write" summary a netlist author needs, not
the implementation-level contract.

## Include the header; do not retype the prototypes

`gsim_cscript.h` declares the whole contract. Include it:

```c
#include "gsim_cscript.h"
```

**Ask this binary for the header** rather than hunting for a checkout — it carries the text, so
the answer is right however the binary was installed:

```bash
general-simulator --cscript-header > gsim_cscript.h
cc -shared -fPIC -O2 -o libctrl.so ctrl.c shared/law.c -lm
```

That is the whole of it: with the header beside the source there is no `-I` to get wrong. If you
would rather point at a directory, `--capabilities` names one when this binary has one to name —
a release archive ships `include/` beside the binary, and a build from source names the
checkout:

```bash
cc -shared -fPIC -O2 \
   -I "$(general-simulator --capabilities | sed -n 's/^cscript_include=//p')" \
   -o libctrl.so ctrl.c shared/law.c -lm
```

The key is **absent** when there is no such directory, which is deliberate: a `-I` pointing at a
directory that is not there turns the build into a confusing error about a missing header, and
the line above would then pass `-I ""`. A script that cannot find the key should write the
header instead.

This is not a convenience. A hand-typed prototype is one of the very few mistakes in this
contract that a compiler will not catch and a Linux test run cannot see. On x86-64 System V,
integer/pointer arguments and floating-point arguments are assigned from **separate register
files**, so this plausible wrong guess —

```c
/* WRONG: there is no `t` in this ABI, and the order is not this. */
void cscript_output(void *state, double t, double dt, const double *in, int in_len,
                    double *out, int out_len);
```

— still puts `state`, `in`, `in_len` and `out` in the registers the engine filled, and `dt` in
the float register the engine filled. It compiles with no diagnostic from `-Wall -Wextra` and
produces numbers correct to the last digit.

Windows x64 assigns the first four arguments to RCX, RDX, R8, R9 **positionally regardless of
class**. There, the same declaration reads the engine's `in` pointer as `dt`, builds its own
`in` pointer out of the integer `in_len`, and dereferences it in a loop. That is a crash that
takes the solver process with it, or a waveform computed from garbage.

Declaring a function the header publishes and not defining it is fine: everything except
`cscript_start` is optional. The header declares the whole contract so that whichever subset a
block implements, it implements with the right signature.

There is **no `t`** anywhere in this ABI. A block that needs absolute time takes it as an input
signal.

**Required, always:**

```c
void *cscript_start(void);
```

Called once per block instance, returning whatever opaque state pointer your library wants to
keep around (or `NULL`/`0` if you have none — see the example below).

**The plain, single-function contract** (the common case — `xc_count=0`, the default):

```c
void cscript_output(void *state, const double *in, int in_len, double dt,
                     double *out, int out_len);
```

Called once per resolved step (or once per `ts=`/`freq=` sample hit — see below), reading
`in`/`in_len` inputs and writing `out`/`out_len` outputs. `dt` is that step's own resolved size.

**Optional exports:**

- `void cscript_free(void *state);` — called once when the block is torn down. If absent, the
  state pointer is simply leaked — harmless for a short-lived CLI run, but real for anything
  long-running.
- `void *cscript_clone(void *state);` — see "Adaptive step-size control" below. **Not optional**
  if you want to run under adaptive stepping.
- `size_t cscript_state_size(const void *state);`, `void cscript_state_write(const void *state,
  uint8_t *out);`, `void *cscript_state_read(const uint8_t *in, size_t len);` — all three
  together, see "Checkpoint and resume" below. **Not optional** if you want to run under
  `--checkpoint-out`/`--resume`.

## A complete minimal example

`doc-verify/cscript/gain.c` — a fixed ×2 gain, no internal state at all:

```c
void *cscript_start(void) {
    return (void *)0;
}

void cscript_output(void *state, const double *in, int in_len, double dt, double *out, int out_len) {
    (void)state;
    (void)dt;
    if (in_len >= 1 && out_len >= 1) {
        out[0] = in[0] * 2.0;
    }
}
```

Compiled with `cc -shared -fPIC -O0 -o gain.so gain.c` and wired in from `doc-verify/cscript/example.cir`:

```text
SRC kind=const value=3
G1 kind=cscript lib=doc-verify/cscript/gain.so in=SRC
```

Verified end to end: `G1` tracks $2 \times \text{SRC}$ every step — $\text{SRC}=3$ produces
$G_1=6$. Start from this
fixture (or `doc-verify/cscript/gain.c`/`example.cir` directly) rather than writing a `.c` file
from scratch.

## `outputs=` and `ts=`/`freq=`

- `outputs=<name1,name2,...>` — this block's own output names; defaults to a single output
  aliasing the block's own `.name` if omitted. Use this when `cscript_output` fills more than
  one `out[]` slot.
- `ts=<f64>` / `freq=<f64>` (mutually exclusive with each other, and with `ts=variable`) give
  this block its own fixed sample period, independent of the circuit's own resolved step size.
  `cscript_output` only actually runs once accumulated time reaches that period; between hits,
  the block holds its last output (zero-order hold) — the right model for a genuinely discrete
  controller running at a fixed rate (a digital control loop clocked well below the switching
  frequency), as opposed to something meant to behave continuously. Omit both to run
  `cscript_output` every resolved circuit step instead.
- `ts=variable` — the block computes its own schedule by exporting
  `double cscript_next_sample_hit(void *state, ...)`, returning seconds (relative to the call)
  until the block should run again. Exclusive with `freq=`/`to=`, since there's no fixed
  period/offset to combine a self-computed schedule with.

A path containing whitespace must be `"double-quoted"` (`lib="my libs/gain.so"`) — every field is
whitespace-tokenized like any other, and this is the one place a path is likely to contain a
space.

## The optional continuous-state (`xc`) contract

If your block's state is more naturally expressed as ODE state the *solver* should integrate
(rather than something you hand-integrate yourself inside `cscript_output`), set
`xc_count=<usize>` to the number of continuous states, and export a different pair of functions
*instead of* `cscript_output`:

```c
void cscript_derivative(void *state, const double *in, int in_len,
                         const double *xc, int xc_len, double *xc_dot, int xc_dot_len);
void cscript_output_xc(void *state, const double *in, int in_len, double dt,
                        const double *xc, int xc_len, double *out, int out_len);
```

`cscript_derivative` is a pure vector field — called up to four times per step (RK4's own `k1`
through `k4`), and must not mutate `state`/`in`/`xc`. `cscript_output_xc` then produces this
step's actual output from the now-integrated `xc`. `xc_count=0` (the default) is the plain,
single-function contract above, unchanged; a nonzero `xc_count` requires the derivative/output_xc
pair instead. `cscript_start`/`cscript_free`/`cscript_clone` are unaffected either way.

There's also an optional `cscript_update(void *state, const double *in, int in_len, double dt,
double *xc, int xc_len)`, called immediately after `cscript_output`/`cscript_output_xc` on every
step the block actually runs — a dedicated place to advance a *discrete* piece of state (a
counter, a fixed-rate filter's own delay line) separately from the continuous `xc` the solver
integrates, if you'd rather not fold it into `cscript_output` directly.

This is a deep part of the contract — see `cscript_ffi`'s own module doc comment and the dev
guide for the full implementation-level detail (memory-safety obligations across the FFI
boundary, exact call ordering, what happens on a rejected adaptive trial). This chapter only
covers enough to know the `xc` path exists and when to reach for it.

## Adaptive step-size control requires `cscript_clone`

**Call this out prominently, because it's the error you'll actually hit**: adaptive stepping
(the default whenever `--dt` is omitted — see [Fixed vs. adaptive time
stepping](time-stepping.md)) clones every block's state before each trial step and discards the
clone if the trial is rejected. An opaque C state pointer can't be deep-copied without the
library's own help, so a `kind=cscript` block whose library doesn't export `cscript_clone` fails
immediately under adaptive stepping, at the very first step, with:

```text
CScriptRequiresCloneForAdaptiveStep { block_name: "<name>" }
```

(this is the CLI's raw `Debug` formatting of `dae_runtime`'s own error type, not a hand-written
message — searchable verbatim). `doc-verify/cscript/error_adaptive_needs_clone.cir` reproduces
it directly against `gain.c` above, which deliberately exports no `cscript_clone`. The fix is
one of two things: export `cscript_clone` from your library, or run with a fixed `--dt` instead.

## Checkpoint and resume

[Checkpoint and resume](checkpoint-resume.md) writes every block's state to a file and reads it
back later, possibly in another process. Your `void *state` is the one thing the simulator
cannot serialize on its own — only your code knows its layout — so a library opts in by
exporting **all three** of:

```c
#include <stdint.h>
#include <stddef.h>

// How many bytes cscript_state_write() will produce for `state`. `state` is whatever
// cscript_start()/cscript_clone()/cscript_state_read() returned -- NULL for a stateless
// block, in which case return 0.
size_t cscript_state_size(const void *state);

// Serialize `state` into `out`, which has exactly cscript_state_size(state) bytes of room.
// Never called when that size is 0.
void cscript_state_write(const void *state, uint8_t *out);

// The inverse: build a fresh, independently owned state from `len` bytes written by
// cscript_state_write() -- possibly by another process -- and return it. The instance's
// previous state is released through cscript_free() (if you export one) afterwards.
void *cscript_state_read(const uint8_t *in, size_t len);
```

For a plain-old-data struct, each half is a `memcpy`. `doc-verify/cscript/accumulator_checkpoint.c`
is the complete worked example — a running sum with all three functions — and
`doc-verify/cscript/checkpoint_example.cir` runs it split across a checkpoint and asserts the
CSV is byte for byte the uninterrupted run's. Write every value the block needs to continue
*bit-identically*; a struct holding pointers must serialize what they point at, not the
addresses. `xc` needs nothing from you: the solver owns it and saves it itself.

The three are **all-or-nothing**:

- Export **none** of them and nothing changes: the block runs exactly as before without
  `--checkpoint-out`/`--resume`, and a run that asks for a checkpoint is refused at the first
  one with `CheckpointUnsupportedBlock { block: "<name>", kind: "cscript" }` — never written
  partially, no file left behind (`doc-verify/cscript/error_checkpoint_unsupported.cir`).
- Export **some** of them and the library does not load at all, checkpoint or not, so a
  half-adopted contract cannot masquerade as a library that never opted in:

  ```text
  error: CScript(MissingSymbol): C-script library doc-verify/cscript/partial_state.so is missing required symbol `cscript_state_read`: the checkpoint state contract is all-or-nothing: cscript_state_size, cscript_state_write and cscript_state_read must all be exported, or none of them
  ```

  (`doc-verify/cscript/error_partial_state_contract.cir`, against `partial_state.c`, which
  exports only the first two.)

## Declaring how many inputs and outputs the block has

`in_len` and `out_len` are whatever the netlist declared. If the `.c` file was written for a
different number, nothing notices: the block indexes a buffer sized by the netlist against the
size it expected. That is an out-of-bounds read or write — a wrong answer at best, and in
neither case a message naming the block.

A library can close that by saying what it was built for:

```c
/* Optional. Write the counts this block expects and return 0. */
int cscript_arity(int *in_len, int *out_len) {
    *in_len = 2;
    *out_len = 1;
    return 0;
}
```

With it, a netlist that disagrees is refused before the first step:

```console
$ general-simulator circuit.cir --devices blocks.dev --mode transient --tfinal 1e-3 --dt 5e-4
error: CScriptArityMismatch: block `CG`'s C-script library declares 2 input(s) and 1 output(s) through `cscript_arity`, but the netlist wires 3 input(s) and 1 output(s) to it
```

Both counts are in the message, so it says which side to change rather than only that something
is wrong.

### Declining, and declaring one side

Returning non-zero means "no opinion", and is treated exactly as if the symbol were absent. A
negative count means "not declaring this side", so a block that genuinely takes any number of
inputs can still pin its outputs:

```c
int cscript_arity(int *in_len, int *out_len) {
    *in_len = -1;   /* any number of inputs */
    *out_len = 1;
    return 0;
}
```

The symbol is optional. A `.c` file written before it existed keeps working unchanged — this is
something a library opts into, not a new requirement.

## What isn't checked

Input and output *counts* are checked when the library declares them — see above. Everything
else is not: a `.so` missing a required export, or a signature mismatch, surfaces as a
load-time or call-time failure from `cscript_ffi` itself rather than a netlist-parse-time error — there's no way to
validate a shared library's actual exported signatures before trying to call them. Get the
minimal example above working first, then extend it, rather than debugging a hand-written `.c`
file and the netlist wiring simultaneously.

## When the library crashes

A library that reads through a bad pointer, or divides an integer by zero, crashes the whole
process: the run cannot be resumed and no result file is completed. Before the process ends, one
line on stderr names the block, the function that was running, the instant and the step:

```text
error: the C-script block `CTL` (./libseg) crashed with SIGSEGV (an invalid memory access) inside `cscript_output`, at t = 3e-6 s, step 2. The fault is in that library's code; the run cannot continue.
```

The process still ends by the signal, so the shell reports it as before (status 139 for
`SIGSEGV`). The fault is in the library, at the step named: run that deck with the library built
with `-g` under a debugger (`gdb --args general-simulator deck.cir ...`) to find the line. This
line is written on Linux and macOS; on Windows a crash inside a DLL still ends the process with
no message.

## Time inside a C block

`cscript_output` receives `dt` — this step's size in seconds — and **not** the absolute
simulated time. No `cscript` function ever sees `t`; that is deliberate and consistent across
the whole contract (`cscript_next_sample_hit` likewise returns an interval relative to the call,
not an absolute instant).

Two ways to get time, depending on what you need.

**Integrate `dt` yourself.** For anything that only needs elapsed time since the block started,
accumulate it in the block's own state — the same explicit-Euler update every other stateful
block in this project uses:

```c
typedef struct { double t; } State;

void cscript_output(void *state, const double *in, int in_len,
                    double dt, double *out, int out_len) {
    State *s = (State *)state;
    s->t += dt;                 /* elapsed time, maintained by the block */
    out[0] = sin(2.0 * M_PI * 50.0 * s->t);
}
```

Note this is *elapsed* time, which is not the same as simulated time if the block starts late or
is skipped; and under adaptive stepping a rejected trial step is retried from a clone, so a
counter incremented during the rejected attempt is discarded with it — see
[Adaptive step-size control requires `cscript_clone`](#adaptive-step-size-control-requires-cscript_clone).

**Feed `kind=time` in as an input.** For the authoritative simulated time, wire the block that
does see it:

```
T  kind=time
G1 kind=cscript lib=./carrier.so in=T
```

`in[0]` is then simulated `t`, exactly as the solver knows it, with no accumulation and no
drift. This is the better default whenever the block's output is a function of absolute time —
a carrier, a PWM ramp, a scheduled event. `kind=time` is the only block that sees `t` directly
(see [Sources and math operations](sources-and-math.md)).

### A carrier and a PWM comparison, end to end

```c
#include <stdlib.h>

void *cscript_start(void) { return NULL; }      /* stateless: t comes in as an input */

void cscript_output(void *state, const double *in, int in_len,
                    double dt, double *out, int out_len) {
    const double t = in[0], duty = in[1], fs = 100e3;
    double phase = t * fs;
    double carrier = phase - (double)(long)phase;   /* 0..1 sawtooth at fs */
    out[0] = carrier;
    out[1] = (duty > carrier) ? 1.0 : 0.0;          /* the gate */
}
```

```
T    kind=time
D    kind=const value=0.4
PWM1 kind=cscript lib=./pwm.so inputs=T,D outputs=carrier,gate
```

Note `inputs=` — plural — for more than one input; `in=` takes exactly one. They arrive in
`in[0]`, `in[1]`, ... in the order written.

Run at `--dt 1e-6`, that gives a 100 kHz sawtooth and a gate at 40% duty:

```
t,T,D,PWM1,gate
0.000001,0.000001,0.4,0.09999999999999999,1
0.000002,0.000002,0.4,0.19999999999999998,1
0.000003,0.000003,0.4,0.3,1
0.000004,0.000004,0.4,0.39999999999999997,1
0.0000049999999999999996,0.0000049999999999999996,0.4,0.49999999999999994,0
...
0.00001,0.00001,0.4,0,1
```

One thing in that header is worth reading carefully: the columns are `PWM1` and `gate`, not
`carrier` and `gate`. **A block's first output always appears under the block's own name**, and
the names in `outputs=` label the *extra* outputs from `out[1]` onwards — the same convention
[Reading the output](reading-output.md) describes for every multi-output block. So `carrier` is
written, but the column carrying it is `PWM1`. Name the block for its first output if that
matters to your plot scripts.

Drive a switch from it the usual way, through a `sig2phys domain=voltage` — a block output
cannot be wired to a gate directly (see [Gate bindings](gate-bindings.md)).

## How `lib=` is resolved, and the one trap in it

`lib=` is handed to the platform's own dynamic loader (`dlopen`), which brings two behaviours
worth knowing before they cost an afternoon.

**Leave the suffix off and the netlist is portable.** A `lib=` that already ends in `.so`,
`.dylib` or `.dll` is loaded exactly as written — nothing about an existing netlist changes. A
`lib=` with no library suffix is read as a **stem**, and resolves to this platform's own library
names:

| `lib=./ctrl` resolves to | in order |
| --- | --- |
| Linux and other ELF platforms | `./libctrl.so`, then `./ctrl.so` |
| macOS | `./libctrl.dylib`, then `./ctrl.dylib` |
| Windows | `./ctrl.dll`, then `./libctrl.dll` |

Both spellings are tried on each because both are in real use: `libctrl.so` is what a toolchain
writes for `-o libctrl.so`, and `ctrl.so` is what people actually type. Write the stem and the
same netlist loads on a Linux workstation and on a Windows laptop; write `lib=./ctrl.so` and it
loads on one of them, with a failure on the other that says nothing about the *name* being the
problem — so the usual next move is to rebuild a library that was already there under a
different extension.

When no candidate loads, the error lists every path that was tried, because "I looked for these
two and found neither" is a different message from "this one file would not load":

```text
error: CScript(LoadNoCandidate): `lib=./ctrl` carries no library suffix, so it was taken as a
stem and resolved to this platform's own library names; none of them could be loaded:
[./libctrl.so: dlopen failed: ./libctrl.so: cannot open shared object file: No such file or
directory] [./ctrl.so: dlopen failed: ./ctrl.so: cannot open shared object file: No such file
or directory]
```

**A bare filename is never looked for in the current directory.** `dlopen` treats a name with no
path separator as a request to search the *library path* — `LD_LIBRARY_PATH`, the cache,
the system directories — and nothing else. So a library sitting right next to the netlist fails:

```
G1 kind=cscript lib=gain.so in=SRC
```
```
error: CScript(Load): failed to load C-script library gain.so: dlopen failed: gain.so: cannot open shared object file: No such file or directory
```

while the same file with an explicit relative path loads:

```
G1 kind=cscript lib=./gain.so in=SRC
```

**Write `./` or an absolute path, always.**

**A relative path resolves against the process's working directory, not the netlist's
directory.** Running the deck above from a different directory fails the same way, because
`./gain.so` is now a different place:

```
$ cd /tmp && general-simulator /elsewhere/deck.cir
error: CScript(Load): failed to load C-script library ./gain.so: dlopen failed: ./gain.so: cannot open shared object file: No such file or directory
```

So either `cd` to the deck's directory before running, or make `lib=` absolute. (`kind=pyblock`'s
`path=` behaves identically, for the same reason.)

**The error says why.** The loader's own `dlerror()`/`GetLastError` text is carried through
after the colon, and it is the diagnosis: `cannot open shared object file` means the file is not
where the path says, while `undefined symbol: foo` means the file is there and one of *its*
dependencies is not. Those have different fixes, and a user shown only `dlopen failed` would go
and rebuild a library that is already correct. When the path is definitely right and the load
still fails, reach for the loader directly:

```bash
ldd ./gain.so          # unresolved dependencies
nm -D ./gain.so | grep cscript_    # are the required symbols exported, and unmangled?
```

A C++ build that mangled the names fails at the first required symbol, naming it
(`CScript(MissingSymbol)`), rather than at load.

## Publishing a value the circuit does not carry

A block that computes something can also *notice* something. An estimated flux, a computed
temperature, a state machine's state: all of them live inside the block, and until now the only
way to get one out was to declare it as an output and wire it somewhere — which turns an
internal quantity into a circuit-facing signal just so a rule could see it.

`gsim_watch` publishes one directly:

```c
#define GSIM_CSCRIPT_IMPLEMENT_HOST   /* once, in one translation unit */
#include "gsim_cscript.h"

void cscript_output(void *state, const double *in, int in_len, double dt,
                    double *out, int out_len) {
  double flux = estimate_flux(state, in[0]);
  gsim_watch("flux_est", flux);
  out[0] = control_law(flux);
}
```

The value appears under `<block>.<name>` — `G1.flux_est` for a block called `G1` — and an
ordinary rule bounds it like any other quantity:

```text
G1   kind=cscript lib=./libflux inputs=SRC
FLUX kind=rule type=above target=G1.flux_est max=1 severity=error
```

```text
[10.0000 us] ERROR G1.flux_est.FLUX   enter  2.0000  limit 1.0000
```

Nothing is declared in the netlist for the published name, and nothing needs to be: the block
says it at the moment it knows it.

### What to know about it

**It is optional, in both directions.** `gsim_watch` does nothing if the engine never offered a
place to publish to, so the same source builds and runs under an older engine or a test harness
instead of crashing. And a library that never calls it is unaffected — this is an optional
exported symbol like `cscript_update` or `cscript_clone`, so **every library compiled before
this existed loads exactly as it did**, with no recompilation.

**A rejected step publishes nothing.** An adaptive step that is rejected re-runs the whole block
graph at a smaller `dt`, so `cscript_output` is genuinely called for steps that are then thrown
away — and the block cannot tell which it was. The engine keeps published values only for a step
it accepts, which is why the engine owns this call rather than a buffer the block fills.

**A `NaN` is dropped rather than published.** A value that is not a number would travel into a
rule and a waveform as though it were a measurement. The block has the bug; the log should not
repeat it as data.

**It does not become a CSV column.** The waveform's header is fixed before the run from the
names the deck declares, and a published name is not one of them — a block that starts
publishing at `t = 1 ms` cannot grow a column mid-file. Rules, which resolve by name at each
step, see it either way. A declared form that reserves a column is the natural next step.

**Ask the binary what it delivers**, rather than assuming:

```bash
general-simulator --capabilities | grep cscript_report
cscript_report=watch,event
```

## Reporting something, rather than publishing a number

A watched value is a number a rule bounds. Sometimes a block has noticed something that is not
a number at all — a state machine refusing a transition, an estimate crossing a knee, a lookup
falling off the end of its table. `gsim_event` says so:

```c
if (flux > knee) {
  gsim_event(GSIM_ERROR, "flux_saturation", "estimated flux is above the knee");
}
```

```text
[10.0000 us] ERROR G1.flux_saturation said  estimated flux is above the knee
```

It is **not a new kind of thing**. The report goes into the same event log a `kind=rule` card
writes to, with the same severities, so `--fail-on`, `events.jsonl`, the console and the
end-of-run summary all work on it unchanged — and an `error` a block reported fails the run
exactly as an `error` a rule found does, **even in a deck with no rules at all**.

The block's name is the target and nothing is asked of the author: the engine calls one block at
a time, so whatever arrives after a call came from the block that just ran.

### What a report does not carry

A severity, a name and a message. **Not an action.** A block that could say "stop the run" would
be deciding policy for a deck it cannot see, and the same library gets used by different decks —
so what to do about a report is the deck's to say, through an ordinary rule written against the
block.

And no value or limit, because nothing was compared. A report prints as `said`, not as
`at 0.0000 limit 0.0000`, which would be claiming a comparison that never happened.

### Severity

`GSIM_INFO`, `GSIM_WARNING`, `GSIM_ERROR` — the engine's own rule severities, so a report sits
in the same ordering `--fail-on` reads.

### The same rules as watching

A rejected adaptive step reports nothing: the engine holds what a block said until the step it
belongs to is accepted, because the block cannot know which it was. A report with no name is
dropped — a nameless event is not something anyone can act on, and inventing a name would put a
word in the author's mouth. A report with no *message* is kept: the name is what happened, the
message only explains it.

## What the run says about the library it loaded

A `lib=` names a file. Nothing in the netlist says what that file was **compiled from**, or with
which `-D` defines — and a C block is routinely rebuilt per operating point with defines derived
from the same parameters that generated the deck. So a library built last week, on another branch
or at another sweep point is newer than every source, loads cleanly, and the run exits 0 with
somebody else's constants inside the block.

Every run therefore says what it loaded:

```text
--- libraries ---
  ./libgain -> ./libgain.so
      build record:
        {
          "step": "gain",
          "artifact": "libgain.so",
          "defines": ["K_GAIN=3", "FSW=250000"]
        }
```

Three things are in that block and each is there for a reason:

- **what the netlist declared** and **what actually loaded**, because for a bare stem they
  differ: `lib=./gain` is `./libgain.so` here and `gain.dll` elsewhere, and which candidate
  answered is exactly what a reader cannot reconstruct afterwards.
- **the build record beside the artifact**, verbatim. A build that writes
  `<artifact>.gsim-build.json` carrying its resolved defines gets them reproduced here in full,
  so a mismatch can be read off the log rather than guessed at. No record is the ordinary case
  for a hand-compiled library and is stated as `no build record beside the artifact`, not left as
  an absence you have to notice.

A deck that declares a `kind=rule` card also gets a `"record": "library"` line per artifact in
`events.jsonl`, next to its events and its per-rule summaries, which is what an analysis script
reads. A deck with no rules writes no event files at all, so the run log is the surface that
always carries it.

**On its own, the engine does not judge this.** It cannot: a block card's `key=value` is not
`.param`-substituted and the CLI never reads the sheet's `parameter_defaults`, so the engine
knows only half of what it would have to compare — and a false refusal on a correct deck is worse
than the silence it replaced. It writes down what can be known. A front end is free to check
before starting a run (the editor does), and the difference is that this record cannot be
bypassed: a run from the command line leaves the same evidence as a run from an editor.

### Stating the defines in the deck: `expect=`

A deck can state the defines it expects the artifact to have been built with, and then the
engine **does** check them, because both sides of the comparison are now in front of it:

```text
G1 kind=cscript lib=./gain inputs=SRC expect="K_GAIN=3,FSW=250000"
```

`expect=` is a comma-separated list of `NAME=VALUE`. Before the first step, each stated define is
looked up by name among the `defines` of the build record beside the library that loaded
(format `gsim-build-record/1`):

| what is found | what happens |
|---|---|
| every stated define, with the stated value | nothing; the run goes on |
| a stated define with another value, or missing | the run is **refused** (`c-script-build-record-disagrees`), naming each define and both values |
| no build record beside the artifact | the run is **refused**: a deck that states a claim is asking for it to be checked |
| a record this engine cannot read (not JSON, another format, no `defines` list) | a **warning** (`c-script-build-record-unreadable`), nothing is checked, and the run goes on |

The last row is deliberate. A record format this engine does not understand must never turn a
diagnostic into an outage.

Three rules worth knowing:

- **Values are compared as text.** `3` and `3.0` disagree. Both sides are normally written by a
  tool from the same parameter table, so a difference in spelling is a difference in the build.
- **Only the stated names are compared.** A define the record carries that `expect=` does not
  mention is not a disagreement, so a deck can state just the defines it depends on.
- A define built without a value (`-DFOO`) is recorded as `FOO`, and matches `expect="FOO="`.

**The defines are written twice.** The deck states them and the build record carries them. In
the editor's flow both are generated from the same parameter table, so they cannot drift. In a
hand-written deck they are two places one number lives, and that is the point: the check is
what notices when only one of them was changed.

`expect=` is taken off the card before the netlist reaches the circuit builder, the same way
`kind=rule` cards are, so it does not change a checkpoint's deck hash.

A library that loaded is **not a finding**. It carries no severity, so it never reaches
`--fail-on` and never changes an exit code.

**Ask the binary whether it leaves this evidence**, rather than inferring it from a version:

```bash
general-simulator --capabilities | grep cscript_provenance
cscript_provenance=log,events
```

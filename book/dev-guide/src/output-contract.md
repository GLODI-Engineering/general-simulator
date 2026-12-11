# The output contract

A run produces five things: an **identity map**, a **status**, a **waveform**, an **event
stream**, and a **diagnostic** when it fails. This chapter specifies all five, field by field,
and says for each whether this engine produces it today.

It exists because the displayer is not this repository. A schematic editor has to show what a run
found, and it must be able to show a run that `ngspice` produced, or Xyce, or whatever is written
next. That only works if the engine's output is a contract rather than "whatever the CSV parser
happened to accept". Writing it down is also what lets the two sides be built independently: a
front end implements *this*, not `general-simulator`.

The contract is deliberately small. Everything in it is something a displayer cannot work without,
and nothing in it describes how a display should look.

## The five layers

| Layer | Answers | Produced by |
|---|---|---|
| **L0 — Identity** | which drawn object is `Rload`? | the **compiler**, not the engine |
| **L1 — Status** | did the run finish, and is its result usable? | the engine's exit code and stderr |
| **L2 — Waveform** | what were the values over time? | the engine's result file |
| **L3 — Events** | what did the engine *notice*? | the engine's event stream |
| **L4 — Diagnostics** | *why* did it refuse, in terms a tool can branch on? | every producer: the compiler and the engine |

L0 is listed first because the others are useless without it, and because it is the layer most
easily forgotten: each of L1–L4 names things — `Rload`, `V(n_Rload_p2)`, `target: "DSW"`,
`where.element` — and a name is not a document object.

---

## L0 — Identity

**The engine does not know what the user drew.** It receives a netlist, in which every device is a
name. The map from those names back to the schematic belongs to whoever *generated* the netlist,
which for this project is `gsim-core`'s compiler, and it must travel with the run.

This is not a convenience. The compiler's naming function is not injective: a block id is prefixed
with its device letter only when it does not already start with it, so blocks `load` and `Rload`
both compile to the element name `Rload`. A front end cannot recover the map by reimplementing
that function, however faithfully — the information is gone. Two consequences, both now settled:

- the compiler refuses a name claimed twice (`gsim-core` `CompileError::DuplicateName`), and
  `general-mna` refuses a duplicate element name whatever the device letter (0.5.1 — before that,
  only the letters whose name becomes an unknown were checked, so two resistors of one name
  compiled, solved, and produced the right voltages in silence);
- the compiler **emits** the map, as `CompileOutput.provenance`, through both of its bindings.

### Shape

```json
{
  "elements": [
    {"element": "Rload",    "blocks": ["load"],      "role": "element"},
    {"element": "DSW",      "blocks": ["SW"],        "role": "element_and_block"},
    {"element": "FT1_pri",  "blocks": ["T1"],        "role": "part", "suffix": "pri"},
    {"element": "X2.Rin",   "blocks": ["X2", "in"],  "role": "element", "def": "LEAF"}
  ],
  "nets": [
    {"net": "n_Rbot_p1", "ports": [{"blocks": ["Rload"], "port": "p2"},
                                   {"blocks": ["Rbot"],  "port": "p1"}]}
  ]
}
```

| Field | Meaning |
|---|---|
| `element` | the name as the **flattened** deck spells it, which is what L2 and L3 carry: `X1.Rin`, not the body-local `Rin` |
| `blocks` | block ids from the top sheet inward; the last is the block that produced the card, the ones before it are the instances it sits inside |
| `role` | `element`, `block`, `element_and_block`, `part`, `instance` — what kind of card claimed the name |
| `suffix` | on a `part` only: which half of a composite (a transformer's `pri`/`sec`) |
| `def` | the `.SUBCKT` whose body it came from, absent at the top level |
| `nets[].ports` | every drawn port on that node, including a ground symbol's and a subsheet connector's |

### Rules

1. A name appears **at most once** in `elements`. A displayer may index by it.
2. `blocks` is never empty, and every id in it exists in the document the run came from.
3. Matching is **case-insensitive**: `general-mna` upper-cases element names internally, so a
   displayer comparing an event's `target` with an `element` must do the same.
4. An engine that is handed a netlist written by hand has no L0 at all. That is a legitimate run;
   a displayer must then show names and not pretend to know components.

**Status today:** produced by `gsim-core` ≥ the provenance change, through `gsim_py.compile` and
the wasm `compile`. **Not yet threaded** into the result document — see
[What does not exist yet](#what-does-not-exist-yet).

---

## L1 — Status

An exit code, and stderr for the human-readable part.

| Code | Meaning | Is there a result? |
|---|---|---|
| `0` | finished; nothing to report, or warnings only | yes |
| `1` | the run failed — bad arguments, an unreadable netlist, a solver error | no |
| `2` | finished, and a rule of severity `error` or `fatal` fired | **yes** |
| `3` | a rule ended the run early, cleanly: the current step finished, every file was flushed | **yes, up to the stop** |
| `4` | the solved state, or the circuit matrix it is solved from, went non-finite and the run was abandoned | no |

The three distinctions that matter to a consumer:

- **2 and 3 are not failures.** They are completed runs whose results are exactly what the user
  needs to see, because something was found in them. A consumer that treats a non-zero code as a
  crash throws away the run that matters most.
- **3 is not 4.** A rule stopping a run is the deck behaving as written; a non-finite state is a
  run with no result at all. Reporting them the same way tells the user nothing.
- **1 keeps its old meaning.** It has always meant "this run failed" to every script and to the
  GUI's own solver discovery, so warnings did not take it.

### Rules

1. A displayer must classify on the code, not on the presence of output.
2. For `2` and `3` it must show the waveform **and** the events, with the run marked as having
   found something, not as broken.
3. For `3` it must say the run was stopped and by which rule — the event stream names it.
4. stderr is for a person. A displayer may show it verbatim; it must not parse it.

**Status today:** all five codes are implemented in the CLI (`mod exit`).

L1 says *whether*; [L4](#l4--diagnostics) says *why*, with a code a consumer can branch on. The
two are halves of one contract and a consumer reads both: a non-zero exit with no diagnostic
record is still a complete answer (it means the run failed and the producer declared no code for
this failure), and a diagnostic of severity `warning` beside exit code `3` is a run whose results
are there to be read.

---

## L2 — Waveform

One named signal per column, all sharing one sweep axis.

| Field | Meaning | Required |
|---|---|---|
| `name` | the signal's name: `V(<node>)`, `I(<branch>)`, or a block's own output name | yes |
| `samples` | one value per point of the sweep axis, in axis order | yes |
| `unit` | the SI unit `samples` are in (`V`, `A`, `W`, `s`, ``) | yes |
| `quantity` | what kind of thing it is (`voltage`, `current`, `signal`) | no |
| `block` / `port` | the document object, resolved through L0 | no |

and one axis: `name` (`t`), `unit` (`s`), `samples`.

### Rules

1. **Values are exact.** CSV renders each `f64` with its own `Display`, which is the shortest
   decimal that round-trips, so a reader gets the solver's bits back. A displayer may narrow for
   rendering; it must not narrow before computing anything.
2. **Decimation is a count, not a resample.** `--out-every N` emits every Nth resolved point.
   Points are dropped, never averaged or interpolated, so a decimated waveform is a subset of the
   full one and a peak may be missing from it. A displayer that measures must say which it
   measured.
3. **Row order is axis order**, and the axis is monotonic.
4. A name is unique within one run.
5. The first column is the axis (`t` in CSV, `time` in a rawfile — SPICE's own name for it).

### Rules for the identity link

A signal's `block`/`port` is **derived**, never guessed:

- `V(<net>)` resolves through `nets` to every port on that node.
- `I(<element>)` and a block output resolve through `elements` to one block path.
- Anything that resolves to nothing stays a bare name. A placeholder is worse than a blank: it
  looks like an answer.

**Status today:** CSV (default), SPICE rawfile (`--format raw`) and the `.gsim_samples`
container (`--format samples`) all carry name and samples, built from the same in-memory data,
directly comparable row for row.

`unit` and `quantity` are now filled by the container writer, from the convention in the user
guide's [What a signal is, beside its name](../../user-guide/src/signal-metadata.md): a closed
four-entry `quantity` vocabulary, an empty `unit` meaning *not known* rather than dimensionless,
and no classification taken from how a name is spelled. CSV deliberately carries neither, because
a second header line is data to every plain CSV reader; the rawfile carries its own type field,
derived from the same classification, with `signal` flattened onto `voltage` because the format
has no other type. No writer fills `block`/`port`. The GUI's `.gsim_sim_result` v2 document has
all four fields (`signals[].unit`, `.quantity`, `.block`, `.port`) and is where they belong.

**A file source's covered span.** The container's footer also carries `sources`: one
`{"block": ..., "covered": [t_start, t_end]}` per `kind=filewave` block, in declaration order,
giving the span its capture covers after `tshift`, in seconds
([#233](https://github.com/GLODI-Engineering/general-simulator/issues/233)). Past `t_end` the
source is driven by its `after=` rule, which the solver needs and no instrument measured. The
key is always written, as `[]` for a run with no file source, so a reader never infers "the
capture covers the whole run" from a missing entry. A footer from before the field existed reads
as `[]`. CSV and the rawfile have nowhere to put it.

---

## L3 — Events

What the engine noticed, as a stream. One record shape feeds the JSONL log, the console line, the
summary table and (eventually) the viewer's markers, so those four can never disagree about what
happened.

### The event record

```json
{"record": "event", "time": 4.9992e-4, "step": 4999, "step_time": 5.0e-4, "rule": "deadtime",
 "target": "lega",
 "kind": "instant", "severity": "warning", "action": "console", "value": 0.0, "limit": 1.0e-7,
 "unit": "s", "detail": "lega_high, lega_low"}
```

| Field | Meaning | Required |
|---|---|---|
| `time` | simulation time, **interpolated** to where the quantity crossed the limit inside the step | yes |
| `step` | the solver step the crossing was noticed in, numbered from the start of the original run (see [Step numbering](#step-numbering)) | yes |
| `step_time` | the solver's own time at the end of that step, before interpolation | yes |
| `rule` | the rule's name, as the deck spells it | yes |
| `target` | the component, switch or signal watched — an **L0 name** | yes |
| `record` | `event` — what shape this line is, so a reader never discriminates on a missing field | yes |
| `kind` | `enter`, `leave`, `instant`, `report` | yes |
| `severity` | `info`, `warning`, `error`, `fatal` | yes |
| `action` | what was actually **done**, which is not always what the rule asked for | yes |
| `value`, `limit` | what the rule compared | yes |
| `unit` | the unit `value` and `limit` are in | no (empty = dimensionless) |
| `duration`, `peak`, `peak_time` | the interval that just ended — on a `leave` only | no |
| `truncated` | set when the run ended with the condition still true, so `duration` is a lower bound | no |
| `detail` | which components are responsible, when the rule spans several | no |

### Rules

1. **`time` is not `step_time`.** The interpolated time is the answer; the step time is there so a
   reader can tell a crossing placed inside a step from one that landed on a boundary, and so the
   record can be lined up against a waveform whose rows sit on those boundaries. A displayer
   puts the marker at `time` and seeks to `step`.
2. **A violation is two records**, `enter` then `leave`, and the second carries the measurement.
   An `enter` has no duration because it is not known yet; that is the honest encoding, which is
   why a leave is a separate record rather than a mutation.
3. **`severity` and `action` are independent.** The same over-current is a `warning` someone reads
   afterwards and a `fatal` that stops a regression run; the rule should not have to be rewritten
   between the two. A displayer colours on `severity` and explains on `action`.
4. **`action` is what happened.** A `pause` in a batch run is recorded as the `console` it became.
   A displayer must not infer the configured action from the record.
5. `unit` travels on the record, not with whoever prints it: one rule can report in two units — a
   leg rule's violation is a count of switches and its dead-time finding is a time. Printing the
   second in the first's unit produced `0.0000 conducting`, which is how the field came to exist.
6. **Every rule reports, including the quiet ones.** A rule that saw nothing, a rule whose
   quantity was missing from the sample, and a rule whose findings a budget suppressed are three
   different states and none of them is "passed".

### The per-rule summary

One record per rule at the end of the run, tagged `"record": "summary"`: `entries`, `filtered` (excursions a hold time
discarded), `suppressed` (records a `max_events` budget kept out of the log), `total_time`,
`worst_value`, `worst_time`, `missing_samples`, `instants`, `shortest_deadtime`.

`missing_samples` above zero means the rule was partly or wholly **blind**, which a displayer must
not render as a pass. `filtered` above zero means the hold time is hiding something.

Every count in a summary covers **this invocation only**: after `--resume` it counts the steps and
findings of the resumed part, not of the run before the checkpoint. The console says so where it
prints a count of steps (`NOT EVALUATED (N step(s) of this invocation had no such quantity)`).

### The loaded-library record

One record per shared library the run loaded, tagged `"record": "library"`:

```json
{"record": "library", "declared": "./gain", "resolved": "/w/libgain.so",
 "build_record": "{\"artifact\":\"libgain.so\",\"defines\":[\"K_GAIN=3\"]}"}
```

| Field | Meaning | Required |
|---|---|---|
| `record` | `library` | yes |
| `declared` | the `lib=` as the netlist wrote it | yes |
| `resolved` | the candidate that actually loaded — not the same thing for a bare stem | yes |
| `build_record` | the `<artifact>.gsim-build.json` found beside it, **verbatim text** | no (absent = none was there) |

1. **It is not an event**, which is why it is a third shape rather than a `kind`. An event has a
   time, a severity and an action; a library that loaded has none of the three, and writing
   `time 0.0` with a severity nobody chose would be a claim the engine cannot make. It therefore
   never reaches `--fail-on` and never changes an exit code.
2. **The engine reports; it does not judge.** Whether the artifact and the netlist agree is not
   a question it can answer — it knows only half the netlist's own parameters — and a false
   refusal on a correct deck would be worse than the silence it replaced. What this buys is that
   a mismatch leaves a trace for every caller at once, including one that performed no check.
3. **`build_record` is text, not an object.** It is reproduced exactly as it was found, parsed by
   nobody, because a record this engine could not parse is still evidence worth putting in front
   of a human — and refusing a run over a malformed diagnostic would turn a diagnostic into an
   outage.
4. **One record per artifact, not per block.** Two blocks sharing a library produce one line: the
   question is about the file.
5. A run that loaded nothing writes no such record, and its log is unchanged.

**Status today:** written to `<netlist stem>.events.jsonl` (one JSON object per line) and
`<netlist stem>.events.txt` — or wherever `--events <path>` / `--events-text <path>` ask for them,
independently — plus the console for anything whose action earns it. All three shapes are tagged:
every line carries `record`, `"event"`, `"summary"` or `"library"`, as its first field. The
library block is also written to the run log unconditionally, because a deck with no `kind=rule`
card has no event files at all and the run log is the one surface every caller has.

A failed run appends a fourth shape to the same stream, `"record": "diagnostic"` — and so does a
completed run the engine has a warning about, such as a block sampled faster than the step — see
[L4](#l4--diagnostics). It is tagged like the other three precisely so that a reader of the stream
never has to discriminate on a missing field.

### The progress record

A run started with `--progress` also writes a fifth shape, `"record": "progress"`, every 0.5 s
of wall-clock time and once more when the run ends, whether it finished, stopped or failed
([#114](https://github.com/GLODI-Engineering/general-simulator/issues/114)):

```json
{"record":"progress","time":0.25980,"t_final":1.0,"step":25979}
```

`time` is the simulated time the run has reached, `t_final` is `--tfinal`, and `step` is the
number of the last accepted step, absolute as every step number in the stream is
([Step numbering](#step-numbering)). `time` and `step` are the keys a diagnostic's `when` uses.
A caller divides `time` by `t_final` for a progress bar. A record is not a finding: it reaches no
rule, no summary and no exit code.

1. **Opt-in.** Without the flag nothing is written and nothing is timed, so a run's output is
   what it was before.
2. **Wall-clock spacing, not step spacing**, so a stiff run with slow steps is not silent and a
   fast run is not chatty. The next record is due 0.5 s after the last one was written, so a run
   held in one long step owes one record afterwards, not a burst.
3. **Into the run's stream.** That is the stream `--events` names, or the
   `<netlist stem>.events.jsonl` a deck with a `kind=rule` card opens. With neither, the flag is
   refused before the run as `incompatible-flags`, and so is `--mode dc`, which has no simulated
   time. A record is flushed as it is written, so a reader tailing the file sees it at once.
4. **The final record comes before** the run's summary, its warnings and a failure's own
   record, so a reader learns where the run ended before why.
5. **Best effort.** A record that cannot be written is dropped, as a diagnostic's is (rule 5):
   losing one must not end a run that would otherwise finish.

---

## L4 — Diagnostics

Why a run refused, as a record rather than a sentence.

**The specification is not in this repository.** It is
[`docs/contract/l4-diagnostics.md`](https://github.com/GLODI-Engineering/gsim-core/blob/main/docs/contract/l4-diagnostics.md)
in `gsim-core`, with the vocabulary in `docs/contract/codes.json` and recorded examples in
`docs/contract/fixtures/`, because the layer spans producers: the compiler refuses a drawing and
the engine refuses a netlist, and a consumer has to read one shape for both. What follows is this
engine's half and the things only this engine can say.

### Why it exists

L1 is an exit code and L3 is what the engine noticed about the *circuit*. Neither carries a
failure a tool can act on, so every consumer invented one. `gsim-tools` carried seven regular
expressions over stderr, and for the solver class it matched
`^(?P<variant>[A-Z][A-Za-z0-9]*)\s*[{(]` — which is to say it scraped **Rust's `Debug`
formatting** to recover a `DaeError` variant name. This binary did the same thing to its own
error type, in `main.rs`, with a hand-written character scan.

So the spelling of this repository's enum variants was a public API that nobody had declared.
Rewording a message to be kinder broke a classifier in another repository and nothing went red.

### The record

```json
{"record": "diagnostic", "stage": "solve", "code": "sig2phys-used-as-circuit-node",
 "severity": "error", "where": {"net": "vdrv", "element": "V1"},
 "fields": {"block": "VDRV"}, "message": "element 'V1' wires node 'vdrv', but ..."}
```

`record`, `stage`, `code`, `severity` and `message` are always present; `where`, `when`, `fields`
and `hint` are present when the producer has something to put in them. The fields and the five
rules are specified in `gsim-core`'s document, not restated here — a contract restated in two
places is a contract with two versions.

### This engine's half of rule 2

Rule 2 splits `where` in two: a producer that knows document terms fills `blocks` and `port`, one
that knows only netlist terms fills `element`, `net` and `netlist_line`.

**This engine fills only the netlist half, and will never fill the other.** It is handed a netlist
in which every device is a name; which drawn object that name came from is L0, and L0 belongs to
whoever generated the netlist. A consumer lifts `element` and `net` into document terms through
the identity map — which is the division that lets an engine knowing nothing about schematics
still produce a valid diagnostic.

### One registry, and the codes file is generated from it

`code` is the API (rule 1), and this repository owns the spelling of every code it raises, the
engine's and the command line's alike. Each is defined once, in `REGISTRY` in
`crates/dae-runtime/src/diagnostic.rs`, beside its stage, its severity and a one-sentence summary
([#195](https://github.com/GLODI-Engineering/general-simulator/issues/195)). A raise site writes
only the code, the place and the fields; the stage and severity come from the registry, so
neither can be given two values in two places.

[`docs/contract/solve-codes.json`](https://github.com/GLODI-Engineering/general-simulator/blob/main/docs/contract/solve-codes.json)
is generated from the registry with `cargo run -p dae-runtime --example write-codes-json` and is
never edited by hand. A unit test and a CI step fail when the committed file differs. The file
keeps its `stages` map, a sorted list of codes per stage, and adds a `codes` map giving each
code's stage, severity and summary, so a consumer needs no English of its own.

`scripts/check-diagnostic-codes.sh` covers the other edge, between the registry and the code
that raises it, and fails in either direction: a mapping that raises a code the registry does
not define, and a code the registry defines that nothing raises. Each mapping is one exhaustive
`match` with no `_` arm, so a new variant with no code is a **compile error** rather than a
diagnostic reading `unknown`.

Of the forty-eight codes, forty are `solve`. `parse` is a netlist or card that could not be read,
since a netlist that never reached the solver did not fail to solve. `io` holds `io`,
`checkpoint-io` and `unreadable-file`. `usage` holds the command line's own four:
`unknown-flag`, `missing-value`, `bad-value` and `incompatible-flags`.

### The command line's own failures

Before #195 a bad flag or an unreadable file left as a sentence on stderr and nothing else. Each
is now a `UsageError`, whose variants are the classes a consumer branches on rather than one per
call site:

| Code | Stage | Raised when | `fields` |
|---|---|---|---|
| `unknown-flag` | `usage` | an argument is not a flag the binary knows, or a flag comes before the netlist path | `flag` |
| `missing-value` | `usage` | a flag is given without its value, or there is no netlist path (`flag` is `<netlist>`) | `flag` |
| `bad-value` | `usage` | a flag's value is not one it accepts: not a number, `--out-every 0`, an unknown `--format`, `--mode dc` on a deck with ideal switches | `flag`, `value` |
| `incompatible-flags` | `usage` | flags that cannot apply together: `--dt` with the adaptive-step flags, `--out-every` with `--format samples`, a checkpoint outside `--mode transient` | `flags` |
| `unreadable-file` | `io` | the netlist or the `--devices` file cannot be read | `path` |
| `parse` | `parse` | a `kind=rule`, `kind=port`, `kind=measure` or device card the CLI parses itself, or a netlist `general-mna` refused | `what` |
| `io` | `io` | an output file (CSV, raw, samples, measurement log, event log) cannot be created or written | `path` |

The last two reuse engine codes rather than spell the same failure twice. Each variant's code and
its sentence are written together, in one exhaustive `match`, and that sentence is both the
stderr line and the record's `message`. `Failure` in the CLI has no `From<String>`, so an error
site with no code does not compile.

The CLI looks for `--events <path>` before it reads any other flag, so a failure in the flags
themselves still reaches the stream the caller named.

### Where a record goes

To the JSONL event stream, as a fourth shape beside `event`, `summary` and `library` — so one
reader covers both what a run found and how it failed. Two cases, and no third:

- `--events <path>` was given. Every tool is in this case, and for a reason: the GUI and
  `omni-schematics` each compile a document into a temporary directory, which is exactly how the
  `<stem>` convention came to discard every event of every run. The path is emptied when the run
  starts, rule card or not, so a reader never sees an earlier run's records as this run's.
- the run opened `<netlist stem>.events.jsonl` itself, because the deck declared a `kind=rule`
  card. The record joins the events already in it.

A run that asked for neither writes no file. Dropping one beside every netlist the binary was
ever pointed at is a side effect nobody asked for.

A record is appended once the run is over — after the rules reporter's last line, or just before
a failure's own record — never while the reporter still holds the file, so a record can never be
written under a buffer that has yet to be flushed.

### Rules this engine holds to

1. **stderr and the record say the same sentence.** For an engine failure it is `DaeError`'s own
   `Display`, verbatim; for the command line's own failures it is `UsageError`'s. Either way it
   is also the record's `message`, and nothing parses it.
2. **A diagnostic never fails the run that produced it** (rule 5). Every error from opening or
   writing the stream is swallowed: the process is already exiting non-zero with its sentence on
   stderr, and turning "the diagnostic could not be written" into a second, louder failure would
   make the report more dangerous than the thing it reports.
3. **Absence means this producer does not know** (rule 3). `when` is populated for every failure
   raised while a step was being solved, and omitted — not zeroed — for one raised outside any
   step: a netlist that would not parse, a build that never ran a step, a single operating
   point. Within a populated `when`, each field is still decided on its own: a block that threw
   before this step's gates were resolved reports the step and the instant and no switch
   configuration at all, because the configuration is what it failed to compute.

**Status today:** produced by the CLI for every `DaeError`, for the one warning that is not a
failure, [below](#a-block-sampled-faster-than-the-step-is-a-warning-not-a-failure), and for a
[non-finite block output](#a-non-finite-block-output-is-its-own-code), and for the two
[requests a block cannot honour](#a-request-a-block-cannot-honour-is-a-warning-once), for
[general-mna's build warnings](#what-the-circuit-build-did-not-apply-is-a-warning), and for
every failure the command line raises itself, as
[above](#the-command-lines-own-failures).

### A solve-stage failure says which step, which instant and which switches

This was the contract's own largest gap, and
[#187](https://github.com/GLODI-Engineering/general-simulator/issues/187) closed it. A singular
matrix knew a pivot column and a Lemke `RayTermination` knew nothing at all, so the failure that
matters most — a converter that stops solving at one switching instant — had no instant to put a
marker on and no way to say which switch configuration failed.

Three things changed, and none of them is a new `code`:

1. **`LcpError` carries its path.** `pivots`, counting the `z0` drive-in, and for a ray
   termination `configuration_changed`: whether any device had already left the all-blocking
   configuration Lemke starts from. The first distinguishes a long search from an immediate
   refusal; the second distinguishes a complaint about the deck from a complaint about an
   instant.
2. **Every failure raised while a step was being solved carries the step.** `DaeError::at_step`
   attaches the step index, the solver time of the attempt that failed — for an adaptive run
   that is the trial, not the end of the last accepted step — and the switch configuration.
   `fold_and_solve` applies it once, around the whole fold, so a failure from a code path added
   later is located without anybody remembering to locate it.
3. **The configuration is reported as two lists and a provenance.** `fields.conducting` and
   `fields.blocking` name every device whose state is known, and `fields.gated_on` names the
   subset whose conduction is this step's own gate command rather than a segment the previous
   accepted step resolved. The distinction is the honest one: at the moment of failure this
   step's segments do not exist, because resolving them is what failed.

So the record for the issue's own example reads:

```json
{"record":"diagnostic","stage":"solve","code":"linear","severity":"error",
 "when":{"time":5.0e-4,"step":499},
 "fields":{"pivot_column":1,"conducting":["DSW1","DSW2"],"blocking":[],
           "gated_on":["DSW1","DSW2"]},
 "message":"the circuit matrix is singular at column 1: ... -- at t = 5.000000e-4 s, step 499, DSW1 and DSW2 were conducting and nothing was blocking"}
```

and a displayer has an instant to mark. `code` is unchanged, `where` is unchanged, and a
consumer that never reads `when` is unaffected — which is why this was an optional-field
addition rather than a `schema_version` bump.

That example was built with $R_{on} = 0$. Since
[#220](https://github.com/GLODI-Engineering/general-simulator/issues/220) the same deck fails
earlier, as [`non-finite-matrix`](#a-non-finite-matrix-entry-is-its-own-code); the record above
is what a short with a tiny but finite on-resistance gives, and the location fields are the same
for either code.

### A non-finite state is a located failure, not a result

[#199](https://github.com/GLODI-Engineering/general-simulator/issues/199). The linear solve does
not refuse every matrix it cannot honestly solve. A zero-ohm branch is stamped as the
conductance $1/R = +\infty$, two of them in series make the elimination compute
$\infty - \infty = \text{NaN}$, and a `NaN` pivot passes a magnitude test because every
comparison against `NaN` is false. The fold used to finish and return a state of `NaN`, and the
run wrote it out as its waveform — while the *parallel* form of the same mistake was refused as
a singular matrix. Which of the two a user got was decided by their topology, not by their
mistake (GOTCHA-007).

The fold now checks the state it solved for before returning it, and a non-finite unknown is
`DaeError::NonFiniteState`, code `non-finite-state`. It is raised inside the fold, so the
step, the instant and the switch configuration come from `at_step` exactly as above, and
`fields.unknowns` names the unknowns that went non-finite by the deck's own names:

```json
{"record":"diagnostic","stage":"solve","code":"non-finite-state","severity":"error",
 "when":{"time":5.0e-4,"step":499},
 "fields":{"unknowns":["V(a)","V(m)","I(V1)"],"conducting":["DSW1","DSW2"],
           "blocking":[],"gated_on":["DSW1","DSW2"]},
 "message":"the solved state is not finite: V(a), V(m) and I(V1) were NaN or infinite -- ..."}
```

The values are deliberately not in `fields`: a `NaN` is not a JSON number, and which of `NaN` or
infinity it was says nothing a reader can act on that the names do not. The CLI exits `4` for
it, the code a run abandoned for a non-finite value already had, and writes no row for the step
that went non-finite. Its own per-row check stays, and is now what catches a non-finite **block
output**, which is not part of the solved state.

Since [#220](https://github.com/GLODI-Engineering/general-simulator/issues/220) the zero-ohm
decks above no longer reach this check: the factorisation refuses their infinite entry first,
as [`non-finite-matrix`](#a-non-finite-matrix-entry-is-its-own-code). The check stays as the
backstop for a matrix the factorisation *accepted* whose solve still overflowed — a
$10^{308}\,\text{A}$ source into $10^{10}\,\Omega$ gives $V = 10^{318}$, past the largest
`f64` — so its sentence now names an overflow as the usual cause.

The check is one pass of `order` comparisons per fold. Measured with `--features probe_phases`
inside the changed region, on `benches/three_leg_bridge.cir` (order 12, six devices, $2 \times
10^{5}$ steps): `finite` $\approx 5\,\text{ms}$ beside an unchanged `x0` — one triangular
solve of the same order — of $40\,\text{ms}$, in a fold of $1.9\,\text{s}$. The probe's own
two timer reads are most of that $5\,\text{ms}$.

Two limits, stated rather than implied. A device in no known state is **omitted**: the first
step of a run has no previous segments to read, and a gate edge rebuilds the device set, so
there are failures whose `conducting` list is shorter than the deck. And a failure raised
outside any step carries no `when` at all — an operating point is not step zero of anything.

### A non-finite matrix entry is its own code

[#220](https://github.com/GLODI-Engineering/general-simulator/issues/220), the consumer half of
[general-mna#110](https://github.com/GLODI-Engineering/general-mna/issues/110). `general-mna`'s
pivot search used to rank a `NaN` or infinite candidate like any other — and since
`f64::total_cmp` orders `NaN` above infinity, it chose it. It now refuses one, as
`FactorError::NonFinite { column, row }`, before the elimination can turn an infinity into a
`NaN` or into exact zeros. This engine reports that refusal as `DaeError::NonFiniteMatrix`, code
`non-finite-matrix`, raised inside the fold and so located exactly as above:

```json
{"record":"diagnostic","stage":"solve","code":"non-finite-matrix","severity":"error",
 "when":{"time":5.0e-4,"step":4999},
 "fields":{"column":0,"row":0,"unknown":"V(a)","conducting":["DSW1","DSW2"],
           "blocking":[],"gated_on":["DSW1","DSW2"]},
 "message":"the circuit matrix holds a non-finite entry (NaN or infinity) at column 0, the unknown `V(a)`: an infinite conductance reached it, usually a conducting zero-valued resistance (an ideal switch with `r_on = 0`, or a zero-ohm resistor); give it a small finite value instead -- at t = 5.000000e-4 s, step 4999, DSW1 and DSW2 were conducting and nothing was blocking"}
```

Its own code rather than `linear`, because the matrix is not singular and `linear`'s sentence
sends the reader looking for a floating node or a shorted source; and rather than
`non-finite-state`, because no state was solved. `fields.column` is the same coordinate as
`linear`'s `pivot_column`, the index of an unknown — partial pivoting swaps rows, never columns
— and `fields.unknown` is that unknown's name in the deck. `fields.row` is the working matrix's
row after earlier swaps, kept for whoever debugs the factorisation rather than for a reader of
the deck.

Both forms of GOTCHA-007 now fail with this one code: two zero-ohm switches in series, which used
to reach `non-finite-state`, and two in parallel, which used to be `linear`. The infinity is a
pivot candidate in both. The CLI exits `4`, the code the series deck already had.

### A non-finite block output is its own code

[#210](https://github.com/GLODI-Engineering/general-simulator/issues/210). A block output is not
part of the solved state, so the fold's check above never sees it: `sqrt` of a negative, `inv` of
zero and `ln` of zero all produce one, and none of them refuses. The CLI's per-row finite check
does see it and abandons the run with exit `4`, but until #210 it said so only on stderr and, with
a `kind=rule` card, as a FATAL `"record": "event"` from the rules reporter. A deck without a rule
card left the stream empty, so a reader saw a failed run with no reason, and the two kinds of deck
wrote different shapes for one failure.

Both now write the same L4 record, the shape this contract defines for a failure. A deck with a
rule card keeps its FATAL event as well, because that is a rule-stream finding and removing it
would change what an existing reader of the event shape sees:

```json
{"record":"diagnostic","stage":"solve","code":"non-finite-block-output","severity":"error",
 "where":{"element":"BAD"},"when":{"time":5.000000000000056e-4,"step":499},
 "fields":{"output":"BAD"},
 "message":"abandoned at step 499 (t = 5.000000000000056e-4 s): 'BAD' is not a finite number. Nothing in the waveform after this point means anything."}
```

Its own code rather than `non-finite-state`, because that code's `fields.unknowns` names solved
unknowns and its fix is in the circuit, while this one names a block whose arithmetic made the
value and its fix is in that block's input. `where.element` is the block as the deck declares it;
`fields.output` is the column, which differs for a secondary output or for one element of a
vector, `NAME[i]`. The value is absent for the reason given above: a `NaN` is not a JSON number.
`message` is the sentence stderr ends the run with, verbatim.

### A request a block cannot honour is a warning, once

[#63](https://github.com/GLODI-Engineering/general-simulator/issues/63). `kind=pwm` and
`kind=pspwm` clamp a duty outside $[0, 1]$; `kind=table` holds its nearest endpoint's `y` for a
read outside its first and last `x`. Both clamps are documented and unchanged. What changed is
that the first time each block is asked for such a value, the CLI writes one `warning:` line and
one L4 record, codes `duty-out-of-range` and `table-input-out-of-range`:

```json
{"record":"diagnostic","stage":"solve","code":"duty-out-of-range","severity":"warning",
 "where":{"element":"PWM1"},"when":{"time":1e-5,"step":0},
 "fields":{"bound":1.0,"duty":1.4},"message":"block 'PWM1' was asked for a duty of 1.4 ..."}
```

`fields.bound` is the end of the range the value went past, which for a duty is also the duty
the block used. A vector table input adds `fields.index`, the first element that went out. The
step is numbered like `sample-period-below-step`'s, continuing a resumed checkpoint's numbering.

**Detected in the CLI, not the runtime.** `sample-period-below-step` reaches the CLI as a
`BlockReport`, which carries a sentence and no numbers; the CLI rebuilds $t_s$ and $\Delta t$
from the deck and the step. A duty cannot be rebuilt from the deck, and carrying it would mean a
new field on a public struct. It does not need carrying: a block input is always another block's
output, so the CLI reads it from the accepted step's own output map (a `prev:` input from the
previous accepted step's, which it keeps for the few signals it watches). The value checked is
the value the block used.

**Cost.** Per accepted step, one output-map lookup and two comparisons per watched block not yet
reported; a block leaves the watch when it is reported, and a deck with no modulator and no table
pays nothing. Measured with `--features probe_phases` on `benches/three_leg_bridge.cir` (three
`kind=pwm`, all in range, so watched for the whole run) plus an in-range `kind=table`, fixed
$\Delta t = 10\,\text{ns}$, $2 \times 10^{5}$ steps: `range` $\approx 23\,\text{ms}$ in a fold
of $2.0\,\text{s}$, of which the probe's own two timer reads are about $5\,\text{ms}$ (the same
reads around `period`'s single comparison cost $4.6\,\text{ms}$).

### What the circuit build did not apply is a warning

[#240](https://github.com/GLODI-Engineering/general-simulator/issues/240). general-mna returns
what its build noticed and did not apply in `MnaSystem::warnings`:
- a `.param` that nothing in the circuit reads and whose value it could not parse (one that the
  circuit does read is a build error since general-mna#125);
- a `.NODESET` hint, which has no effect here;
- an element skipped under `UnsupportedElementPolicy::IgnoreWithWarning`.

Nothing here read those warnings until #240, so they reached nobody. The CLI now builds the
system once after parsing and writes each warning as one `warning:` line on stderr before the
run. When the run has an event stream, it also writes one L4 record, in DC and transient mode
alike:

```json
{"record":"diagnostic","stage":"solve","code":"build-warning","severity":"warning",
 "message":"parameter 'tstop' is not used by the circuit and was not read: unsupported scalar expression ..."}
```

`message` is general-mna's sentence, verbatim. `where` and `when` are omitted: the sentence
names what it is about, and no step has run. None of these warnings depends on a switch's state,
so the one build sees all of them. If that build fails, it says nothing, and the run reports the
failure under `build`. Like the other warnings, it does not count towards `--fail-on` and does not
change the exit code.

### A block sampled faster than the step is a warning, not a failure

[#183](https://github.com/GLODI-Engineering/general-simulator/issues/183). A block with its own
`ts=` whose period is shorter than the solver's step, $t_s < \Delta t$, cannot run on its own
clock: the most the scheduler can do is run it on every step, so a $1\,\mu\text{s}$ loop under a
$10\,\mu\text{s}$ step runs ten times slow. That is the best available answer and the run carries
on, but it is a decision the simulator made for the user, and until this it was made silently.

```json
{"record":"diagnostic","stage":"solve","code":"sample-period-below-step","severity":"warning",
 "where":{"element":"CTRL"},"when":{"time":1.0e-5,"step":0},
 "fields":{"dt":1.0e-5,"ts":1.0e-6},
 "message":"block 'CTRL' has a sample period of 1e-6 s, shorter than the solver step of 1e-5 s ..."}
```

Once per block, at the first accepted step that overran its period. Under adaptive stepping
that is the step actually taken, never a prediction from `dt_init` or `dt_max`: the controller
clamps every step onto the next sample hit, so a `dt_max` far above a block's period is honoured
and reports nothing. The record does not count towards `--fail-on` and does not change the exit
code, because it is not a rule finding.

**Why this needed no new API.** The issue that asked for it expected a diagnostics channel on all
of the runtime's transient entry points. Two things that landed in the meantime made that
unnecessary, and the record above changes neither a public signature nor the contract's shape:

1. The L4 record already carries a `warning` severity, which `stop-requested` used alone, and a
   new code is a `schema_version`-neutral change (rule 4: an unknown code renders).
2. The entry point the CLI calls, `run_transient`, already has a
   non-failure side channel: `on_report`, which a `cscript` block's own reports have travelled
   since #65, delivered only for an accepted step and just before `on_step`. The runtime's note is
   a `BlockReport` on that channel whose `name` is `dae_runtime::SAMPLE_PERIOD_BELOW_STEP` and
   whose `block` is the block it is about. The CLI recognises it by that name *and* by the block
   actually declaring a fixed period, reads `ts` from the deck through `block_sample_period`
   rather than out of the sentence, and writes the record with
   `Diagnostic::sample_period_below_step`.

A library caller that wants it sets `TransientCallbacks::on_report`, as it already must for a
block's own reports; `TransientCallbacks::on_step` alone drops every report, this one included. No downstream
repository calls any of these: `omni-schematics`, `gsim_py` and `gsim-tools` run the binary and
read its stream.

The per-step cost is one comparison against the shortest period not yet reported. Measured with
`--features probe_phases` inside the changed region on `benches/three_leg_bridge.cir` with a
`kind=discretepid` at $t_s = 5\,\mu\text{s}$ added (order 12, $2 \times 10^{5}$ steps at a fixed
$10\,\text{ns}$): `period` $\approx 4.6\,\text{ms}$ beside an unchanged `x0` of $40\,\text{ms}$, in
a fold of $1.9\,\text{s}$ — and the probe's own two timer reads are most of that.

---

## Step numbering

A step **number** is absolute (#209). Every record that names a step — an L3 event's `step`, an
L4 diagnostic's `when.step`, and the stderr sentence beside it — counts from the first accepted
step of the original run, as `time` does. Step $k$ is the $(k+1)$-th accepted step: under a fixed
$\Delta t$ it ends at $t = (k + 1)\,\Delta t$.

A run resumed from a checkpoint continues that numbering from the checkpoint's `step_index`
rather than starting again at 0, so a resumed run names the same step a straight-through run
names for the same instant. Before this, the finite check, a block's report and every rule event
restarted at 0 after a resume while the runtime's located failures and
`sample-period-below-step` did not, so two records about the same step could disagree.

A step **count** is the opposite: it is what this process did, and says so (see
[The per-rule summary](#the-per-rule-summary)).

`crates/general-simulator-cli/tests/absolute_step_numbering_cli.rs` splits a run at a checkpoint
and asserts that a block's report, a rule's enter, the finite check and
`non-finite-block-output` name the same steps in both halves as in the straight run.

## Versioning

1. The result document carries `schema_version`. A displayer refuses a version it does not know,
   by number, rather than guessing from the fields present.
2. **Adding an optional field is not a version change.** A consumer ignores fields it does not
   know, and therefore an older displayer keeps working against a newer engine.
3. Removing a field, renaming one, or changing a unit **is** a version change.
4. A field's absence has one meaning: *this engine does not produce it*. It never means zero, and
   never means false.

## What an engine must provide to join

This section describes what **any** engine would have to provide to join the contract, in the
order it would have to provide it. It is not a roadmap: no second engine is in progress here, and
the engine side of this project has one implementation. `ngspice` is used as the example because
it is the most likely first candidate from the editor's side, where multiple engines are the
stated direction.

A new engine — `ngspice` as the example — needs, in this order:

1. **L1**: a documented mapping from its own exit status onto the five codes above. Anything else
   makes "it worked" unanswerable.
2. **L2**: names, samples, one monotonic axis, and units. The rawfile reader already in this
   repository covers `ngspice`'s native output; units come from the rawfile's own variable types.
3. **L0**: whatever its netlist generator knows. For a deck this project compiled, the compiler's
   provenance map applies unchanged, because it describes the *document*, not the engine.
4. **L3**: optional. An engine with no event stream is a usable engine with an empty event list —
   not a broken one. A displayer must render that case without a placeholder that looks like a
   pass.
5. **L4**: optional, and the first thing worth adding after L2. An engine that emits no diagnostic
   is an engine whose failures a consumer can only show verbatim, which is the state this contract
   was written out of — `ngspice` produces none of this engine's sentences, so every classification
   of its output falls through to `unknown`. An engine joining L4 declares its own codes in its own
   repository and gates them there, the way this one does; rule 4 is what makes a code a consumer
   has never heard of render rather than crash.

## What does not exist yet

Each of these is a gap in the contract's implementation, not in the contract. They are listed here
because specifying them as though they were done is how a contract becomes fiction.

- **The `parse` stage has a line number inside its sentence and nowhere to put it.**
  `general-mna`'s parser hands back a formatted `String`, so `where.netlist_line` — the single
  most useful field a `parse` diagnostic could carry — is omitted. Recovering it with a regular
  expression here would be the scraping L4 exists to delete
  ([#194](https://github.com/GLODI-Engineering/general-simulator/issues/194)).
- **`pause` is accepted and then downgraded.** `Action::Pause` is recorded and treated as
  `Console`, because a command-line run has nobody to resume it. Holding at an event with the
  state intact is Phase 5.
- **L0 is not threaded through.** The compiler emits the map; nothing carries it into the result
  document, so `signals[].block`/`.port` are unfilled.
- **CSV carries no unit, by decision rather than omission.** The `.gsim_samples` footer carries
  `unit`/`quantity`/`analysis` for every vector and the rawfile carries its own type field, but
  the CSV stays one header line of names — see
  [What a signal is, beside its name](../../user-guide/src/signal-metadata.md) for why, and for
  what a netlist's *generator* still has to do so that a generated deck's signal-flow values are
  not reported as potentials.

## Evidence: what the current adapter loses

The claims above are measured, not predicted. Omni Schematics' existing adapter
(`omni-schematics`, its own simulator-solver layer):

- writes the netlist into a `tempfile.TemporaryDirectory()`, so `<stem>.events.jsonl` and
  `<stem>.events.txt` are **deleted with it** — every event of every run is discarded;
- raises on any non-zero exit code, so a run that a rule stopped (`3`) or in which a rule fired
  (`2`) is shown as a crash with no waveform;
- fills `Signal(block_id="general_simulator", port_id=f"signal_{index}")` — a placeholder in
  fields the result format defines, because nothing told it which block `Rload` is.

None of the three is a bug in that adapter. All three are what a missing contract costs.

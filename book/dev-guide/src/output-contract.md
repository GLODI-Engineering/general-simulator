# How this engine implements the output contract

**The specification is not in this repository.** The output contract (what a run produces, and
what a displayer may rely on) is
[`docs/contract/output-contract.md`](https://github.com/GLODI-Engineering/gsim-core/blob/master/docs/contract/output-contract.md)
in `gsim-core`. That document defines L0 to L3, step numbering, versioning, and what an engine
must provide to join. Beside it,
[`l4-diagnostics.md`](https://github.com/GLODI-Engineering/gsim-core/blob/master/docs/contract/l4-diagnostics.md)
defines L4. The contract moved there because a specification stored inside one of its
implementations drifts from the others without anything turning red
([gsim-core#157](https://github.com/GLODI-Engineering/gsim-core/issues/157)). This chapter used
to be that specification.

What is left here is this engine's **conformance note**, the sixth item in the contract's
*What an engine must provide to join*. It says how `general-simulator` implements each layer:
where each output is written, which flag asks for what, and which fields it fills. Each
statement is about this repository's code, so each one names its anchor: a test, a file, or a
flag's definition. Where the anchor is a literal string, a hidden HTML comment beside the
statement names the file and the string, and `scripts/check-anchored-statements.sh` fails when
that string disappears. Field meanings and rules are not restated here: a contract restated in
two places has two versions.

| Layer | This engine |
|---|---|
| **L0 — Identity** | produces none: the compiler does; not threaded into the result document |
| **L1 — Status** | all five exit codes |
| **L2 — Waveform** | CSV, SPICE rawfile and `.gsim_samples`, from the same data |
| **L3 — Events** | the JSONL and text streams, with all five record shapes |
| **L4 — Diagnostics** | the netlist half of `where`, from one registry; [below](#l4--diagnostics) |

---

## L0 — Identity

This engine is handed a netlist and has no L0 of its own. The map from element names back to
drawn objects is emitted by `gsim-core`'s compiler, as `CompileOutput.provenance`. A deck written
by hand has none, which the contract allows.

The map is **not threaded into the result document**: no writer here fills a signal's
`block`/`port`. See [Gaps this engine has today](#gaps-this-engine-has-today).

## L1 — Status

The five codes are in `mod exit` in `crates/general-simulator-cli/src/main.rs`.
<!-- anchored: crates/general-simulator-cli/src/main.rs :: mod exit { -->
- **`0`:** `exit::OK`. The CLI decides between `0` and `2` by `--fail-on <severity>` (default
  `error`). `--fail-on warning` makes a warning fail.
  <!-- anchored: crates/general-simulator-cli/tests/rules_cli.rs :: fn fail_on_warning_makes_a_warning_fail_and_leaves_the_default_alone -->
- **`1`:** every `Failure` except the two below that take `4`. `Failure.code` sets the status.
  <!-- anchored: crates/general-simulator-cli/src/main.rs :: The process status. `1` for every failure but two -->
- **`2`:** `exit::RULE_ERROR`.
- **`3`:** `exit::STOPPED_BY_RULE`, held by `rules_cli.rs`'s
  `two_switches_of_a_leg_conducting_together_stops_the_run`.
  <!-- anchored: crates/general-simulator-cli/tests/rules_cli.rs :: fn two_switches_of_a_leg_conducting_together_stops_the_run -->
- **`4`:** `exit::NOT_FINITE`, for two failures: a solved state that went non-finite (#199), and a
  circuit matrix refused for a non-finite entry (#220). Held by `rules_cli.rs`'s
  `a_run_that_goes_non_finite_is_abandoned_and_says_which_quantity_went_first`.
  <!-- anchored: crates/general-simulator-cli/tests/rules_cli.rs :: fn a_run_that_goes_non_finite_is_abandoned_and_says_which_quantity_went_first -->

stderr carries one sentence per failure, and the same sentence is the L4 record's `message`
([below](#rules-this-engine-holds-to)).

## L2 — Waveform

**Formats.** `--format` selects one of three writers:
<!-- anchored: crates/general-simulator-cli/src/main.rs :: "samples" => OutputFormat::Samples, -->
- CSV, the default;
- the SPICE rawfile (`--format raw`);
- the `.gsim_samples` container (`--format samples`).

All three are written from the same in-memory data. `raw_output_cli.rs`'s
`raw_output_matches_csv_output_for_the_same_transient_run` and `samples_format_cli.rs`'s
`the_rows_written_are_the_rows_the_csv_printed` compare them row for row.
<!-- anchored: crates/general-simulator-cli/tests/raw_output_cli.rs :: fn raw_output_matches_csv_output_for_the_same_transient_run -->
<!-- anchored: crates/general-simulator-cli/tests/samples_format_cli.rs :: fn the_rows_written_are_the_rows_the_csv_printed -->

**Decimation.** `--out-every N` keeps every Nth resolved point, and `--out-every 0` is refused.
`out_every_cli.rs` checks that the kept rows are exactly the full run's rows at those indices.
`--out-every` with `--format samples` is refused as `incompatible-flags`.
<!-- anchored: crates/general-simulator-cli/tests/out_every_cli.rs :: fn out_every_keeps_exactly_the_rows_the_full_run_produced_at_those_indices -->

**`unit` and `quantity`.** These are filled by the container writer, following the user guide's
[What a signal is, beside its name](../../user-guide/src/signal-metadata.md): a closed
`quantity` vocabulary (five entries since `power`, #271), and an empty `unit` meaning *not known*. Neither is ever taken
from how a name is spelled (`signal_metadata_cli.rs`). The other two formats differ:
<!-- anchored: crates/general-simulator-cli/tests/signal_metadata_cli.rs :: fn no_signal_is_left_without_a_quantity_and_none_invents_a_unit -->
- **CSV carries neither, by decision.** A second header line would be data to every plain CSV
  reader.
- **The rawfile carries its own type field**, from the same classification, with `signal`
  and `power` flattened onto `voltage` because the format has no other type
  (`Quantity::raw_variable_type` in `signal_meta.rs`).
  <!-- anchored: crates/general-simulator-cli/src/signal_meta.rs :: Quantity::Voltage | Quantity::Power | Quantity::Signal => "voltage", -->

**A file source's covered span.** The container's footer carries `sources`: one
`{"block": ..., "covered": [t_start, t_end]}` per `kind=filewave` block, in declaration order. It
is the span the capture covers after `tshift`, in seconds
([#233](https://github.com/GLODI-Engineering/general-simulator/issues/233)). The key is always
written, as `[]` for a run with no file source. A footer from before the field existed reads as
`[]`. CSV and the rawfile have nowhere to put it. `file_source_window_cli.rs` holds all three
cases.
<!-- anchored: crates/general-simulator-cli/tests/file_source_window_cli.rs :: fn a_run_with_no_file_source_says_so_with_an_empty_list -->

## L3 — Events

**Where the stream goes.** There are two outputs, chosen independently:
- `<netlist stem>.events.jsonl`, one JSON object per line;
- `<netlist stem>.events.txt`.

`--events <path>` and `--events-text <path>` redirect them. The console also prints anything
whose action earns it. A stream named by `--events` is emptied when the run starts, rule card or
not, so a reader never sees an earlier run's records as this run's
([#206](https://github.com/GLODI-Engineering/general-simulator/issues/206),
`events_stream_starts_empty_cli.rs`). Every line starts with its `record` tag.
<!-- anchored: crates/general-simulator-cli/tests/events_stream_starts_empty_cli.rs :: fn a_failing_run_twice_leaves_one_failure -->

**Loaded libraries.** Each `"record": "library"` line goes to the event stream. The same block
also goes to the run log unconditionally, because a deck with no `kind=rule` card has no event
files, and the run log is the one surface every caller has (`cscript_provenance_cli.rs`). Two
blocks sharing a library produce one line.
<!-- anchored: crates/general-simulator-cli/tests/cscript_provenance_cli.rs :: fn the_run_log_names_what_was_declared_and_what_loaded -->
<!-- anchored: crates/general-simulator-cli/tests/cscript_provenance_cli.rs :: fn two_blocks_sharing_a_library_are_reported_once -->

**`--resume` and summary counts.** After `--resume`, every count in a summary covers this
invocation only. The console says so where it prints a count of steps:
`NOT EVALUATED (N step(s) of this invocation had no such quantity)`. `gsim-rules/src/summary.rs`
writes that line, and `absolute_step_numbering_cli.rs`'s
`a_count_of_steps_says_it_covers_this_invocation` holds it.
<!-- anchored: crates/gsim-rules/src/summary.rs :: step(s) of this invocation had no such quantity -->
<!-- anchored: crates/general-simulator-cli/tests/absolute_step_numbering_cli.rs :: fn a_count_of_steps_says_it_covers_this_invocation -->

**`--fail-on`** sets the lowest severity that makes a run exit `2` ([L1](#l1--status)). A
severity it does not know is refused.
<!-- anchored: crates/general-simulator-cli/tests/rules_cli.rs :: fn fail_on_rejects_a_severity_it_does_not_know -->

**`--progress`** writes `"record": "progress"` into the run's stream every 0.5 s of wall-clock
time, and once more at the end
([#114](https://github.com/GLODI-Engineering/general-simulator/issues/114)). It is refused before
the run as `incompatible-flags` in two cases:
- there is no stream: no `--events`, and no `kind=rule` card to open the default one;
- `--mode dc`, which has no simulated time.

`progress_cli.rs` holds each case, and that the final record comes before the summary.
<!-- anchored: crates/general-simulator-cli/tests/progress_cli.rs :: fn progress_with_no_stream_is_refused_before_the_run -->
<!-- anchored: crates/general-simulator-cli/tests/progress_cli.rs :: fn progress_in_dc_mode_is_incompatible_flags -->
<!-- anchored: crates/general-simulator-cli/tests/progress_cli.rs :: fn with_a_rule_card_the_final_record_comes_before_the_summary -->

**Diagnostics in the stream.** A failed run appends `"record": "diagnostic"` to the same stream.
So does a completed run the engine has a warning about. See [L4](#l4--diagnostics).

## Step numbering

Step numbers are absolute, as the contract requires
([#209](https://github.com/GLODI-Engineering/general-simulator/issues/209)). A run resumed from a
checkpoint continues from the checkpoint's `step_index`. Before #209, three kinds of record
restarted at 0 after a resume:
- the finite check;
- a block's report;
- every rule event.

The runtime's located failures and `sample-period-below-step` did not restart, so two records
about the same step could disagree.

`crates/general-simulator-cli/tests/absolute_step_numbering_cli.rs` splits a run at a checkpoint.
It asserts that the following name the same steps in both halves as in the straight run:
- a block's report;
- a rule's enter;
- the finite check;
- `non-finite-block-output`.
<!-- anchored: crates/general-simulator-cli/tests/absolute_step_numbering_cli.rs :: fn a_resumed_run_names_the_steps_a_straight_run_names -->

---

## L4 — Diagnostics

Why a run refused, as a record rather than a sentence.

**The specification is not in this repository.** It is
[`docs/contract/l4-diagnostics.md`](https://github.com/GLODI-Engineering/gsim-core/blob/master/docs/contract/l4-diagnostics.md)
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
 "fields": {"block": "VDRV"}, "message": "element 'V1' wires node 'vdrv', but ...",
 "hint": "A converter is consumed by name, never by a wire: ..."}
```

`record`, `stage`, `code`, `severity` and `message` are always present; `where`, `when`, `fields`
and `hint` are present when the producer has something to put in them. Here `message` is what
happened and `hint` is what to do about it
([#196](https://github.com/GLODI-Engineering/general-simulator/issues/196)): `DaeError::fact`
and `DaeError::hint`, whose join is the sentence the error prints. The fields and the five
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
 "message":"the circuit matrix is singular at column 1: ... -- at t = 500 us, step 499, DSW1 and DSW2 were conducting and nothing was blocking"}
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
 "message":"the circuit matrix holds a non-finite entry (NaN or infinity) at column 0, the unknown `V(a)`: an infinite conductance reached it, usually a conducting zero-valued resistance (an ideal switch with `r_on = 0`, or a zero-ohm resistor) -- at t = 500 us, step 4999, DSW1 and DSW2 were conducting and nothing was blocking",
 "hint":"Give that resistance a small finite value instead"}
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
 "message":"abandoned at step 499 (t = 500.0000000000056 us): 'BAD' is not a finite number. Nothing in the waveform after this point means anything."}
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
 "message":"block 'CTRL' has a sample period of 1 us, shorter than the solver step of 10 us ..."}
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

## Gaps this engine has today

These are gaps in this engine's implementation, not in the contract. They are listed so that a
reader does not take them as done.

- **Only a syntax error's `parse` record has a `where.netlist_line`.** Since
  [#194](https://github.com/GLODI-Engineering/general-simulator/issues/194) the parser's own
  number reaches the record (`general_mna::NetlistError`), and the record's `fields.file` says
  which file it is a line of. A hierarchy error (an unterminated `.subckt`) is not reported
  against a line, and neither is a refusal from assembling the system, whose sentence still
  carries its `line N:` inside the prose.
- **`pause` is accepted and then downgraded** to `console`, because a command-line run has
  nobody to resume it. The record's `action` says `console`, as the contract requires.
  <!-- anchored: crates/gsim-rules/src/engine.rs :: Action::Pause if !interactive => Action::Console -->
- **L0 is not threaded into the result document.** The compiler emits the map, but nothing
  carries it to a signal's `block`/`port`.
- **CSV carries no unit, by decision.** The `.gsim_samples` footer carries
  `unit`/`quantity`/`analysis` for every vector, and the rawfile has its own type field. See
  [What a signal is, beside its name](../../user-guide/src/signal-metadata.md) for why, and for
  what a netlist's *generator* still has to do so that a generated deck's signal-flow values are
  not reported as potentials.

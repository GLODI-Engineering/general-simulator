//! L4 diagnostics — a failure as a record, not a sentence.
//!
//! The contract is `docs/contract/l4-diagnostics.md` in the `gsim-core` repository, and
//! `gsim-core`'s `crates/gsim-core/src/diagnostic.rs` is the reference implementation of the
//! same record for the `build` and `compile` stages. This module is the `solve` half, and it
//! deliberately matches that one field for field: a consumer parsing both sees one shape.
//!
//! # Why this exists
//!
//! Every failure used to leave this engine as one line of English on stderr. Downstream,
//! `gsim-tools` carried seven regular expressions to classify those sentences back into kinds,
//! and for the solver class it matched `^(?P<variant>[A-Z][A-Za-z0-9]*)\s*[{(]` — which is to
//! say it scraped **Rust's `Debug` formatting** to recover a [`DaeError`] variant name. This
//! binary did the same thing to its own error type: a `format!("{error:?}")` and a hand-written
//! character scan.
//!
//! So the spelling of this crate's enum variants became a public API that nobody declared.
//! Renaming a variant, or rewording a message to be kinder, silently broke a classifier in
//! another repository and nothing went red.
//!
//! This module is that API, declared. [`Diagnostic::from_dae_error`] builds the record from the
//! variant's **own data**; only `message` goes through `Display`, which is what `Display` is
//! for.
//!
//! # Stages
//!
//! `gsim-core`'s `codes.json` listed every `DaeError` code under the `solve` stage, because it
//! derived them mechanically from this crate without reading what each one means. Two moves
//! correct that here, and nothing else:
//!
//! * [`DaeError::Parse`] is stage `parse`. A netlist this engine could not read did not fail to
//!   solve; it never reached the solver.
//! * [`DaeError::Io`] and [`DaeError::CheckpointIo`] are stage `io`. A file that could not be
//!   written or read is not a statement about the circuit.
//!
//! Everything else is `solve`, including [`DaeError::Build`]. That is deliberate rather than
//! lazy: the contract's `build` stage names `gsim-core`'s *document* builder, which refuses a
//! drawing, and reusing the word for "the MNA system could not be assembled from this netlist"
//! would give one stage two meanings across two producers. The *code* says `build`; the stage
//! says the run died before it produced a waveform, which is the thing a consumer branches on.
//!
//! # `when` is filled by the step, not by the variant
//!
//! Exactly one variant — [`DaeError::AdaptiveStepStalled`] — carries a time and a step of its
//! own, because its complaint *is* about time. Every other failure is raised by code that was
//! handed a matrix, a tableau or a block and has no business knowing which step of which run it
//! is serving, so until general-simulator#187 every one of them omitted `when` entirely: a
//! singular matrix said which pivot column, and nothing at all about the instant or the switch
//! configuration that produced it.
//!
//! The instant is now attached where it is known, by [`DaeError::at_step`], and arrives here as
//! [`DaeError::AtStep`] wrapping the failure it located. That variant's arm in `dae_known` maps
//! the inner failure as before and then fills `when` from the location and the switch fields
//! from the configuration — so `code`, `where` and the sentence are unchanged, and a consumer
//! still branches on `lcp` or `linear`. **It raises no code of its own**, which is why #187
//! changed no part of the vocabulary this file declares.
//!
//! Rule 3 still decides each field one at a time. A failure raised outside any step — a netlist
//! that would not parse, a single `solve_dc` operating point, a build that never ran a step —
//! carries no location and omits `when`. A located failure whose switch configuration is not
//! known (the first step of a run has no previous segments; a block fails before this step's
//! gates are resolved) fills `when` and omits the switch fields. Neither sends a zero.
//!
//! # The vocabulary is extracted from the functions below
//!
//! Each code is defined once, in [`REGISTRY`], with its stage, its severity and a one-sentence
//! summary (#195); `known` takes the stage and severity from there, so a raise site writes only
//! the code, the place and the fields. `docs/contract/solve-codes.json` is generated from the
//! registry by [`contract`], and a test fails when the committed file differs.
//!
//! `scripts/check-diagnostic-codes.sh` then checks that file against the mapping functions in
//! this file, so what this repository declares cannot drift from what it raises. It reads a code
//! out of every `known("<the-code>"` call. Two consequences for whoever
//! edits this file: a code is written as the first argument of `known` and never as a bare
//! struct literal, and a new helper function that raises a code has to be added to that script's
//! own list.
//!
//! Every match here is exhaustive on purpose — no `_` arm anywhere, not even over the nested
//! error types this repository owns. A new variant is then a compile error in this file rather
//! than a diagnostic that quietly says `unknown`, which is the difference between a vocabulary
//! and a guess.
//!
//! The three nested types this crate does **not** own — `general_mna`'s `BuildError`,
//! `EvaluationError` and `InitialStateError` — are matched as a whole and contribute no code and
//! no fields of their own. Matching them variant by variant would make every variant added in
//! that sibling repository a compile error here, which is a coupling this contract exists to
//! avoid; their own `Display` already carries what they know, and `message` carries that.

use crate::Seconds;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{DaeError, SwitchConfiguration};
use lcp_solver::LcpError;

/// The `record` tag every diagnostic carries, so a reader of a mixed stream can tell what it is
/// holding before it looks at anything else. The same tag `gsim-core` writes, and the fourth
/// shape of this engine's own event stream beside `event`, `summary` and `library`.
pub const RECORD: &str = "diagnostic";

/// Which part of the pipeline refused. The contract's six, and no others: a consumer switches
/// exhaustively on this, so adding one is a `schema_version` bump.
///
/// This engine raises three of them — `solve`, `parse` and `io`. The other three are carried so
/// this type can hold a record produced anywhere, which is what lets one reader read both
/// producers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Build,
    Compile,
    Usage,
    Io,
    Parse,
    Solve,
}

/// Two levels, deliberately. The contract declines to rank anything between them: a third would
/// be used inconsistently by the first two producers and would then mean nothing.
///
/// Note that this is **not** `gsim_rules::Severity`, which has four levels because a deck's own
/// rule card chooses one. A diagnostic is not a rule finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// One code, defined once: what it is called, which stage raises it, how severe it is, and what
/// it means in one English sentence (#195).
///
/// The owner's rule for this repository is one source of truth per program and no code listed
/// twice. The CLI and the engine are one program, so [`REGISTRY`] holds every code either of them
/// raises, and `docs/contract/solve-codes.json` is generated from it ([`contract`]) rather than
/// kept by hand. A test fails when the committed file differs.
///
/// `summary` says what the code means, for a reader of the contract. The sentence a particular
/// failure carries in its record's `message` names that failure's own values. For a
/// [`UsageError`] it is written beside the code in [`UsageError::describe`], and for a
/// [`DaeError`] it is that error's `Display`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeSpec {
    pub code: &'static str,
    pub stage: Stage,
    pub severity: Severity,
    pub summary: &'static str,
}

const fn spec(
    code: &'static str,
    stage: Stage,
    severity: Severity,
    summary: &'static str,
) -> CodeSpec {
    CodeSpec {
        code,
        stage,
        severity,
        summary,
    }
}

/// Every code this program raises, in code order. See [`CodeSpec`].
///
/// `scripts/check-diagnostic-codes.sh` checks this list against the `known("<code>"` calls in
/// this file in both directions, and `the_committed_codes_file_is_the_registry` checks
/// `docs/contract/solve-codes.json` against it.
pub const REGISTRY: &[CodeSpec] = {
    use Severity::{Error as E, Warning as W};
    use Stage::{Io as IO, Parse as PARSE, Solve as SOLVE, Usage as USAGE};
    &[
    spec("adaptive-step-stalled", SOLVE, E, "The adaptive step controller shrank the step to its floor and the run could not advance."),
    spec("algebraic-loop", SOLVE, E, "Blocks depend on each other within one step with no delay to break the loop."),
    spec("bad-value", USAGE, E, "A command-line flag was given a value it does not accept."),
    spec("block-initial-condition-length", SOLVE, E, "A block's ic= has a different length from the state it initialises."),
    spec("build", SOLVE, E, "The circuit's MNA system could not be assembled from the netlist."),
    spec("build-warning", SOLVE, W, "Assembling the circuit's MNA system noticed something it did not apply, such as a .param nothing reads that could not be parsed, or a .NODESET hint."),
    spec("c-script", SOLVE, E, "A cscript block's library could not be loaded or called."),
    spec("c-script-arity-mismatch", SOLVE, E, "A cscript library declares a different number of inputs or outputs from the deck."),
    spec("c-script-build-record-disagrees", SOLVE, E, "A cscript block states with expect= the defines its library was built with, and the build record beside the library disagrees or is missing."),
    spec("c-script-build-record-unreadable", SOLVE, W, "A cscript block states with expect= the defines its library was built with, and the build record beside the library could not be read, so nothing was checked."),
    spec("c-script-requires-clone-for-adaptive-step", SOLVE, E, "A cscript block under adaptive stepping exports no cscript_clone, so a rejected step cannot be undone."),
    spec("c-script-requires-next-sample-hit-for-variable-sample-time", SOLVE, E, "A cscript block with ts=variable exports no cscript_next_sample_hit."),
    spec("checkpoint-deck-mismatch", SOLVE, E, "A checkpoint was resumed into a deck other than the one that wrote it."),
    spec("checkpoint-format", SOLVE, E, "A checkpoint file is not one this engine can read."),
    spec("checkpoint-io", IO, E, "A checkpoint file could not be read or written."),
    spec("checkpoint-unsupported-block", SOLVE, E, "A block's state cannot be saved in a checkpoint."),
    spec("diode-without-parameters", SOLVE, E, "A D element has no kind=ideal_diode card naming it, so it has no piecewise-linear parameters."),
    spec("duplicate-block-name", SOLVE, E, "Two blocks share one name."),
    spec("duty-out-of-range", SOLVE, W, "A modulator was asked for a duty outside [0, 1] and clamped it; reported once per block."),
    spec("evaluate", SOLVE, E, "An expression in the netlist could not be evaluated."),
    spec("gate-target-not-sig2-voltage", SOLVE, E, "A switch's gate names something other than a voltage-domain sig2phys converter."),
    spec("incompatible-flags", USAGE, E, "Two command-line flags were given together that cannot both apply."),
    spec("initial-condition", SOLVE, E, "The initial state could not be set from the netlist's ic= values."),
    spec("io", IO, E, "A file could not be written, or another input/output operation failed."),
    spec("lcp", SOLVE, E, "The complementarity problem that resolves the device segments has no solution the solver could find."),
    spec("linear", SOLVE, E, "The circuit matrix is singular."),
    spec("missing-value", USAGE, E, "A command-line flag, or the netlist path, was given without its value."),
    spec("non-finite-block-output", SOLVE, E, "A block output is not a finite number, so the run was abandoned."),
    spec("non-finite-matrix", SOLVE, E, "The circuit matrix holds a non-finite entry."),
    spec("non-finite-state", SOLVE, E, "A solved unknown is not a finite number, so the run was abandoned."),
    spec("oct-block-does-not-support-adaptive-step", SOLVE, E, "An Octave block was used under adaptive stepping, which it does not support."),
    spec("oct-block-missing-required-file", SOLVE, E, "An Octave block's required function file is missing."),
    spec("oct-block-requires-next-sample-hit-for-variable-sample-time", SOLVE, E, "An Octave block with ts=variable provides no next-sample-hit function."),
    spec("oct-function-file-missing", SOLVE, E, "An octfunc block's function file is missing."),
    spec("oct-function-name-differs", SOLVE, W, "An octfunc block names one function and its file defines another, which Octave runs under the file's name."),
    spec("oct-function-resolves-to-another-file", SOLVE, E, "An octfunc block's function name resolves to a different file from the one named."),
    spec("octave", SOLVE, E, "The Octave interpreter failed while running a block."),
    spec("parse", PARSE, E, "The netlist, or a card in it, could not be parsed."),
    spec("py-block", SOLVE, E, "A Python block failed."),
    spec("py-block-requires-next-sample-hit-for-variable-sample-time", SOLVE, E, "A Python block with ts=variable provides no next-sample-hit method."),
    spec("python-support-not-compiled-in", SOLVE, E, "The deck has a Python block and this binary was built without Python support."),
    spec("sample-period-below-step", SOLVE, W, "A block's sample period is shorter than the solver step, so it runs slower than asked."),
    spec("sig2phys-used-as-circuit-node", SOLVE, E, "A sig2phys converter is wired into the circuit as a node."),
    spec("source-not-sig2-physical-converter", SOLVE, E, "A source's value names a block that is not a sig2phys converter."),
    spec("stop-requested", SOLVE, W, "A rule asked the run to stop and it stopped cleanly."),
    spec("table-input-out-of-range", SOLVE, W, "A table was read outside its first and last point and held the endpoint; reported once per block."),
    spec("unknown-block-input", SOLVE, E, "A block reads a signal no block produces."),
    spec("unknown-diode-input", SOLVE, E, "A kind=ideal_diode card gives parameters for a device the netlist has no diode element for."),
    spec("unknown-flag", USAGE, E, "A command-line argument is not a flag this program knows, or came before the netlist path."),
    spec("unreadable-file", IO, E, "An input file named on the command line could not be read."),
    spec("vector-signal-not-supported", SOLVE, E, "A block that takes a scalar was given a vector signal."),
    spec("vector-signal-size-mismatch", SOLVE, E, "A vector signal has a different length from the one the block expects."),
    spec("wave-capture-too-short", SOLVE, E, "A filewave capture declared after=error ends before the run does."),
]
};

/// The registry entry for `code`, if this program raises it.
pub fn spec_of(code: &str) -> Option<&'static CodeSpec> {
    REGISTRY.iter().find(|s| s.code == code)
}

/// The stages a codes file lists, in the order it lists them.
const STAGES: [(Stage, &str); 4] = [
    (Stage::Solve, "solve"),
    (Stage::Parse, "parse"),
    (Stage::Io, "io"),
    (Stage::Usage, "usage"),
];

/// `docs/contract/solve-codes.json`, generated from [`REGISTRY`].
///
/// The `stages` map keeps the shape consumers already read, a sorted list of codes per stage.
/// The `codes` map is new and additive: each code's stage, severity and summary, so a consumer
/// needs no English of its own. Regenerate the file with
/// `cargo run -p dae-runtime --example write-codes-json`.
pub fn contract() -> Value {
    let mut stages = Map::new();
    for (stage, name) in STAGES {
        let mut codes: Vec<&str> = REGISTRY
            .iter()
            .filter(|s| s.stage == stage)
            .map(|s| s.code)
            .collect();
        codes.sort_unstable();
        stages.insert(
            name.to_string(),
            json!({
                "source": "crates/dae-runtime/src/diagnostic.rs (REGISTRY)",
                "gated_here": true,
                "codes": codes,
            }),
        );
    }
    let mut codes = Map::new();
    for s in REGISTRY {
        codes.insert(
            s.code.to_string(),
            json!({
                "stage": serde_json::to_value(s.stage).expect("a stage serializes"),
                "severity": serde_json::to_value(s.severity).expect("a severity serializes"),
                "summary": s.summary,
            }),
        );
    }
    json!({
        "schema_version": 1,
        "comment": [
            "Every L4 diagnostic code general-simulator raises, the CLI's own and the engine's,",
            "GENERATED from dae_runtime::diagnostic::REGISTRY -- do not edit by hand. Regenerate",
            "with `cargo run -p dae-runtime --example write-codes-json`; a test fails when this",
            "file differs from the registry (#195).",
            "",
            "The contract itself is gsim-core's docs/contract/l4-diagnostics.md. The file keeps",
            "its old name, solve-codes.json, because consumers read it by that path; it now covers",
            "every stage this program raises: solve, parse, io and usage.",
            "",
            "`stages` lists each stage's codes, sorted. `codes` gives each code's stage, severity",
            "and a one-sentence summary. A record's own `message` names the values of that",
            "particular failure.",
            "",
            "scripts/check-diagnostic-codes.sh also checks that every code here is raised by a",
            "mapping in crates/dae-runtime/src/diagnostic.rs and that every raised code is here.",
        ],
        "stages": stages,
        "codes": codes,
    })
}

/// [`contract`] as the text of the committed file: pretty-printed, with a final newline.
pub fn contract_json() -> String {
    let mut text = serde_json::to_string_pretty(&contract()).expect("the contract serializes");
    text.push('\n');
    text
}

/// Where the failure is. Rule 2: a producer that knows document terms fills `blocks` and `port`;
/// one that knows only netlist terms fills `element`, `net` and `netlist_line`.
///
/// **This engine fills only the netlist half, and will never fill the other.** It is handed a
/// netlist in which every device is a name; which drawn object that name came from is `L0`, and
/// `L0` belongs to whoever generated the netlist. `blocks` and `port` are carried so the type
/// can hold a `gsim-core` record, and so a consumer lifting netlist terms into document terms
/// has one shape to write into.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Where {
    /// The drawn blocks this is about, in the document's own ids. Never filled here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
    /// A port of `blocks[0]`. Never filled here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    /// A netlist net, spelled as the deck spells it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<String>,
    /// A netlist element or block name, spelled as the deck spells it. The engine's own
    /// vocabulary: an element line's name, or a `kind=` block's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    /// A 1-based line in the netlist. Filled for a `parse` record of a syntax error, from the
    /// parser's own number (#194); a sentence is never read to find it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub netlist_line: Option<u64>,
}

impl Where {
    /// True when this says nothing at all, so the whole `where` can be omitted rather than
    /// serialised as an empty object — an empty object would claim the producer looked.
    fn is_empty(&self) -> bool {
        *self == Where::default()
    }
}

/// When the failure happened, for a producer that runs in time.
///
/// Filled for every failure raised while a step was being solved — through
/// [`DaeError::AtStep`], which is where the step index and the solver time come from — and by
/// [`DaeError::AdaptiveStepStalled`], the one variant that knows its own instant. Omitted for a
/// failure that happened outside any step, because there is no instant to report rather than a
/// zero to send. See the module doc.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct When {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
}

impl When {
    fn is_empty(&self) -> bool {
        *self == When::default()
    }
}

/// One diagnostic, serialising exactly to the L4 record.
///
/// Field order here is the contract's order, which `serde_json` preserves, so a record this
/// engine writes and one `gsim-core` writes read the same way side by side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Always [`RECORD`]. Present so a line of a mixed stream identifies itself.
    #[serde(default = "record_tag")]
    pub record: String,
    pub stage: Stage,
    /// The API (rule 1). Changing one is a breaking change; rewording [`Self::message`] is not.
    pub code: String,
    pub severity: Severity,
    /// The contract's `where`, named `at` here because `where` is a Rust keyword.
    #[serde(rename = "where", default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Where>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
    /// Everything else the producer knows, under the names the producer's own data uses. A free
    /// map on purpose: pinning a shape per code would make every new field a contract change.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
    /// For a person. Parsed by nobody — see rule 1.
    pub message: String,
    /// What to do about it, when the producer has something to say; omitted, never empty, when
    /// it has nothing (rule 3). For a [`DaeError`] it is [`DaeError::hint`] (#196): the advice
    /// that used to end the sentence, so that a consumer can show the fix apart from the fact --
    /// a quick-fix action, a second line -- and a narrow panel that shows only `message` no
    /// longer truncates the half that says what to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

fn record_tag() -> String {
    RECORD.to_string()
}

impl Diagnostic {
    /// The record for a [`DaeError`].
    ///
    /// `code`, `stage`, `severity`, `where`, `when` and `fields` all come from the variant's own
    /// data. `message` is [`DaeError::fact`], the statement of what happened, and `hint` is
    /// [`DaeError::hint`], what to do about it (#196). The error's `Display` is the two joined,
    /// so a terminal still reads one sentence.
    pub fn from_dae_error(error: &DaeError) -> Diagnostic {
        let known = dae_known(error);
        let mut fields = known.fields;
        // A code block's failure knows a file and a line, and the one call that answers that for
        // every language is already here. It goes in `fields` rather than in `where`: the
        // contract's `where` is about the netlist, and a `.py`/`.m` file is not in it.
        if let Some(location) = error.code_location() {
            if let Some(file) = location.file {
                fields.insert("file".to_string(), json!(file.display().to_string()));
            }
            if let Some(line) = location.line {
                fields.insert("line".to_string(), json!(line));
            }
            if let Some(column) = location.column {
                fields.insert("column".to_string(), json!(column));
            }
            if let Some(function) = location.function {
                fields.insert("function".to_string(), json!(function));
            }
        }
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: if known.at.is_empty() {
                None
            } else {
                Some(known.at)
            },
            when: if known.when.is_empty() {
                None
            } else {
                Some(known.when)
            },
            fields,
            message: error.fact(),
            hint: error.hint(),
        }
    }

    /// The record for one of general-mna's build warnings (general-simulator#240): code
    /// `build-warning`, severity `warning`.
    ///
    /// `general_mna::MnaSystem::warnings` holds what the build noticed and did not apply: a
    /// `.param` nothing in the circuit reads whose value it could not parse, a `.NODESET`
    /// hint, an element skipped under `UnsupportedElementPolicy::IgnoreWithWarning`. Until
    /// #240 nothing here read them, so they reached nobody. `message` is general-mna's own
    /// sentence, verbatim; it carries no location this engine can fill without parsing it, so
    /// `where` and `when` are omitted.
    pub fn build_warning(message: &str) -> Diagnostic {
        let known = build_warning_known();
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: None,
            when: None,
            fields: known.fields,
            message: message.to_string(),
            hint: None,
        }
    }

    /// The record for a block whose sample period is below the step the solver took (#183):
    /// [`crate::SAMPLE_PERIOD_BELOW_STEP`], severity `warning`.
    ///
    /// The one record here that is not built from a [`DaeError`], because it is not a failure:
    /// the block runs on every step, which is the best a step can do for it, and the run carries
    /// on. A warning beside a usable run is what the contract's `warning` severity is for, and
    /// `stop-requested` was its only user until this.
    ///
    /// `ts` and `dt` are in `fields` under the names the deck and the command line give them;
    /// `when` is the accepted step it happened on, which for an adaptive run is the instant it
    /// actually happened rather than a prediction from the configured bounds. The sentence is the
    /// one the runtime's own report carries.
    pub fn sample_period_below_step(
        block: &str,
        ts: f64,
        dt: f64,
        step: usize,
        time: f64,
    ) -> Diagnostic {
        let known = sample_period_below_step_known(block, ts, dt, step, time);
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: Some(known.at),
            when: Some(known.when),
            fields: known.fields,
            message: crate::block_graph::sample_period_below_step_message(
                block, ts, dt, step, time,
            ),
            hint: None,
        }
    }

    /// The record for an `octfunc` block whose `function=` differs from the function its file
    /// defines (#276): code `oct-function-name-differs`, severity `warning`.
    ///
    /// Octave calls a function file by its file name and runs the first function in it under
    /// that name, so the block runs the function the file defines. Not refused: the run is
    /// what the file says. Said once, before the first step. `message` is the runtime's own
    /// report, verbatim.
    pub fn oct_function_name_differs(block: &str, message: &str) -> Diagnostic {
        let known = oct_function_name_differs_known(block);
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: Some(known.at),
            when: None,
            fields: known.fields,
            message: message.to_string(),
            hint: Some(
                "Make `function=` and the file's `function` line name the same function"
                    .to_string(),
            ),
        }
    }

    /// The record for a build record `expect=` asked to be checked and that could not be read
    /// (#155): code `c-script-build-record-unreadable`, severity `warning`.
    ///
    /// Not a [`DaeError`]: the run goes on. A record this engine cannot parse must never turn a
    /// diagnostic into an outage, so it is said once, before the first step, and nothing is
    /// checked. `message` is the runtime's own report, verbatim.
    pub fn c_script_build_record_unreadable(block: &str, message: &str) -> Diagnostic {
        let known = c_script_build_record_unreadable_known(block);
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: Some(known.at),
            when: None,
            fields: known.fields,
            message: message.to_string(),
            hint: Some(
                "Rebuild the library so that its build record is written again, or remove \
                 `expect=` to stop asking for the check"
                    .to_string(),
            ),
        }
    }

    /// The record for a block output that is not a finite number (general-simulator#210):
    /// code `non-finite-block-output`, severity `error`.
    ///
    /// Not a [`DaeError`], because the solver does not raise it: a block output is not part of
    /// the solved state, so the fold's own check (`non-finite-state`, #199) never sees it. The
    /// CLI's per-row finite check does, and abandons the run with exit code 4. Its own code
    /// rather than `non-finite-state` because that code's `fields.unknowns` names solved unknowns
    /// and its fix is in the circuit; this one names a block whose arithmetic produced the value
    /// (`sqrt` of a negative, `inv` of zero, `ln` of zero), and its fix is in that block's input.
    ///
    /// `output` is the column name: the block's own name, a secondary output's name, or
    /// `NAME[i]` for one element of a vector output. `where.element` is the block, with the index
    /// taken off, because that is the name the deck declares; `fields.output` keeps the column.
    /// The value is deliberately absent, as for `non-finite-state`: a `NaN` is not a JSON number.
    /// `step` and `time` are the accepted step it was found on, in the runtime's own 0-based
    /// numbering. `message` is the sentence the CLI prints when it abandons the run.
    pub fn non_finite_block_output(output: &str, step: usize, time: f64) -> Diagnostic {
        let known = non_finite_block_output_known(output, step, time);
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: Some(known.at),
            when: Some(known.when),
            fields: known.fields,
            message: format!(
                "abandoned at step {step} (t = {time}): '{output}' is not a finite number. \
                 Nothing in the waveform after this point means anything.",
                time = Seconds::exact(time)
            ),
            hint: None,
        }
    }

    /// The record for a modulator asked for a duty outside $[0, 1]$ (general-simulator#63):
    /// code `duty-out-of-range`, severity `warning`.
    ///
    /// `kind=pwm` and `kind=pspwm` clamp their duty to $[0, 1]$ and say nothing, so a controller
    /// whose clamp is wrong drives a gate held on (or off) for the whole period while the
    /// waveform looks like a converter running. The block keeps computing exactly that; this
    /// only says it happened. `bound` is the end of $[0, 1]$ the duty went past, which is the
    /// duty the block actually used. Reported once per block, at the first accepted step, so
    /// `when` is where to look and later excursions are not counted.
    pub fn duty_out_of_range(
        block: &str,
        duty: f64,
        bound: f64,
        step: usize,
        time: f64,
    ) -> Diagnostic {
        let known = duty_out_of_range_known(block, duty, bound, step, time);
        // At 1 the main output is still off for a rising-edge dead time, if the block has one.
        let held = if bound > 0.0 {
            "on for the whole period, less any dead time"
        } else {
            "off for the whole period"
        };
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: Some(known.at),
            when: Some(known.when),
            fields: known.fields,
            message: format!(
                "block '{block}' was asked for a duty of {duty} at step {step} (t = {time}), \
                 outside [0, 1]: it uses a duty of {bound} instead, so its main output is held \
                 {held}. Reported once for this block",
                time = Seconds::exact(time)
            ),
            hint: None,
        }
    }

    /// The record for a `kind=table` read outside its first and last `x` (general-simulator#63):
    /// code `table-input-out-of-range`, severity `warning`.
    ///
    /// A table answers such a read with its nearest endpoint's `y`, held rather than
    /// extrapolated, so a table its author believed covered the operating range quietly stops
    /// following the input. The block keeps answering that; this says it happened. `bound` is
    /// the endpoint `x` the read went past. `index` is the element, for a vector input, and is
    /// omitted for a scalar. Reported once per block, at the first accepted step.
    pub fn table_input_out_of_range(
        block: &str,
        x: f64,
        bound: f64,
        index: Option<usize>,
        step: usize,
        time: f64,
    ) -> Diagnostic {
        let known = table_input_out_of_range_known(block, x, bound, index, step, time);
        let (side, which) = if x > bound {
            ("above", "last")
        } else {
            ("below", "first")
        };
        let element = index.map_or(String::new(), |i| format!(" (element {i})"));
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: Some(known.at),
            when: Some(known.when),
            fields: known.fields,
            message: format!(
                "block '{block}' was read at x = {x}{element} at step {step} (t = {time}), \
                 {side} its {which} point x = {bound}: it answers that point's y, held rather \
                 than extrapolated, so the table does not cover the range it is used over. \
                 Reported once for this block",
                time = Seconds::exact(time)
            ),
            hint: None,
        }
    }

    /// The record as one line of the JSONL event stream.
    ///
    /// Rule 5: a diagnostic never fails the run that produced it, so a value this cannot
    /// serialise becomes a line saying so rather than a panic or a second error. Only a non-finite
    /// `f64` in `fields` could do it, and one of those is itself worth seeing.
    pub fn to_json_line(&self) -> String {
        match serde_json::to_string(self) {
            Ok(line) => line,
            Err(e) => format!(
                "{{\"record\":\"{RECORD}\",\"stage\":\"solve\",\"code\":\"{}\",\
                 \"severity\":\"error\",\"message\":\"this diagnostic could not be serialised: \
                 {e}\"}}",
                self.code
            ),
        }
    }
}

/// A `DaeError`'s variant path, with none of its fields: `CScriptArityMismatch`,
/// `CScript(MissingSymbol)`, `Octave(NotFound)`.
///
/// This is what the CLI prints in front of a failure's sentence, and it used to be read off the
/// `Debug` derive by a hand-written character scan. It is a real mapping now, exhaustive, so a
/// new variant is a compile error here rather than a name nobody chose.
///
/// For the three nested types this crate does not own, the path stops at the outer name
/// (`Build`, not `Build(NonPositiveFilterCoefficient)`) — see the module doc for why. Nothing is
/// lost from what a reader sees: those three variants print their inner error's own `Display`,
/// which says more than its variant name does.
pub fn variant_path(error: &DaeError) -> &'static str {
    match error {
        DaeError::Parse(_) => "Parse",
        DaeError::Io(_) => "Io",
        DaeError::StopRequested => "StopRequested",
        DaeError::Build(_) => "Build",
        DaeError::InitialCondition(_) => "InitialCondition",
        DaeError::Evaluate(_) => "Evaluate",
        DaeError::Linear(_) => "Linear",
        DaeError::NonFiniteMatrix { .. } => "NonFiniteMatrix",
        DaeError::Lcp(inner) => match inner {
            LcpError::RayTermination { .. } => "Lcp(RayTermination)",
            LcpError::MaxIterationsExceeded { .. } => "Lcp(MaxIterationsExceeded)",
            LcpError::NonFiniteInput => "Lcp(NonFiniteInput)",
        },
        DaeError::UnknownDiodeInput { .. } => "UnknownDiodeInput",
        DaeError::DiodeWithoutParameters { .. } => "DiodeWithoutParameters",
        DaeError::UnknownBlockInput(_) => "UnknownBlockInput",
        DaeError::AlgebraicLoop { .. } => "AlgebraicLoop",
        DaeError::CScript(inner) => match inner {
            cscript_ffi::CScriptError::Load { .. } => "CScript(Load)",
            cscript_ffi::CScriptError::MissingSymbol { .. } => "CScript(MissingSymbol)",
            cscript_ffi::CScriptError::LoadNoCandidate { .. } => "CScript(LoadNoCandidate)",
            cscript_ffi::CScriptError::StateContractNotExported { .. } => {
                "CScript(StateContractNotExported)"
            }
        },
        DaeError::CScriptRequiresCloneForAdaptiveStep { .. } => {
            "CScriptRequiresCloneForAdaptiveStep"
        }
        DaeError::CScriptRequiresNextSampleHitForVariableSampleTime { .. } => {
            "CScriptRequiresNextSampleHitForVariableSampleTime"
        }
        DaeError::CScriptArityMismatch { .. } => "CScriptArityMismatch",
        DaeError::CScriptBuildRecordDisagrees { .. } => "CScriptBuildRecordDisagrees",
        #[cfg(feature = "python")]
        DaeError::PyBlockRequiresNextSampleHitForVariableSampleTime { .. } => {
            "PyBlockRequiresNextSampleHitForVariableSampleTime"
        }
        #[cfg(feature = "python")]
        DaeError::PyBlock(inner) => match inner {
            pyblock_ffi::PyBlockError::Load { .. } => "PyBlock(Load)",
            pyblock_ffi::PyBlockError::MissingFunction { .. } => "PyBlock(MissingFunction)",
            pyblock_ffi::PyBlockError::Exception { .. } => "PyBlock(Exception)",
            pyblock_ffi::PyBlockError::SiblingImportShadowed { .. } => {
                "PyBlock(SiblingImportShadowed)"
            }
            pyblock_ffi::PyBlockError::OutputCount { .. } => "PyBlock(OutputCount)",
        },
        DaeError::PythonSupportNotCompiledIn { .. } => "PythonSupportNotCompiledIn",
        DaeError::Octave(inner) => match inner {
            octave_ffi::OctaveError::NotFound { .. } => "Octave(NotFound)",
            octave_ffi::OctaveError::ProcessExited { .. } => "Octave(ProcessExited)",
            octave_ffi::OctaveError::Runtime { .. } => "Octave(Runtime)",
            octave_ffi::OctaveError::Io { .. } => "Octave(Io)",
        },
        DaeError::OctBlockMissingRequiredFile { .. } => "OctBlockMissingRequiredFile",
        DaeError::OctFunctionResolvesToAnotherFile { .. } => "OctFunctionResolvesToAnotherFile",
        DaeError::OctFunctionFileMissing { .. } => "OctFunctionFileMissing",
        DaeError::OctBlockRequiresNextSampleHitForVariableSampleTime { .. } => {
            "OctBlockRequiresNextSampleHitForVariableSampleTime"
        }
        DaeError::OctBlockDoesNotSupportAdaptiveStep { .. } => "OctBlockDoesNotSupportAdaptiveStep",
        DaeError::AdaptiveStepStalled { .. } => "AdaptiveStepStalled",
        DaeError::GateTargetNotSig2Voltage { .. } => "GateTargetNotSig2Voltage",
        DaeError::SourceNotSig2PhysicalConverter { .. } => "SourceNotSig2PhysicalConverter",
        DaeError::Sig2PhysUsedAsCircuitNode { .. } => "Sig2PhysUsedAsCircuitNode",
        DaeError::DuplicateBlockName(_) => "DuplicateBlockName",
        DaeError::WaveCaptureTooShort { .. } => "WaveCaptureTooShort",
        DaeError::CheckpointFormat(_) => "CheckpointFormat",
        DaeError::CheckpointIo { .. } => "CheckpointIo",
        DaeError::CheckpointDeckMismatch { .. } => "CheckpointDeckMismatch",
        DaeError::CheckpointUnsupportedBlock { .. } => "CheckpointUnsupportedBlock",
        DaeError::BlockInitialConditionLength { .. } => "BlockInitialConditionLength",
        DaeError::VectorSignalNotSupported { .. } => "VectorSignalNotSupported",
        DaeError::VectorSignalSizeMismatch { .. } => "VectorSignalSizeMismatch",
        DaeError::NonFiniteState { .. } => "NonFiniteState",
        DaeError::NonFiniteDrive { .. } => "NonFiniteDrive",
        // The inner variant's own path. A step index is not a kind of failure, and the stderr
        // line a user has been reading since before #187 must not change because a failure now
        // knows when it happened.
        DaeError::AtStep { inner, .. } => variant_path(inner),
    }
}

/// [`Diagnostic::build_warning`]'s answer: not a [`DaeError`], so its own mapper, listed in
/// `scripts/check_diagnostic_codes.py`'s `MAPPERS` so the gate sees the code it raises.
fn build_warning_known() -> Known {
    known("build-warning", nowhere(), no_fields())
}

/// [`Diagnostic::c_script_build_record_unreadable`]'s answer: not a [`DaeError`], so its own
/// mapper, listed in `scripts/check_diagnostic_codes.py`'s `MAPPERS`.
fn c_script_build_record_unreadable_known(block: &str) -> Known {
    known(
        "c-script-build-record-unreadable",
        at_element(block),
        no_fields(),
    )
}

/// [`Diagnostic::oct_function_name_differs`]'s answer: not a [`DaeError`], so its own mapper,
/// listed in `scripts/check_diagnostic_codes.py`'s `MAPPERS`.
fn oct_function_name_differs_known(block: &str) -> Known {
    known("oct-function-name-differs", at_element(block), no_fields())
}

/// [`Diagnostic::sample_period_below_step`]'s answer: its own mapper rather than an arm of
/// `dae_known`, because it is not a [`DaeError`] -- and listed in
/// `scripts/check_diagnostic_codes.py`'s `MAPPERS`, so the gate still sees the code it raises.
fn sample_period_below_step_known(block: &str, ts: f64, dt: f64, step: usize, time: f64) -> Known {
    known(
        "sample-period-below-step",
        at_element(block),
        fields([("ts", json!(ts)), ("dt", json!(dt))]),
    )
    .at_time(time, step)
}

/// [`Diagnostic::non_finite_block_output`]'s answer, for the same reason as
/// [`sample_period_below_step_known`]: not a [`DaeError`], and listed in
/// `scripts/check_diagnostic_codes.py`'s `MAPPERS` so the gate sees the code.
fn non_finite_block_output_known(output: &str, step: usize, time: f64) -> Known {
    let block = output.split_once('[').map_or(output, |(block, _)| block);
    known(
        "non-finite-block-output",
        at_element(block),
        fields([("output", json!(output))]),
    )
    .at_time(time, step)
}

/// [`Diagnostic::duty_out_of_range`]'s answer; in `MAPPERS` like the two above.
fn duty_out_of_range_known(block: &str, duty: f64, bound: f64, step: usize, time: f64) -> Known {
    known(
        "duty-out-of-range",
        at_element(block),
        fields([("duty", json!(duty)), ("bound", json!(bound))]),
    )
    .at_time(time, step)
}

/// [`Diagnostic::table_input_out_of_range`]'s answer; in `MAPPERS` like the two above.
fn table_input_out_of_range_known(
    block: &str,
    x: f64,
    bound: f64,
    index: Option<usize>,
    step: usize,
    time: f64,
) -> Known {
    let mut found = known(
        "table-input-out-of-range",
        at_element(block),
        fields([("x", json!(x)), ("bound", json!(bound))]),
    )
    .at_time(time, step);
    if let Some(i) = index {
        found.fields.insert("index".to_string(), json!(i));
    }
    found
}

/// What one error variant knows about itself. Built in one exhaustive match, so the compiler is
/// what notices a new variant.
struct Known {
    code: &'static str,
    stage: Stage,
    severity: Severity,
    at: Where,
    when: When,
    fields: Map<String, Value>,
}

/// One variant's answer, assembled.
///
/// Every arm goes through this call rather than building the struct inline, because
/// `scripts/check_diagnostic_codes.py` re-derives the vocabulary by reading `known("<code>"` out
/// of this file — see the module doc. A code written any other way is a code the contract is
/// never told about, which is the drift the gate exists to catch.
fn known(code: &'static str, at: Where, fields: Map<String, Value>) -> Known {
    // Stage and severity are the registry's, so each is written down once. A code missing from
    // the registry is caught by `scripts/check-diagnostic-codes.sh` before it ships; were one to
    // reach here anyway, the record still goes out (rule 5: a diagnostic never fails the run),
    // as a `solve` error.
    let (stage, severity) =
        spec_of(code).map_or((Stage::Solve, Severity::Error), |s| (s.stage, s.severity));
    debug_assert!(spec_of(code).is_some(), "'{code}' is not in REGISTRY");
    Known {
        code,
        stage,
        severity,
        at,
        when: When::default(),
        fields,
    }
}

impl Known {
    /// For the one variant that knows when it gave up.
    fn at_time(mut self, time: f64, step: usize) -> Known {
        self.when = When {
            time: Some(time),
            step: Some(step as u64),
        };
        self
    }
}

/// A failure the command line raises itself, before or around the engine (#195).
///
/// The variants are the classes the owner chose rather than one per call site: a consumer
/// branches on the class, and the values are in `fields`. Each variant's code and its English
/// sentence are written together, in one arm of [`UsageError::describe`], so neither can exist
/// without the other, and a new variant with no code is a compile error there.
///
/// Two variants reuse an engine code rather than inventing a second spelling for the same
/// thing: [`UsageError::Parse`] is `parse`, as a netlist the engine cannot read is, and
/// [`UsageError::Io`] is `io`, as a file the engine cannot write is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageError {
    /// An argument that is not a flag this program knows. `before_netlist` is set when it came
    /// first, where the netlist path belongs.
    UnknownFlag { flag: String, before_netlist: bool },
    /// A flag given without its value, or no netlist path at all (`flag` is then `<netlist>`).
    MissingValue { flag: String },
    /// A flag given a value it does not accept. `expected` says what it does accept.
    BadValue {
        flag: String,
        value: String,
        expected: String,
    },
    /// Flags that cannot apply together. `reason` says why, and what to do instead.
    IncompatibleFlags { flags: Vec<String>, reason: String },
    /// An input file named on the command line that could not be read.
    UnreadableFile { path: String, reason: String },
    /// A card or declaration the CLI reads itself (a `kind=rule`, `kind=port`, `kind=measure`)
    /// or a netlist `general-mna` refused. `what` says what was being parsed.
    ///
    /// `line` is the 1-based line of `file` the refusal is about, when the parser said which
    /// (#194): a number beside `reason`, which also says it, so the record's
    /// `where.netlist_line` is filled without reading the sentence. `file` is the netlist or
    /// `--devices` file that was being parsed, when it was one.
    Parse {
        what: String,
        reason: String,
        line: Option<usize>,
        file: Option<String>,
    },
    /// A file that could not be created or written. `action` is what was being done to `path`.
    Io {
        action: String,
        path: String,
        reason: String,
    },
}

impl UsageError {
    /// The code, the record's place and fields, and the sentence, side by side.
    ///
    /// Exhaustive, and read by `scripts/check-diagnostic-codes.sh` like every other mapping.
    pub fn describe(&self) -> (&'static str, Map<String, Value>, String) {
        let found = self.usage_known();
        let message = match self {
            UsageError::UnknownFlag {
                flag,
                before_netlist: true,
            } => format!(
                "unrecognized argument '{flag}', or a flag given before the netlist.\n\
                 The netlist path comes first: general-simulator <netlist> [OPTIONS]\n\
                 Run `general-simulator --help` for the full list."
            ),
            UsageError::UnknownFlag {
                flag,
                before_netlist: false,
            } => format!(
                "unrecognized argument '{flag}'.\n\
                 Run `general-simulator --help` for the full list."
            ),
            UsageError::MissingValue { flag } if flag.starts_with('-') => {
                format!("{flag} needs a value")
            }
            UsageError::MissingValue { flag } => format!(
                "a {flag} is required: general-simulator <netlist> [OPTIONS]\n\
                 Run `general-simulator --help` for the full list."
            ),
            UsageError::BadValue {
                flag,
                value,
                expected,
            } => format!("invalid value '{value}' for {flag}: expected {expected}"),
            UsageError::IncompatibleFlags { flags, reason } => {
                format!("{} cannot be combined: {reason}", flags.join(" and "))
            }
            UsageError::UnreadableFile { path, reason } => format!("reading {path}: {reason}"),
            UsageError::Parse { what, reason, .. } => format!("{what}: {reason}"),
            UsageError::Io {
                action,
                path,
                reason,
            } => format!("{action} {path}: {reason}"),
        };
        (found.code, found.fields, message)
    }

    fn usage_known(&self) -> Known {
        match self {
            UsageError::UnknownFlag { flag, .. } => {
                known("unknown-flag", nowhere(), fields([("flag", json!(flag))]))
            }
            UsageError::MissingValue { flag } => {
                known("missing-value", nowhere(), fields([("flag", json!(flag))]))
            }
            UsageError::BadValue { flag, value, .. } => known(
                "bad-value",
                nowhere(),
                fields([("flag", json!(flag)), ("value", json!(value))]),
            ),
            UsageError::IncompatibleFlags { flags, .. } => known(
                "incompatible-flags",
                nowhere(),
                fields([("flags", json!(flags))]),
            ),
            UsageError::UnreadableFile { path, .. } => known(
                "unreadable-file",
                nowhere(),
                fields([("path", json!(path))]),
            ),
            UsageError::Parse {
                what, line, file, ..
            } => {
                let mut fields = fields([("what", json!(what))]);
                if let Some(file) = file {
                    fields.insert("file".to_string(), json!(file));
                }
                let at = Where {
                    netlist_line: line.map(|line| line as u64),
                    ..Where::default()
                };
                known("parse", at, fields)
            }
            UsageError::Io { path, .. } => known("io", nowhere(), fields([("path", json!(path))])),
        }
    }
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe().2)
    }
}

impl std::error::Error for UsageError {}

impl Diagnostic {
    /// The record for a [`UsageError`]: its code, its fields and its sentence, all from
    /// [`UsageError::describe`]. Stage and severity are the registry's.
    pub fn from_usage_error(error: &UsageError) -> Diagnostic {
        let known = error.usage_known();
        Diagnostic {
            record: record_tag(),
            stage: known.stage,
            code: known.code.to_string(),
            severity: known.severity,
            at: if known.at.is_empty() {
                None
            } else {
                Some(known.at)
            },
            when: None,
            fields: known.fields,
            message: error.describe().2,
            hint: None,
        }
    }
}

/// Every [`DaeError`] variant's code, place, time and fields.
///
/// Exhaustive, and the gate reads this body — see the module doc before restructuring it.
fn dae_known(error: &DaeError) -> Known {
    match error {
        // The line is `general_mna::NetlistError`'s own number (#194), never read back out of
        // the sentence; a hierarchy failure has none, and `where` is omitted.
        DaeError::Parse(error) => known(
            "parse",
            Where {
                netlist_line: error.line.map(|line| line as u64),
                ..Where::default()
            },
            no_fields(),
        ),
        DaeError::Io(_) => known("io", nowhere(), no_fields()),
        // Not a failure: a rule asked the run to end and it ended cleanly, exit code 3, with
        // every file flushed and the results up to the stop readable.
        DaeError::StopRequested => known("stop-requested", nowhere(), no_fields()),
        DaeError::Build(_) => known("build", nowhere(), no_fields()),
        DaeError::InitialCondition(_) => known("initial-condition", nowhere(), no_fields()),
        DaeError::Evaluate(_) => known("evaluate", nowhere(), no_fields()),
        // The column is the only thing a singular matrix knows about *itself*; which step,
        // instant and switch configuration it was reached in comes from `DaeError::AtStep`
        // (see this match's last arm), because the factorisation is handed a matrix and
        // nothing else.
        DaeError::Linear(inner) => known(
            "linear",
            nowhere(),
            fields([("pivot_column", json!(inner.pivot_column))]),
        ),
        // Its own code rather than `linear` (#220): the matrix is not singular, and a consumer
        // branching on `linear` would point the user at a floating node. The column is the
        // same coordinate `linear`'s `pivot_column` is, and `unknown` is its name in the deck;
        // `row` is the working matrix's, after earlier row swaps, so it is kept for whoever
        // debugs the factorisation rather than for a reader of the deck. Step, instant and
        // switch set arrive through `AtStep`.
        DaeError::NonFiniteMatrix {
            column,
            row,
            unknown,
        } => known(
            "non-finite-matrix",
            nowhere(),
            fields([
                ("column", json!(column)),
                ("row", json!(row)),
                ("unknown", json!(unknown)),
            ]),
        ),
        // One code, three reasons. The reason is a field rather than a code of its own because
        // the three share one fix: look at the switch configuration at that instant. Which
        // instant, and which configuration, arrive through `DaeError::AtStep` -- see this
        // match's last arm -- and `lcp_path_fields` adds what the tableau itself knows.
        DaeError::Lcp(inner) => known("lcp", nowhere(), lcp_path_fields(inner)),
        DaeError::UnknownDiodeInput { name, line } => known(
            "unknown-diode-input",
            at_element_line(name, *line),
            no_fields(),
        ),
        DaeError::DiodeWithoutParameters { element, line } => known(
            "diode-without-parameters",
            at_element_line(element, *line),
            no_fields(),
        ),
        // The name is in `fields`, not in `where`: it does not name anything in this netlist,
        // which is the whole complaint. A `where.element` a consumer could not find would look
        // like a lookup failure of its own.
        DaeError::UnknownBlockInput(name) => known(
            "unknown-block-input",
            nowhere(),
            fields([("input", json!(name))]),
        ),
        DaeError::AlgebraicLoop { cycle } => known(
            "algebraic-loop",
            cycle.first().map(|b| at_element(b)).unwrap_or_default(),
            fields([("cycle", json!(cycle))]),
        ),
        DaeError::CScript(inner) => known("c-script", nowhere(), cscript_fields(inner)),
        DaeError::CScriptRequiresCloneForAdaptiveStep { block_name } => known(
            "c-script-requires-clone-for-adaptive-step",
            at_element(block_name),
            no_fields(),
        ),
        DaeError::CScriptRequiresNextSampleHitForVariableSampleTime { block_name } => known(
            "c-script-requires-next-sample-hit-for-variable-sample-time",
            at_element(block_name),
            no_fields(),
        ),
        DaeError::CScriptBuildRecordDisagrees {
            block_name,
            artifact,
            ..
        } => known(
            "c-script-build-record-disagrees",
            at_element(block_name),
            fields([("artifact", json!(artifact.display().to_string()))]),
        ),
        DaeError::CScriptArityMismatch {
            block_name,
            declared_inputs,
            declared_outputs,
            netlist_inputs,
            netlist_outputs,
        } => {
            // A side the library declined to declare is **omitted**, never sent as a zero or a
            // null: zero inputs is a real arity a C block can have (rule 3).
            let mut f = fields([
                ("netlist_inputs", json!(netlist_inputs)),
                ("netlist_outputs", json!(netlist_outputs)),
            ]);
            if let Some(n) = declared_inputs {
                f.insert("declared_inputs".to_string(), json!(n));
            }
            if let Some(n) = declared_outputs {
                f.insert("declared_outputs".to_string(), json!(n));
            }
            known("c-script-arity-mismatch", at_element(block_name), f)
        }
        #[cfg(feature = "python")]
        DaeError::PyBlockRequiresNextSampleHitForVariableSampleTime { block_name } => known(
            "py-block-requires-next-sample-hit-for-variable-sample-time",
            at_element(block_name),
            no_fields(),
        ),
        // A count mismatch knows its block and both numbers (#275); every other Python failure
        // is located by its traceback instead.
        #[cfg(feature = "python")]
        DaeError::PyBlock(pyblock_ffi::PyBlockError::OutputCount {
            block,
            function,
            declared,
            returned,
            ..
        }) => known(
            "py-block",
            block.as_deref().map_or_else(nowhere, at_element),
            fields([
                ("reason", json!("output-count")),
                ("function", json!(function)),
                ("declared", json!(declared)),
                ("returned", json!(returned)),
            ]),
        ),
        #[cfg(feature = "python")]
        DaeError::PyBlock(inner) => known(
            "py-block",
            nowhere(),
            fields([("reason", json!(pyblock_reason(inner)))]),
        ),
        DaeError::PythonSupportNotCompiledIn { block_name } => known(
            "python-support-not-compiled-in",
            at_element(block_name),
            no_fields(),
        ),
        DaeError::Octave(inner) => known(
            "octave",
            nowhere(),
            fields([("reason", json!(octave_reason(inner)))]),
        ),
        DaeError::OctBlockMissingRequiredFile {
            block_name,
            expected_path,
        } => known(
            "oct-block-missing-required-file",
            at_element(block_name),
            fields([("expected_path", path(expected_path))]),
        ),
        DaeError::OctFunctionResolvesToAnotherFile {
            block_name,
            declared,
            resolved,
        } => known(
            "oct-function-resolves-to-another-file",
            at_element(block_name),
            fields([("declared", path(declared)), ("resolved", json!(resolved))]),
        ),
        DaeError::OctFunctionFileMissing {
            block_name,
            path: p,
        } => known(
            "oct-function-file-missing",
            at_element(block_name),
            fields([("path", path(p))]),
        ),
        DaeError::OctBlockRequiresNextSampleHitForVariableSampleTime { block_name } => known(
            "oct-block-requires-next-sample-hit-for-variable-sample-time",
            at_element(block_name),
            no_fields(),
        ),
        DaeError::OctBlockDoesNotSupportAdaptiveStep { block_name } => known(
            "oct-block-does-not-support-adaptive-step",
            at_element(block_name),
            no_fields(),
        ),
        // The one variant that knows when it gave up, so the one with a populated `when`.
        DaeError::AdaptiveStepStalled {
            steps_taken,
            t_reached,
            t_final,
        } => known(
            "adaptive-step-stalled",
            nowhere(),
            fields([
                ("steps_taken", json!(steps_taken)),
                ("t_reached", json!(t_reached)),
                ("t_final", json!(t_final)),
            ]),
        )
        .at_time(*t_reached, *steps_taken),
        // `where.element` is the switch, because that is the element line a reader has to edit;
        // the block it wrongly names is a field.
        DaeError::GateTargetNotSig2Voltage {
            gate,
            block,
            found_kind,
        } => known(
            "gate-target-not-sig2-voltage",
            at_element(gate),
            fields([("block", json!(block)), ("found_kind", json!(found_kind))]),
        ),
        DaeError::SourceNotSig2PhysicalConverter {
            source,
            block,
            expected_kind,
            found_kind,
        } => known(
            "source-not-sig2-physical-converter",
            at_element(source),
            fields([
                ("block", json!(block)),
                ("expected_kind", json!(expected_kind)),
                ("found_kind", json!(found_kind)),
            ]),
        ),
        // Both halves of rule 2's netlist vocabulary at once: the element line that wires it and
        // the node token it wired.
        DaeError::Sig2PhysUsedAsCircuitNode {
            block,
            element,
            node,
        } => known(
            "sig2phys-used-as-circuit-node",
            Where {
                element: Some(element.clone()),
                net: Some(node.clone()),
                ..Where::default()
            },
            fields([("block", json!(block))]),
        ),
        DaeError::DuplicateBlockName(name) => {
            known("duplicate-block-name", at_element(name), no_fields())
        }
        // `covered` and `t_final` are the variant's own field names, kept: `fields` carries the
        // producer's vocabulary, and renaming them here would invent a second one.
        DaeError::WaveCaptureTooShort {
            block,
            source,
            covered,
            t_final,
        } => known(
            "wave-capture-too-short",
            at_element(block),
            fields([
                ("source", json!(source)),
                ("covered", json!(covered)),
                ("t_final", json!(t_final)),
            ]),
        ),
        DaeError::CheckpointFormat(_) => known("checkpoint-format", nowhere(), no_fields()),
        DaeError::CheckpointIo { path: p, .. } => {
            known("checkpoint-io", nowhere(), fields([("path", path(p))]))
        }
        // Both lists, not their lengths: the usual cause is an edited netlist, and a consumer
        // that can diff the two can say which unknown appeared or went.
        DaeError::CheckpointDeckMismatch {
            unknowns_in_checkpoint,
            unknowns_in_deck,
        } => known(
            "checkpoint-deck-mismatch",
            nowhere(),
            fields([
                ("unknowns_in_checkpoint", json!(unknowns_in_checkpoint)),
                ("unknowns_in_deck", json!(unknowns_in_deck)),
            ]),
        ),
        DaeError::CheckpointUnsupportedBlock { block, kind } => known(
            "checkpoint-unsupported-block",
            at_element(block),
            fields([("kind", json!(kind))]),
        ),
        DaeError::BlockInitialConditionLength {
            block,
            expected,
            got,
        } => known(
            "block-initial-condition-length",
            at_element(block),
            fields([("expected", json!(expected)), ("got", json!(got))]),
        ),
        DaeError::VectorSignalNotSupported { block } => known(
            "vector-signal-not-supported",
            at_element(block),
            no_fields(),
        ),
        DaeError::VectorSignalSizeMismatch {
            block,
            expected,
            got,
        } => known(
            "vector-signal-size-mismatch",
            at_element(block),
            fields([("expected", json!(expected)), ("got", json!(got))]),
        ),
        // The unknowns by the deck's own names, and not their values: a `NaN` is not a JSON
        // number, and which of `NaN` or infinity it was says nothing a reader can act on that
        // the names do not (#199). The step, instant and switch set arrive through `AtStep`.
        // The block output's own code: the cause is the block's value, not the solve (#273).
        // `where.element` is the block that produced it, as for the CLI's own record of a
        // non-finite output that feeds nothing physical; `fields.converter` adds which
        // `sig2phys` carried it into the circuit.
        DaeError::NonFiniteDrive { converter, input } => {
            let block = input.strip_prefix("prev:").unwrap_or(input);
            known(
                "non-finite-block-output",
                at_element(block),
                fields([("output", json!(input)), ("converter", json!(converter))]),
            )
        }
        DaeError::NonFiniteState { unknowns } => known(
            "non-finite-state",
            nowhere(),
            fields([("unknowns", json!(unknowns))]),
        ),
        // The located form of another failure: the inner variant answers *what*, and this arm
        // fills in *when* and *in which configuration*. It raises no code of its own -- a
        // consumer still branches on `lcp` or `linear` -- which is why the vocabulary this
        // file declares did not change when #187 populated `when` (general-simulator#187).
        DaeError::AtStep { at, inner } => {
            let mut known = dae_known(inner);
            known.when = When {
                time: Some(at.time),
                step: Some(at.step as u64),
            };
            for (key, value) in switch_fields(&at.switches) {
                known.fields.insert(key, value);
            }
            known
        }
    }
}

/// The switch configuration a step failed in, as the record's own fields.
///
/// Three keys, and all three omitted when no device's state is known -- which is the first step
/// of a run, or a run with no piecewise-linear device in it. An empty `conducting` beside a
/// non-empty configuration says the producer looked and nothing was conducting; no key at all
/// says it does not know, and those are different answers (rule 3).
///
/// `gated_on` is a *subset* of `conducting`, carried separately because the two halves are known
/// to different standards: a gate command is exact for the failing step, while a diode's segment
/// is the one the previous accepted step resolved -- this step's own segments are what failed to
/// be resolved. See [`crate::SwitchConfiguration`].
fn switch_fields(switches: &SwitchConfiguration) -> Map<String, Value> {
    if switches.is_empty() {
        return no_fields();
    }
    let mut f = fields([
        ("conducting", json!(switches.conducting())),
        ("blocking", json!(switches.blocking())),
    ]);
    let gated_on = switches.gated_on();
    if !gated_on.is_empty() {
        f.insert("gated_on".to_string(), json!(gated_on));
    }
    f
}

/// Which of Lemke's three outcomes, in the record's own kebab spelling.
///
/// Exhaustive over this repository's own `LcpError`, so a fourth outcome is a compile error
/// here. A `reason` rather than a code because the three share a fix; see `dae_known`.
fn lcp_reason(error: &LcpError) -> &'static str {
    match error {
        LcpError::RayTermination { .. } => "ray-termination",
        LcpError::MaxIterationsExceeded { .. } => "max-iterations-exceeded",
        LcpError::NonFiniteInput => "non-finite-input",
    }
}

/// What Lemke's path knows about where it stopped, as the record's own fields.
///
/// `pivots` is how far along the almost-complementary path the solver got, counting the `z0`
/// drive-in pivot; `configuration_changed` says whether any device had left the all-blocking
/// configuration the path starts from when it gave up — the difference between a complaint
/// about the deck and a complaint about this instant. Both are **omitted** for a non-finite
/// input, which is rejected before a single pivot: zero pivots there would read as a path that
/// ran and got nowhere rather than one that never started (rule 3).
fn lcp_path_fields(error: &LcpError) -> Map<String, Value> {
    let mut f = fields([("reason", json!(lcp_reason(error)))]);
    match error {
        LcpError::RayTermination {
            pivots,
            configuration_changed,
        } => {
            f.insert("pivots".to_string(), json!(pivots));
            f.insert(
                "configuration_changed".to_string(),
                json!(configuration_changed),
            );
        }
        LcpError::MaxIterationsExceeded { pivots } => {
            f.insert("pivots".to_string(), json!(pivots));
        }
        LcpError::NonFiniteInput => {}
    }
    f
}

/// A C block's failure, as the fields the record carries for it.
///
/// `reason` is the variant, which is what the one grep in `doc-verify` wanted from the `Debug`
/// output; the library and the symbol are what a reader needs beside it. The loader's own
/// message is not repeated here -- it is already the whole of `message`.
fn cscript_fields(error: &cscript_ffi::CScriptError) -> Map<String, Value> {
    match error {
        cscript_ffi::CScriptError::Load { path: p, .. } => {
            fields([("reason", json!("load")), ("library", path(p))])
        }
        cscript_ffi::CScriptError::MissingSymbol {
            path: p, symbol, ..
        } => fields([
            ("reason", json!("missing-symbol")),
            ("library", path(p)),
            ("symbol", json!(symbol)),
        ]),
        cscript_ffi::CScriptError::LoadNoCandidate { declared, attempts } => fields([
            ("reason", json!("load-no-candidate")),
            ("declared", path(declared)),
            (
                "candidates",
                json!(attempts
                    .iter()
                    .map(|(candidate, _)| candidate.display().to_string())
                    .collect::<Vec<_>>()),
            ),
        ]),
        cscript_ffi::CScriptError::StateContractNotExported { path: p } => fields([
            ("reason", json!("state-contract-not-exported")),
            ("library", path(p)),
        ]),
    }
}

/// Which of Octave's four failures. The file and line of a runtime error arrive separately,
/// through [`DaeError::code_location`].
fn octave_reason(error: &octave_ffi::OctaveError) -> &'static str {
    match error {
        octave_ffi::OctaveError::NotFound { .. } => "not-found",
        octave_ffi::OctaveError::ProcessExited { .. } => "process-exited",
        octave_ffi::OctaveError::Runtime { .. } => "runtime",
        octave_ffi::OctaveError::Io { .. } => "io",
    }
}

/// Which of a Python block's four failures. As with Octave, the traceback's file, line and
/// function arrive through [`DaeError::code_location`].
#[cfg(feature = "python")]
fn pyblock_reason(error: &pyblock_ffi::PyBlockError) -> &'static str {
    match error {
        pyblock_ffi::PyBlockError::Load { .. } => "load",
        pyblock_ffi::PyBlockError::MissingFunction { .. } => "missing-function",
        pyblock_ffi::PyBlockError::Exception { .. } => "exception",
        pyblock_ffi::PyBlockError::SiblingImportShadowed { .. } => "sibling-import-shadowed",
        pyblock_ffi::PyBlockError::OutputCount { .. } => "output-count",
    }
}

/// Rule 3: a producer that knows no place says so by sending no `where` at all.
fn nowhere() -> Where {
    Where::default()
}

/// The engine's half of rule 2: a name on an element line, or a `kind=` block's own name.
fn at_element(element: &str) -> Where {
    Where {
        element: Some(element.to_string()),
        ..Where::default()
    }
}

/// [`at_element`], with the netlist line when the producer knew it.
fn at_element_line(element: &str, line: Option<usize>) -> Where {
    Where {
        element: Some(element.to_string()),
        netlist_line: line.map(|line| line as u64),
        ..Where::default()
    }
}

fn path(value: &std::path::Path) -> Value {
    json!(value.display().to_string())
}

fn fields<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

fn no_fields() -> Map<String, Value> {
    Map::new()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::linsolve::SingularMatrix;
    use crate::SolveLocation;

    #[test]
    fn the_committed_codes_file_is_the_registry() {
        // The drift check (#195): `docs/contract/solve-codes.json` is generated from REGISTRY,
        // and a hand edit to either side fails here. Compared as JSON values, so key order (which
        // depends on serde_json's features in the build) does not matter.
        let committed: Value =
            serde_json::from_str(include_str!("../../../docs/contract/solve-codes.json"))
                .expect("the committed codes file is JSON");
        assert!(
            committed == contract(),
            "docs/contract/solve-codes.json differs from REGISTRY; regenerate it with \
             `cargo run -p dae-runtime --example write-codes-json`"
        );
    }

    #[test]
    fn no_code_is_registered_twice_and_the_registry_is_in_code_order() {
        let codes: Vec<&str> = REGISTRY.iter().map(|s| s.code).collect();
        let mut sorted = codes.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(codes, sorted);
    }

    #[test]
    fn a_usage_error_carries_its_class_its_fields_and_its_sentence() {
        let error = UsageError::BadValue {
            flag: "--format".into(),
            value: "yaml".into(),
            expected: "csv, raw or samples".into(),
        };
        let d = Diagnostic::from_usage_error(&error);
        assert_eq!(d.code, "bad-value");
        assert_eq!(d.stage, Stage::Usage);
        assert_eq!(d.severity, Severity::Error);
        assert_eq!(d.fields["flag"], "--format");
        assert_eq!(d.fields["value"], "yaml");
        assert_eq!(
            d.message,
            "invalid value 'yaml' for --format: expected csv, raw or samples"
        );
        assert_eq!(d.message, error.to_string());

        let unreadable = Diagnostic::from_usage_error(&UsageError::UnreadableFile {
            path: "deck.cir".into(),
            reason: "No such file or directory".into(),
        });
        assert_eq!(
            (unreadable.code.as_str(), unreadable.stage),
            ("unreadable-file", Stage::Io)
        );
        let parse = Diagnostic::from_usage_error(&UsageError::Parse {
            what: "parsing kind=rule cards".into(),
            reason: "line 3: ...".into(),
            line: Some(3),
            file: Some("deck.cir".into()),
        });
        assert_eq!((parse.code.as_str(), parse.stage), ("parse", Stage::Parse));
        // #194: the line is the parser's number, not one read back out of `reason`.
        assert_eq!(parse.at.as_ref().and_then(|at| at.netlist_line), Some(3));
        assert_eq!(parse.fields["file"], json!("deck.cir"));
    }

    #[test]
    fn a_failure_carries_its_fields_not_only_its_code() {
        let e = DaeError::VectorSignalSizeMismatch {
            block: "BAD".to_string(),
            expected: 2,
            got: 3,
        };
        let d = Diagnostic::from_dae_error(&e);
        assert_eq!(d.record, RECORD);
        assert_eq!(d.stage, Stage::Solve);
        assert_eq!(d.code, "vector-signal-size-mismatch");
        assert_eq!(d.severity, Severity::Error);
        assert_eq!(d.at.as_ref().unwrap().element.as_deref(), Some("BAD"));
        assert_eq!(d.fields["expected"], json!(2));
        assert_eq!(d.fields["got"], json!(3));
        // The message is the error's own, unchanged: rewording it is not a breaking change,
        // and nothing above came out of it.
        assert_eq!(d.message, e.to_string());
    }

    /// A ray termination with no step attached: raised outside any transient step, which is
    /// what a single `solve_dc` operating point is.
    fn unlocated_ray_termination() -> DaeError {
        DaeError::Lcp(LcpError::RayTermination {
            pivots: 1,
            configuration_changed: false,
        })
    }

    /// The configuration of the issue's own example: two ideal switches conducting at once,
    /// with one ordinary diode blocking beside them.
    fn two_switches_conducting() -> SwitchConfiguration {
        SwitchConfiguration::of(
            &BTreeMap::from([
                ("DSW1".to_string(), crate::GateState::On),
                ("DSW2".to_string(), crate::GateState::On),
            ]),
            &BTreeMap::from([(
                "D3".to_string(),
                pwl_devices::IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0),
            )]),
            &Some(vec![crate::Segment::Leakage]),
            &BTreeMap::from([("D3".to_string(), 0.0)]),
        )
    }

    #[test]
    fn what_this_producer_does_not_know_is_omitted_not_nulled() {
        let d = Diagnostic::from_dae_error(&unlocated_ray_termination());
        let value = serde_json::to_value(&d).unwrap();
        // Rule 3: this failure happened outside any step, so it knows no time, no step and no
        // element, and says none of the three rather than saying zero. What it does know about
        // itself -- how far Lemke's path got -- it reports.
        assert!(value.get("where").is_none(), "{value}");
        assert!(value.get("when").is_none(), "{value}");
        assert!(value.get("hint").is_none(), "{value}");
        assert_eq!(
            value["fields"],
            json!({"reason": "ray-termination", "pivots": 1, "configuration_changed": false})
        );
        assert_eq!(value["stage"], json!("solve"));
    }

    #[test]
    fn a_located_failure_says_which_step_which_instant_and_which_switches() {
        // The record #187 exists for, and the one gsim-core's own
        // `fixtures/solve-lcp-ray-termination.json` records.
        let d = Diagnostic::from_dae_error(
            &DaeError::Lcp(LcpError::RayTermination {
                pivots: 7,
                configuration_changed: true,
            })
            .at_step(SolveLocation::in_configuration(
                4999,
                4.9992e-4,
                two_switches_conducting(),
            )),
        );
        let value = serde_json::to_value(&d).unwrap();
        assert_eq!(value["code"], json!("lcp"), "the inner code, unchanged");
        assert_eq!(value["when"], json!({"time": 4.9992e-4, "step": 4999}));
        assert_eq!(
            value["fields"],
            json!({
                "reason": "ray-termination",
                "pivots": 7,
                "configuration_changed": true,
                "conducting": ["DSW1", "DSW2"],
                "blocking": ["D3"],
                "gated_on": ["DSW1", "DSW2"],
            })
        );
        // Still nowhere: an LCP is about every device at once, so naming one element would be
        // picking a culprit the tableau never identified.
        assert!(value.get("where").is_none(), "{value}");
    }

    #[test]
    fn a_located_failure_keeps_the_inner_code_and_the_inner_variant_path() {
        let located = DaeError::Linear(SingularMatrix { pivot_column: 1 })
            .at_step(SolveLocation::at(4999, 5e-4));
        assert_eq!(
            variant_path(&located),
            "Linear",
            "a step index is not a kind of failure, so the stderr line does not change"
        );
        assert_eq!(Diagnostic::from_dae_error(&located).code, "linear");
    }

    #[test]
    fn a_located_failure_with_no_known_configuration_still_says_when() {
        // A block that threw on the first step of a run: the instant is known, the segments
        // are not, and the gates are what the failing block was about to decide.
        let d = Diagnostic::from_dae_error(
            &DaeError::UnknownBlockInput("CTRL".to_string()).at_step(SolveLocation::at(0, 1e-7)),
        );
        let value = serde_json::to_value(&d).unwrap();
        assert_eq!(value["when"], json!({"time": 1e-7, "step": 0}));
        assert_eq!(
            value["fields"],
            json!({"input": "CTRL"}),
            "no empty conducting/blocking lists: an empty list claims the producer looked"
        );
    }

    #[test]
    fn a_configuration_with_no_gated_switch_in_it_omits_that_key() {
        let configuration = SwitchConfiguration::of(
            &BTreeMap::new(),
            &BTreeMap::from([(
                "D1".to_string(),
                pwl_devices::IdealDiode::new(0.0, -1e4, 0.0, 0.7, 1.0),
            )]),
            &Some(vec![crate::Segment::Forward]),
            &BTreeMap::from([("D1".to_string(), 1.0)]),
        );
        let fields = switch_fields(&configuration);
        assert_eq!(fields["conducting"], json!(["D1"]));
        assert_eq!(
            fields["blocking"],
            json!([] as [&str; 0]),
            "an empty side of a configuration that was read is a real answer"
        );
        assert!(!fields.contains_key("gated_on"), "{fields:?}");
    }

    #[test]
    fn a_clean_stop_is_never_given_a_step() {
        // Every transient loop in this crate recognises `StopRequested` by variant in order to
        // leave normally and still write its final checkpoint. Wrapping it would turn a clean
        // stop into an abort.
        let stopped = DaeError::StopRequested.at_step(SolveLocation::at(10, 1e-6));
        assert_eq!(stopped, DaeError::StopRequested);
    }

    #[test]
    fn the_innermost_step_wins_when_a_failure_is_located_twice() {
        // An adaptive run: the attempt that failed is at a trial `dt` the accepted-step loop
        // outside it knows nothing about, so the location nearest the failure is the true one.
        let located = unlocated_ray_termination()
            .at_step(SolveLocation::at(4999, 4.9992e-4))
            .at_step(SolveLocation::at(5000, 5.1e-4));
        let when = Diagnostic::from_dae_error(&located).when.unwrap();
        assert_eq!((when.step, when.time), (Some(4999), Some(4.9992e-4)));
    }

    #[test]
    fn a_failure_with_nothing_to_add_still_has_no_empty_objects_in_it() {
        let d = Diagnostic::from_dae_error(&DaeError::Parse("line 3: nope".to_string().into()));
        let value = serde_json::to_value(&d).unwrap();
        assert_eq!(value["stage"], json!("parse"));
        assert_eq!(value["code"], json!("parse"));
        assert!(
            value.get("fields").is_none(),
            "an empty map claims the producer looked and found nothing: {value}"
        );
        assert!(value.get("where").is_none(), "{value}");
    }

    #[test]
    fn the_one_variant_that_knows_when_says_when() {
        let d = Diagnostic::from_dae_error(&DaeError::AdaptiveStepStalled {
            steps_taken: 4999,
            t_reached: 4.9992e-4,
            t_final: 2e-3,
        });
        let when = d.when.as_ref().expect("this variant knows its own time");
        assert_eq!(when.step, Some(4999));
        assert_eq!(when.time, Some(4.9992e-4));
    }

    /// Every variant that has advice, one of each (#196).
    fn advised() -> Vec<DaeError> {
        vec![
            DaeError::NonFiniteMatrix {
                column: 2,
                row: 3,
                unknown: "V(m)".to_string(),
            },
            DaeError::AlgebraicLoop {
                cycle: vec!["A".to_string(), "B".to_string(), "A".to_string()],
            },
            DaeError::CScriptRequiresCloneForAdaptiveStep {
                block_name: "CTRL".to_string(),
            },
            DaeError::PythonSupportNotCompiledIn {
                block_name: "PY".to_string(),
            },
            DaeError::OctBlockDoesNotSupportAdaptiveStep {
                block_name: "OCT".to_string(),
            },
            DaeError::AdaptiveStepStalled {
                steps_taken: 4999,
                t_reached: 4.9992e-4,
                t_final: 2e-3,
            },
            DaeError::GateTargetNotSig2Voltage {
                gate: "PWM".to_string(),
                block: "PWM".to_string(),
                found_kind: "pwm",
            },
            DaeError::SourceNotSig2PhysicalConverter {
                source: "V1".to_string(),
                block: "G".to_string(),
                expected_kind: "sig2phys",
                found_kind: "gain",
            },
            DaeError::Sig2PhysUsedAsCircuitNode {
                block: "VDRV".to_string(),
                element: "R1".to_string(),
                node: "vdrv".to_string(),
            },
            DaeError::WaveCaptureTooShort {
                block: "SCOPE".to_string(),
                source: "capture.csv".to_string(),
                covered: 1e-3,
                t_final: 2e-3,
            },
            DaeError::CheckpointDeckMismatch {
                unknowns_in_checkpoint: vec!["V(a)".to_string()],
                unknowns_in_deck: vec!["V(a)".to_string(), "V(b)".to_string()],
            },
        ]
    }

    /// #196: the advice is in `hint`, the fact in `message`, and a person reading the error's
    /// `Display` still reads both, in that order.
    #[test]
    fn advice_is_in_hint_and_the_message_is_the_fact() {
        for error in advised() {
            let d = Diagnostic::from_dae_error(&error);
            let hint = d
                .hint
                .clone()
                .unwrap_or_else(|| panic!("no hint for {error:?}"));
            assert!(!hint.trim().is_empty(), "{error:?}");
            assert!(!d.message.contains(&hint), "{error:?}: {}", d.message);
            assert_eq!(
                error.to_string(),
                format!("{}. {hint}", d.message),
                "{error:?}"
            );
            // A statement and an instruction, each reading on its own.
            assert!(hint.starts_with(char::is_uppercase), "{hint}");
            assert!(
                !hint.ends_with('.') && !d.message.ends_with('.'),
                "{error:?}"
            );
            for imperative in [
                "Run with",
                "Insert a",
                "Build one",
                "Shorten",
                "Resume from",
            ] {
                assert!(!d.message.contains(imperative), "{error:?}: {}", d.message);
            }
        }
    }

    /// A located failure carries its inner error's hint, and the location stays with the fact.
    #[test]
    fn a_located_failure_keeps_its_hint() {
        let error = DaeError::NonFiniteMatrix {
            column: 2,
            row: 3,
            unknown: "V(m)".to_string(),
        }
        .at_step(SolveLocation::at(4, 1e-6));
        let d = Diagnostic::from_dae_error(&error);
        assert_eq!(
            d.hint.as_deref(),
            Some("Give that resistance a small finite value instead")
        );
        assert!(
            d.message.ends_with("-- at t = 1 us, step 4"),
            "{}",
            d.message
        );
    }

    /// Rule 3: a variant with nothing to advise omits `hint` rather than sending `""`.
    #[test]
    fn nothing_to_advise_omits_hint() {
        for error in [
            DaeError::Linear(SingularMatrix { pivot_column: 7 }),
            DaeError::StopRequested,
            DaeError::DuplicateBlockName("A".to_string()),
        ] {
            let value = serde_json::to_value(Diagnostic::from_dae_error(&error)).unwrap();
            assert!(value.get("hint").is_none(), "{value}");
            assert_eq!(value["message"], json!(error.to_string()));
        }
    }

    #[test]
    fn a_clean_stop_is_a_warning_not_an_error() {
        let d = Diagnostic::from_dae_error(&DaeError::StopRequested);
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(d.code, "stop-requested");
    }

    #[test]
    fn a_block_faster_than_the_step_is_a_located_warning_naming_both_numbers() {
        let d = Diagnostic::sample_period_below_step("CTRL", 1e-6, 1e-5, 0, 1e-5);
        assert_eq!(d.code, crate::SAMPLE_PERIOD_BELOW_STEP);
        assert_eq!(d.stage, Stage::Solve);
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(
            d.at.as_ref().and_then(|w| w.element.as_deref()),
            Some("CTRL")
        );
        let when = d.when.as_ref().expect("it happened at a step");
        assert_eq!((when.step, when.time), (Some(0), Some(1e-5)));
        assert_eq!(d.fields["ts"], json!(1e-6));
        assert_eq!(d.fields["dt"], json!(1e-5));
        assert!(d.message.contains("10x slower"), "{}", d.message);
    }

    #[test]
    fn a_duty_out_of_range_is_a_located_warning_naming_the_duty_and_the_bound() {
        let d = Diagnostic::duty_out_of_range("PWM1", 1.4, 1.0, 7, 8e-5);
        assert_eq!(d.code, "duty-out-of-range");
        assert_eq!(d.stage, Stage::Solve);
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(
            d.at.as_ref().and_then(|w| w.element.as_deref()),
            Some("PWM1")
        );
        let when = d.when.as_ref().expect("it happened at a step");
        assert_eq!((when.step, when.time), (Some(7), Some(8e-5)));
        assert_eq!(d.fields["duty"], json!(1.4));
        assert_eq!(d.fields["bound"], json!(1.0));
        assert!(d.message.contains("held on"), "{}", d.message);
        let low = Diagnostic::duty_out_of_range("PWM1", -0.2, 0.0, 0, 1e-5);
        assert!(low.message.contains("held off"), "{}", low.message);
    }

    #[test]
    fn a_table_read_out_of_range_names_the_side_and_only_a_vector_names_an_index() {
        let above = Diagnostic::table_input_out_of_range("TBL", 4.0, 3.5, None, 3, 4e-5);
        assert_eq!(above.code, "table-input-out-of-range");
        assert_eq!(above.severity, Severity::Warning);
        assert_eq!(above.fields["x"], json!(4.0));
        assert_eq!(above.fields["bound"], json!(3.5));
        assert!(!above.fields.contains_key("index"));
        assert!(
            above.message.contains("above its last point"),
            "{}",
            above.message
        );
        let below = Diagnostic::table_input_out_of_range("TBL", -1.0, 0.0, Some(2), 0, 1e-5);
        assert_eq!(below.fields["index"], json!(2));
        assert!(
            below.message.contains("below its first point"),
            "{}",
            below.message
        );
        assert!(below.message.contains("(element 2)"), "{}", below.message);
    }

    #[test]
    fn a_non_finite_block_output_is_a_located_error_naming_the_block_and_the_column() {
        let d = Diagnostic::non_finite_block_output("ABC[2]", 499, 5e-4);
        assert_eq!(d.code, "non-finite-block-output");
        assert_eq!(d.stage, Stage::Solve);
        assert_eq!(d.severity, Severity::Error);
        // The block the deck declares, not the column: `where` is about the netlist.
        assert_eq!(
            d.at.as_ref().and_then(|w| w.element.as_deref()),
            Some("ABC")
        );
        assert_eq!(d.fields["output"], json!("ABC[2]"));
        assert!(
            !d.fields.contains_key("value"),
            "a NaN is not a JSON number"
        );
        let when = d.when.as_ref().expect("it happened at a step");
        assert_eq!((when.step, when.time), (Some(499), Some(5e-4)));
        assert_eq!(
            d.message,
            "abandoned at step 499 (t = 500 us): 'ABC[2]' is not a finite number. Nothing in \
             the waveform after this point means anything."
        );
    }

    #[test]
    fn the_record_field_order_is_the_contracts_order() {
        let d = Diagnostic::from_dae_error(&DaeError::Sig2PhysUsedAsCircuitNode {
            block: "VDRV".to_string(),
            element: "R1".to_string(),
            node: "vdrv".to_string(),
        });
        let line = d.to_json_line();
        let order: Vec<&str> = [
            "record", "stage", "code", "severity", "where", "fields", "message",
        ]
        .into_iter()
        .collect();
        let mut last = 0;
        for key in order {
            let at = line
                .find(&format!("\"{key}\":"))
                .unwrap_or_else(|| panic!("{key} missing from {line}"));
            assert!(at > last, "{key} is out of the contract's order in {line}");
            last = at;
        }
        // Rule 2's netlist half, both parts.
        assert!(
            line.contains(r#""where":{"net":"vdrv","element":"R1"}"#),
            "{line}"
        );
    }

    #[test]
    fn a_singular_matrix_on_its_own_reports_the_only_thing_it_knows() {
        // The factorisation is handed a matrix and nothing else, so this is the whole of what
        // the variant knows. The step and the configuration come from `at_step`, which is what
        // the test above checks.
        let d = Diagnostic::from_dae_error(&DaeError::Linear(SingularMatrix { pivot_column: 7 }));
        assert_eq!(d.code, "linear");
        assert_eq!(d.fields["pivot_column"], json!(7));
        assert!(
            d.when.is_none(),
            "no step was attached, so there is no instant to report"
        );
    }

    #[test]
    fn a_non_finite_matrix_entry_is_its_own_code_and_names_its_unknown() {
        // Not `linear` (#220): a consumer branching on that code would send the user looking
        // for a floating node in a circuit whose matrix holds an infinite conductance.
        let error = DaeError::NonFiniteMatrix {
            column: 2,
            row: 3,
            unknown: "V(m)".to_string(),
        };
        let d = Diagnostic::from_dae_error(&error);
        assert_eq!(d.code, "non-finite-matrix");
        assert_eq!(d.fields["column"], json!(2));
        assert_eq!(d.fields["row"], json!(3));
        assert_eq!(d.fields["unknown"], json!("V(m)"));
        assert_eq!(variant_path(&error), "NonFiniteMatrix");
        assert!(d.when.is_none());
    }

    #[test]
    fn a_variant_path_is_a_mapping_not_a_debug_scrape() {
        assert_eq!(
            variant_path(&DaeError::CScript(
                cscript_ffi::CScriptError::MissingSymbol {
                    path: "./partial_state.so".into(),
                    symbol: "cscript_state_read",
                    message: "nope".to_string(),
                }
            )),
            "CScript(MissingSymbol)"
        );
        assert_eq!(
            variant_path(&unlocated_ray_termination()),
            "Lcp(RayTermination)"
        );
        assert_eq!(
            variant_path(&DaeError::Parse("x".to_string().into())),
            "Parse",
            "a bare-string variant has no inner name worth printing"
        );
    }

    #[test]
    fn a_c_block_names_its_library_and_its_symbol() {
        let d = Diagnostic::from_dae_error(&DaeError::CScript(
            cscript_ffi::CScriptError::MissingSymbol {
                path: "./partial_state.so".into(),
                symbol: "cscript_state_read",
                message: "nope".to_string(),
            },
        ));
        assert_eq!(d.code, "c-script");
        assert_eq!(d.fields["reason"], json!("missing-symbol"));
        assert_eq!(d.fields["symbol"], json!("cscript_state_read"));
        assert_eq!(d.fields["library"], json!("./partial_state.so"));
    }

    #[test]
    fn an_arity_a_library_declined_to_declare_is_absent_not_zero() {
        let d = Diagnostic::from_dae_error(&DaeError::CScriptArityMismatch {
            block_name: "G1".to_string(),
            declared_inputs: Some(2),
            declared_outputs: None,
            netlist_inputs: 3,
            netlist_outputs: 1,
        });
        assert_eq!(d.fields["declared_inputs"], json!(2));
        assert!(
            !d.fields.contains_key("declared_outputs"),
            "zero outputs is a real arity, so a declined one must be absent: {:?}",
            d.fields
        );
    }

    #[test]
    fn a_written_line_is_one_line_and_parses_back() {
        // Rule 5 from the reader's side: the event stream is one JSON object per line, so a
        // record with a path and a multi-word message in it must not carry a raw newline.
        let d = Diagnostic::from_dae_error(&DaeError::CheckpointIo {
            path: "/w/run.ckpt".into(),
            message: "No such file or directory".to_string(),
        });
        let line = d.to_json_line();
        assert!(!line.contains('\n'), "{line}");
        let back: Diagnostic = serde_json::from_str(&line).unwrap();
        assert_eq!(back, d);
        assert_eq!(back.stage, Stage::Io);
    }
}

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
//! # `when` is mostly absent, and that is rule 3
//!
//! Of the thirty-seven variants, exactly one — [`DaeError::AdaptiveStepStalled`] — carries a
//! time and a step of its own, and it is the one variant whose record has a populated `when`.
//! Every other solve-stage failure, the LCP's `RayTermination` among them, carries no time, no
//! step and no switch configuration, so `when` is **omitted** rather than filled with a zero
//! that a consumer could not tell from a real instant. Giving those variants their own `when`
//! is general-simulator#187, and it is a change to the error types rather than to this mapping.
//!
//! # The vocabulary is extracted from the functions below
//!
//! `scripts/check-diagnostic-codes.sh` re-derives `docs/contract/solve-codes.json` from the
//! mapping functions in this file, so what this repository declares cannot drift from what it
//! raises. It reads a code out of every `known("<the-code>"` call. Two consequences for whoever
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

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::DaeError;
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
    /// A line in the netlist. Not filled today — see the module doc's note on the `parse` stage.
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
/// Populated by one variant today ([`DaeError::AdaptiveStepStalled`]); omitted by every other,
/// because they do not know. See the module doc, and general-simulator#187.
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
    /// What to do about it, when the producer has something to say. Omitted throughout today:
    /// most of these messages already end with the fix, and splitting each one into a message
    /// and a hint is a reading job per variant rather than a mechanical one. `gsim-core` omits
    /// it for the same reason.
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
    /// data. `message` is the error's own `Display`, unchanged, so no existing caller of this
    /// library had to change and no sentence had to be reworded to make this work.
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
            message: error.to_string(),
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
        DaeError::Lcp(inner) => match inner {
            LcpError::RayTermination => "Lcp(RayTermination)",
            LcpError::MaxIterationsExceeded => "Lcp(MaxIterationsExceeded)",
            LcpError::NonFiniteInput => "Lcp(NonFiniteInput)",
        },
        DaeError::UnknownDiodeInput(_) => "UnknownDiodeInput",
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
    }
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
    Known {
        code,
        stage: Stage::Solve,
        severity: Severity::Error,
        at,
        when: When::default(),
        fields,
    }
}

impl Known {
    /// For the two codes that are not about solving at all. See the module doc.
    fn in_stage(mut self, stage: Stage) -> Known {
        self.stage = stage;
        self
    }

    /// For a diagnostic about a run that is still usable.
    fn warning(mut self) -> Known {
        self.severity = Severity::Warning;
        self
    }

    /// For the one variant that knows when it gave up.
    fn at_time(mut self, time: f64, step: usize) -> Known {
        self.when = When {
            time: Some(time),
            step: Some(step as u64),
        };
        self
    }
}

/// Every [`DaeError`] variant's code, place, time and fields.
///
/// Exhaustive, and the gate reads this body — see the module doc before restructuring it.
fn dae_known(error: &DaeError) -> Known {
    match error {
        // The line number is inside the sentence rather than beside it: `general_mna`'s own
        // parser hands back a formatted `String`. Recovering it with a regular expression here
        // would be the scraping this module exists to delete, so `where.netlist_line` is
        // omitted (general-simulator#194).
        DaeError::Parse(_) => known("parse", nowhere(), no_fields()).in_stage(Stage::Parse),
        DaeError::Io(_) => known("io", nowhere(), no_fields()).in_stage(Stage::Io),
        // Not a failure: a rule asked the run to end and it ended cleanly, exit code 3, with
        // every file flushed and the results up to the stop readable.
        DaeError::StopRequested => known("stop-requested", nowhere(), no_fields()).warning(),
        DaeError::Build(_) => known("build", nowhere(), no_fields()),
        DaeError::InitialCondition(_) => known("initial-condition", nowhere(), no_fields()),
        DaeError::Evaluate(_) => known("evaluate", nowhere(), no_fields()),
        // The column is the only thing a singular matrix knows about itself. Which element or
        // switch configuration put it there is general-simulator#187.
        DaeError::Linear(inner) => known(
            "linear",
            nowhere(),
            fields([("pivot_column", json!(inner.pivot_column))]),
        ),
        // One code, three reasons. The reason is a field rather than a code of its own because
        // the three share one fix -- look at the switch configuration at that instant -- and
        // because `LcpError` is this repository's own fieldless enum: there is nothing else to
        // report until general-simulator#187 gives it the step, the time and the switch set.
        DaeError::Lcp(inner) => known(
            "lcp",
            nowhere(),
            fields([("reason", json!(lcp_reason(inner)))]),
        ),
        DaeError::UnknownDiodeInput(name) => {
            known("unknown-diode-input", at_element(name), no_fields())
        }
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
            known("checkpoint-io", nowhere(), fields([("path", path(p))])).in_stage(Stage::Io)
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
    }
}

/// Which of Lemke's three outcomes, in the record's own kebab spelling.
///
/// Exhaustive over this repository's own `LcpError`, so a fourth outcome is a compile error
/// here. A `reason` rather than a code because the three share a fix; see `dae_known`.
fn lcp_reason(error: &LcpError) -> &'static str {
    match error {
        LcpError::RayTermination => "ray-termination",
        LcpError::MaxIterationsExceeded => "max-iterations-exceeded",
        LcpError::NonFiniteInput => "non-finite-input",
    }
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
    use super::*;
    use crate::linsolve::SingularMatrix;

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

    #[test]
    fn what_this_producer_does_not_know_is_omitted_not_nulled() {
        let d = Diagnostic::from_dae_error(&DaeError::Lcp(LcpError::RayTermination));
        let value = serde_json::to_value(&d).unwrap();
        // Rule 3, and the whole of why #187 is a separate issue: a ray termination knows no
        // time, no step and no element, so it says none of the three rather than saying zero.
        assert!(value.get("where").is_none(), "{value}");
        assert!(value.get("when").is_none(), "{value}");
        assert!(value.get("hint").is_none(), "{value}");
        assert_eq!(value["fields"], json!({"reason": "ray-termination"}));
        assert_eq!(value["stage"], json!("solve"));
    }

    #[test]
    fn a_failure_with_nothing_to_add_still_has_no_empty_objects_in_it() {
        let d = Diagnostic::from_dae_error(&DaeError::Parse("line 3: nope".to_string()));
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

    #[test]
    fn a_clean_stop_is_a_warning_not_an_error() {
        let d = Diagnostic::from_dae_error(&DaeError::StopRequested);
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(d.code, "stop-requested");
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
    fn a_singular_matrix_reports_the_only_thing_it_knows() {
        let d = Diagnostic::from_dae_error(&DaeError::Linear(SingularMatrix { pivot_column: 7 }));
        assert_eq!(d.code, "linear");
        assert_eq!(d.fields["pivot_column"], json!(7));
        assert!(d.when.is_none(), "general-simulator#187, not this issue");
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
            variant_path(&DaeError::Lcp(LcpError::RayTermination)),
            "Lcp(RayTermination)"
        );
        assert_eq!(
            variant_path(&DaeError::Parse("x".to_string())),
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

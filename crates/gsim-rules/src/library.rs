//! What ran, as opposed to what it found.
//!
//! Every other record in this crate is a *finding*: a rule compared something, or a block said
//! something. This one is neither. It names an artifact the run loaded and says what can be
//! known about it, because a `lib=` names a file and nothing in a netlist says what that file
//! was compiled from or with which constants (#139).
//!
//! It lives here, beside [`crate::EventRecord`] and [`crate::RuleSummary`], for the reason those
//! two do: the JSONL log, its human-readable twin and the console must not drift into three
//! spellings of one record. It is a third tagged shape in `events.jsonl`
//! (`"record": "library"`), not an event — an event has a time, a severity and an action, and a
//! library that loaded has none of the three. Forcing it into [`crate::EventRecord`] would mean
//! writing `time 0.0`, a severity nobody chose and an action nobody asked for, which is the kind
//! of confident wrong statement this crate exists to avoid.

use serde::{Deserialize, Serialize};

use crate::event::tag_line;

/// One shared library a run loaded, and what it can be shown to be.
///
/// The engine **reports**; it does not judge whether the artifact and the netlist agree. It
/// cannot: it knows only half the netlist's own parameters, and a false refusal on a correct
/// deck would be worse than the silence it replaced. What this buys is that a mismatch leaves a
/// trace for every caller at once — the person reading the run log, an analysis script reading
/// `events.jsonl`, and a front end that never performed the check itself. The danger in this
/// failure was never that nobody checked; it was that nothing was written down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedLibrary {
    /// The `lib=` as the netlist wrote it.
    pub declared: String,
    /// The candidate that actually loaded, which is not the same thing for a bare stem:
    /// `lib=./ctrl` is `./libctrl.so` on Linux and `ctrl.dll` on Windows.
    pub resolved: String,
    /// The build record found beside the artifact, verbatim, or `None` when there was none.
    ///
    /// Carried as text and never parsed. Decision 0009 has a build write
    /// `<artifact>.gsim-build.json` holding the resolved defines *themselves* rather than a
    /// digest, so a reader can see which define disagrees and what it says — and a record this
    /// engine could not parse is still evidence worth putting in front of a human. Refusing a
    /// run over a malformed diagnostic would turn a diagnostic into an outage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_record: Option<String>,
}

impl LoadedLibrary {
    /// The record as one line of `events.jsonl`, tagged `"record": "library"`.
    pub fn to_json_line(&self) -> String {
        match serde_json::to_string(self) {
            Ok(body) => tag_line("library", body),
            Err(e) => format!("{{\"error\":\"library could not be serialised: {e}\"}}"),
        }
    }

    /// The record for a person: the declaration, the file that answered it, and the record
    /// beside it verbatim on indented continuation lines.
    ///
    /// The record is reproduced rather than summarised because a summary would have to parse
    /// it, and a count of bytes or defines tells a reader nothing about the one define that is
    /// wrong. A record that spans lines keeps its shape; `no build record beside the artifact`
    /// is said in full rather than left as an absence the reader has to notice.
    pub fn lines(&self) -> String {
        let mut out = format!("  {} -> {}\n", self.declared, self.resolved);
        match &self.build_record {
            Some(record) => {
                out.push_str("      build record:\n");
                for line in record.lines() {
                    out.push_str("        ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
            None => out.push_str("      no build record beside the artifact\n"),
        }
        out
    }
}

/// The end-of-run block naming every artifact the run loaded, or the empty string for a run
/// that loaded none.
///
/// Empty rather than a heading with nothing under it: a run with no `cscript` block has nothing
/// that could disagree, and a section announcing that would be noise in every other run's log.
pub fn libraries_report(loaded: &[LoadedLibrary]) -> String {
    if loaded.is_empty() {
        return String::new();
    }
    let mut out = String::from("--- libraries ---\n");
    for library in loaded {
        out.push_str(&library.lines());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain() -> LoadedLibrary {
        LoadedLibrary {
            declared: "./gain".to_string(),
            resolved: "/w/libgain.so".to_string(),
            build_record: Some(
                "{\"artifact\":\"libgain.so\",\"defines\":[\"K_GAIN=3\"]}".to_string(),
            ),
        }
    }

    /// The tag is the first field, as it is for the other two shapes: a reader discriminates on
    /// a field that is there rather than on one that is missing.
    #[test]
    fn the_json_line_says_what_it_is_first() {
        let line = gain().to_json_line();
        assert!(
            line.starts_with("{\"record\":\"library\","),
            "a reader discriminates on `record`: {line}"
        );
    }

    /// The whole point of carrying the record rather than a digest of it: the define that
    /// disagrees is readable in the log.
    #[test]
    fn the_build_record_is_in_the_line_verbatim() {
        let line = gain().to_json_line();
        assert!(
            line.contains("K_GAIN=3"),
            "the defines are the evidence: {line}"
        );
    }

    /// An absent record is stated, not left as a silence the reader has to notice.
    #[test]
    fn a_missing_record_is_said_out_loud() {
        let bare = LoadedLibrary {
            build_record: None,
            ..gain()
        };
        let text = bare.lines();
        assert!(
            text.contains("no build record beside the artifact"),
            "an absence has to be stated: {text}"
        );
    }

    /// A run that loaded nothing gets no heading, so every non-`cscript` run's log is unchanged.
    #[test]
    fn a_run_that_loaded_nothing_says_nothing() {
        assert_eq!(libraries_report(&[]), "");
    }

    /// One entry per artifact, in the order given -- two blocks sharing a library are one line,
    /// because the question is about the artifact and not about the block.
    #[test]
    fn the_report_lists_every_artifact_once() {
        let report = libraries_report(&[gain()]);
        assert_eq!(
            report.matches("-> /w/libgain.so").count(),
            1,
            "one line per artifact: {report}"
        );
        assert!(report.starts_with("--- libraries ---\n"), "{report}");
    }
}

//! Checking a `cscript` block's `expect=` against the build record beside its library (#155).
//!
//! A build writes `<artifact>.gsim-build.json` (decision 0009, format `gsim-build-record/1`)
//! carrying the defines it compiled with, as `NAME=VALUE` tokens. A deck can state the defines
//! it expects the artifact to carry:
//!
//! ```text
//! G1 kind=cscript lib=./gain inputs=SRC expect="K_GAIN=3,FSW=250000"
//! ```
//!
//! and the comparison is between two things the deck and the artifact themselves contain, so it
//! needs none of the netlist's own parameters. That is what lets the engine check it, where it
//! could only report the record before (#139).
//!
//! # What is compared
//!
//! - Each stated define, by **name**, against the record's define of that name. The values are
//!   compared as **text**, exactly: `3` and `3.0` disagree. Both sides are written by tools from
//!   one parameter table, so a difference in spelling is a difference in the build.
//! - Only the stated names. A define the record carries and `expect=` does not mention is not a
//!   disagreement: a deck may state the defines it depends on and no others.
//! - A record defines without a value (`-DFOO`) as the token `FOO`, and that is a define whose
//!   value is empty.
//!
//! # The three outcomes
//!
//! - **Agrees.** Nothing is said.
//! - **Disagrees, or there is no record.** The run is refused before the first step. A deck
//!   that states a claim is asking for it to be checked.
//! - **The record cannot be read.** A warning, and the run goes on: a record this engine does
//!   not understand -- malformed, or a newer format -- must never turn a diagnostic into an
//!   outage.

/// What a check of `expect=` found, short of a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordCheck {
    /// Every stated define is in the record with the stated value.
    Agrees,
    /// The record could not be read, so nothing was checked. The sentence says why.
    Unreadable(String),
}

/// The build-record format this engine reads.
pub const BUILD_RECORD_FORMAT: &str = "gsim-build-record/1";

/// Checks the defines `expected` (each `NAME=VALUE`) against `record`, the text of the build
/// record beside the artifact, or `None` when there is none.
///
/// `Err` is the refusal, as the end of a sentence: "and the artifact was built with …".
pub fn check(expected: &[String], record: Option<&str>) -> Result<RecordCheck, String> {
    let Some(record) = record else {
        return Err(
            "there is no build record beside it, so what it was built with cannot be \
                    known"
                .to_string(),
        );
    };
    let value: serde_json::Value = match serde_json::from_str(record) {
        Ok(value) => value,
        Err(error) => {
            return Ok(RecordCheck::Unreadable(format!(
                "its build record is not JSON ({error})"
            )))
        }
    };
    match value.get("format").and_then(serde_json::Value::as_str) {
        Some(BUILD_RECORD_FORMAT) => {}
        Some(other) => {
            return Ok(RecordCheck::Unreadable(format!(
                "its build record is format '{other}', which this engine does not read \
                 ({BUILD_RECORD_FORMAT} is)"
            )))
        }
        None => {
            return Ok(RecordCheck::Unreadable(format!(
                "its build record names no format ({BUILD_RECORD_FORMAT} is expected)"
            )))
        }
    }
    let Some(defines) = value
        .get("defines")
        .and_then(serde_json::Value::as_array)
        .and_then(|list| {
            list.iter()
                .map(serde_json::Value::as_str)
                .collect::<Option<Vec<&str>>>()
        })
    else {
        return Ok(RecordCheck::Unreadable(
            "its build record has no list of defines".to_string(),
        ));
    };

    let built = |name: &str| -> Option<&str> {
        defines.iter().find_map(|token| {
            let (n, v) = token.split_once('=').unwrap_or((token, ""));
            (n == name).then_some(v)
        })
    };
    let mut disagreements = Vec::new();
    for stated in expected {
        let (name, value) = stated.split_once('=').unwrap_or((stated.as_str(), ""));
        match built(name) {
            Some(was) if was == value => {}
            Some(was) => disagreements.push(format!(
                "`expect=` states {name}={value} and the artifact was built with {name}={was}"
            )),
            None => disagreements.push(format!(
                "`expect=` states {name}={value} and the artifact was built without {name}"
            )),
        }
    }
    if disagreements.is_empty() {
        Ok(RecordCheck::Agrees)
    } else {
        Err(format!(
            "its build record disagrees: {}",
            disagreements.join("; ")
        ))
    }
}

/// The name a [`crate::block_graph::BlockReport`] carries when `expect=` asked for a check and
/// the record could not be read. The CLI turns it into the `c-script-build-record-unreadable`
/// warning.
pub const BUILD_RECORD_UNREADABLE: &str = "c-script-build-record-unreadable";

#[cfg(test)]
mod tests {
    use super::*;

    fn expect(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    const RECORD: &str = r#"{"format":"gsim-build-record/1","step":"gain","artifact":"libgain.so",
        "defines":["K_GAIN=3","FSW=250000","DEBUG"]}"#;

    #[test]
    fn stated_defines_that_match_agree() {
        assert_eq!(
            check(&expect(&["K_GAIN=3", "FSW=250000"]), Some(RECORD)),
            Ok(RecordCheck::Agrees)
        );
        // Only the stated names are compared, in any order.
        assert_eq!(
            check(&expect(&["FSW=250000"]), Some(RECORD)),
            Ok(RecordCheck::Agrees)
        );
        // A valueless define is a define with an empty value.
        assert_eq!(
            check(&expect(&["DEBUG="]), Some(RECORD)),
            Ok(RecordCheck::Agrees)
        );
    }

    #[test]
    fn every_disagreement_is_named_with_both_sides() {
        let reason = check(
            &expect(&["K_GAIN=4", "FSW=250000", "L_F=2.8e-6"]),
            Some(RECORD),
        )
        .unwrap_err();
        assert!(
            reason.contains("K_GAIN=4 and the artifact was built with K_GAIN=3"),
            "{reason}"
        );
        assert!(reason.contains("built without L_F"), "{reason}");
        assert!(
            !reason.contains("FSW"),
            "an agreeing define is not a disagreement: {reason}"
        );
    }

    #[test]
    fn values_are_compared_as_written() {
        assert!(check(&expect(&["K_GAIN=3.0"]), Some(RECORD)).is_err());
    }

    #[test]
    fn a_missing_record_is_a_refusal() {
        let reason = check(&expect(&["K_GAIN=3"]), None).unwrap_err();
        assert!(reason.contains("no build record"), "{reason}");
    }

    #[test]
    fn an_unreadable_record_is_not_a_refusal() {
        for record in [
            "not json",
            r#"{"format":"gsim-build-record/2","defines":["K_GAIN=3"]}"#,
            r#"{"defines":["K_GAIN=3"]}"#,
            r#"{"format":"gsim-build-record/1","defines":"K_GAIN=3"}"#,
        ] {
            assert!(
                matches!(
                    check(&expect(&["K_GAIN=9"]), Some(record)),
                    Ok(RecordCheck::Unreadable(_))
                ),
                "{record}"
            );
        }
    }
}

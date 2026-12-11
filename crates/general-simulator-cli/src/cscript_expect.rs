//! `expect=` on a `kind=cscript` card: the defines the deck states its library was built with
//! (#155).
//!
//! ```text
//! G1 kind=cscript lib=./gain inputs=SRC expect="K_GAIN=3,FSW=250000"
//! ```
//!
//! `general-mna` refuses a field it does not read, so the field is taken off the card here,
//! before the netlist reaches it -- the route `kind=measure` and `kind=rule` already take. The
//! rest of the line stays byte for byte, so every statement keeps its line number. The engine
//! checks the stated defines against the build record beside the library before the first
//! step; see `dae_runtime::build_record`.

use std::collections::BTreeMap;

use general_spice_core::ast::Statement;
use general_spice_core::Dialect;

/// The netlist without its `expect=` fields, and the defines each block stated.
#[derive(Debug)]
pub struct Extracted {
    pub netlist: String,
    /// Block name to its stated defines, each `NAME=VALUE`, in the order the card wrote them.
    pub expected: BTreeMap<String, Vec<String>>,
}

/// Takes every `expect=` off the `kind=cscript` cards of `source`.
pub fn extract(source: &str, dialect: Dialect) -> Result<Extracted, general_mna::NetlistError> {
    let statements = general_mna::parse_and_flatten_typed(source, dialect)?;
    let mut expected = BTreeMap::new();
    // (line, byte range) of each field to cut.
    let mut cuts: BTreeMap<usize, Vec<std::ops::Range<usize>>> = BTreeMap::new();
    let lines: Vec<&str> = source.lines().collect();

    for statement in &statements {
        let Statement::BlockInstance(block) = statement else {
            continue;
        };
        let field = |key: &str| {
            block
                .fields
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.as_str())
        };
        let Some(stated) = field("expect") else {
            continue;
        };
        let refused = |message: String| general_mna::NetlistError {
            line: Some(block.span.start),
            message,
        };
        if field("kind") != Some("cscript") {
            return Err(refused(format!(
                "block '{}' has expect=, which only a kind=cscript block can state: it is the \
                 defines the block's library was built with",
                block.name
            )));
        }
        let defines = parse_defines(&block.name, stated).map_err(refused)?;
        let mut found = false;
        for number in block.span.clone() {
            let Some(line) = lines.get(number - 1) else {
                break;
            };
            if let Some(range) = expect_field(line) {
                cuts.entry(number).or_default().push(range);
                found = true;
                break;
            }
        }
        if !found {
            return Err(refused(format!(
                "block '{}' has expect=, and the field could not be found on its lines to take \
                 it off",
                block.name
            )));
        }
        expected.insert(block.name.clone(), defines);
    }

    if cuts.is_empty() {
        return Ok(Extracted {
            netlist: source.to_string(),
            expected,
        });
    }
    let mut out = String::with_capacity(source.len());
    for (i, line) in lines.iter().enumerate() {
        match cuts.get(&(i + 1)) {
            None => out.push_str(line),
            Some(ranges) => {
                let mut at = 0;
                for range in ranges {
                    out.push_str(&line[at..range.start]);
                    at = range.end;
                }
                out.push_str(&line[at..]);
            }
        }
        out.push('\n');
    }
    Ok(Extracted {
        netlist: out,
        expected,
    })
}

/// `NAME=VALUE,NAME=VALUE`, each name stated once.
fn parse_defines(block: &str, stated: &str) -> Result<Vec<String>, String> {
    let mut defines: Vec<String> = Vec::new();
    for item in stated.split(',') {
        let item = item.trim();
        let Some((name, value)) = item.split_once('=') else {
            return Err(format!(
                "block '{block}' expect= item '{item}' is not NAME=VALUE: expect= lists the \
                 defines the library was built with, e.g. expect=\"K_GAIN=3,FSW=250000\""
            ));
        };
        let (name, value) = (name.trim(), value.trim());
        let identifier = name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !identifier {
            return Err(format!(
                "block '{block}' expect= item '{item}' does not name a C macro: a define's \
                 name is letters, digits and underscores, not starting with a digit"
            ));
        }
        if defines
            .iter()
            .any(|d| d.split_once('=').is_some_and(|(n, _)| n == name))
        {
            return Err(format!(
                "block '{block}' expect= states {name} twice, so which value it expects is \
                 ambiguous"
            ));
        }
        defines.push(format!("{name}={value}"));
    }
    Ok(defines)
}

/// The byte range of the `expect=` field on `line`, its value and any quotes included, with the
/// whitespace before it so that the line is left as it would have been written without it.
fn expect_field(line: &str) -> Option<std::ops::Range<usize>> {
    let lower = line.to_ascii_lowercase();
    let mut from = 0;
    while let Some(offset) = lower[from..].find("expect=") {
        let start = from + offset;
        let at_token =
            start == 0 || line[..start].ends_with(|c: char| c.is_whitespace() || c == '+');
        if !at_token {
            from = start + 1;
            continue;
        }
        let value = start + "expect=".len();
        let end = match line[value..].chars().next() {
            Some(quote @ ('"' | '\'')) => line[value + 1..]
                .find(quote)
                .map_or(line.len(), |close| value + 1 + close + 1),
            _ => line[value..]
                .find(char::is_whitespace)
                .map_or(line.len(), |space| value + space),
        };
        let lead = line[..start].trim_end_matches([' ', '\t']).len();
        return Some(lead..end);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const DECK: &str = "* t\nV1 a 0 1\nR1 a 0 1\n\
                        G1 kind=cscript lib=./gain inputs=SRC expect=\"K_GAIN=3, FSW=250000\" ts=1e-5\n\
                        G2 kind=cscript lib=./gain inputs=SRC\n\
                        + expect=L_F=2.8e-6\n";

    #[test]
    fn the_field_comes_off_and_every_line_keeps_its_number() {
        let out = extract(DECK, Dialect::Ngspice).unwrap();
        let lines: Vec<&str> = out.netlist.lines().collect();
        assert_eq!(lines.len(), DECK.lines().count());
        assert_eq!(lines[3], "G1 kind=cscript lib=./gain inputs=SRC ts=1e-5");
        assert_eq!(lines[5], "+");
        assert_eq!(out.expected["G1"], vec!["K_GAIN=3", "FSW=250000"]);
        assert_eq!(out.expected["G2"], vec!["L_F=2.8e-6"]);
    }

    #[test]
    fn a_deck_without_expect_is_returned_unchanged() {
        let deck = "* t\nV1 a 0 1\nR1 a 0 1\nG1 kind=cscript lib=./gain inputs=SRC\n";
        let out = extract(deck, Dialect::Ngspice).unwrap();
        assert_eq!(out.netlist, deck);
        assert!(out.expected.is_empty());
    }

    #[test]
    fn malformed_lists_are_refused_with_their_line() {
        for (bad, says) in [
            ("expect=K_GAIN", "is not NAME=VALUE"),
            ("expect=\"1X=2\"", "does not name a C macro"),
            ("expect=\"A=1,A=2\"", "twice"),
        ] {
            let deck =
                format!("* t\nV1 a 0 1\nR1 a 0 1\nG1 kind=cscript lib=./g inputs=SRC {bad}\n");
            let err = extract(&deck, Dialect::Ngspice).unwrap_err();
            assert_eq!(err.line, Some(4), "{bad}");
            assert!(err.message.contains(says), "{bad}: {}", err.message);
        }
    }

    #[test]
    fn only_a_cscript_block_may_state_it() {
        let deck = "* t\nV1 a 0 1\nR1 a 0 1\nK1 kind=gain k=2 inputs=SRC expect=\"A=1\"\n";
        let err = extract(deck, Dialect::Ngspice).unwrap_err();
        assert!(
            err.message.contains("only a kind=cscript block"),
            "{}",
            err.message
        );
    }
}

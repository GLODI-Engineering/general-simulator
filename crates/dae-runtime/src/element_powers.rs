//! The power every element absorbs (#271): $p = (v_p - v_n)\, i$ for each element whose current
//! a run records.
//!
//! An element's power needs nothing a step does not already have: the voltage across its first
//! two terminals, from the solved node voltages, and its current, which is either a branch
//! unknown of the system (`V`, `L`, `E`, `H`) or one of the currents
//! [`crate::element_currents`] derives (`R`, `C`, `D` and the switches, `G`, `F`, `I`). So unlike
//! a capacitor's current it holds no state, a resumed run needs nothing from a checkpoint for it,
//! and it is exact to rounding against the columns it is made from.
//!
//! # Sign: the passive sign convention
//!
//! Every current this toolchain reports is positive from the element's first terminal to its
//! second, through the element, and the voltage is first terminal minus second. Their product
//! is therefore the power the element **absorbs**: positive in a resistor, negative in a source
//! that delivers. `P(V1)` of a 12 V source feeding a load is negative. Because every element of
//! the circuit is counted once, with one current and the voltage across it, Tellegen's theorem
//! says the powers of one step sum to zero:
//!
//! $$\sum_k p_k = \sum_k (v_{p_k} - v_{n_k})\, i_k = 0$$
//!
//! which is what KCL at every node, at every step, of the reported currents gives
//! ([`crate::element_currents`] says why it holds for a capacitor too).
//!
//! A controlled source (`E`, `F`, `G`, `H`) is counted at its output, its first two terminals.
//! Its controlling side draws no power of its own: an `E` or `G` senses a voltage without a
//! current, and an `F` or `H` senses the current of a `V` element, which is counted as that
//! element.

use general_spice_core::ast::Statement;
use general_spice_core::Dialect;

use crate::element_currents::REPORTED_LETTERS;
use crate::topology::is_ground;
use crate::DaeError;

/// The device letters whose current is a branch unknown of the system, named `I(<element>)`.
pub const BRANCH_LETTERS: [char; 4] = ['V', 'L', 'E', 'H'];

/// Where an element's current is read from at a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CurrentAt {
    /// The system's unknown at this index: a branch current.
    Unknown(usize),
    /// The [`ElementCurrents`](crate::element_currents::ElementCurrents) value at this index.
    Derived(usize),
}

#[derive(Debug, Clone)]
struct Entry {
    positive: Option<usize>,
    negative: Option<usize>,
    current: CurrentAt,
}

/// The power of every element of one deck whose current is recorded, in netlist order.
///
/// Built once per run with [`ElementPowers::for_netlist`], when the run's unknowns and the
/// derived currents' names are known; then [`ElementPowers::push`] evaluates one step.
#[derive(Debug, Clone)]
pub struct ElementPowers {
    names: Vec<String>,
    entries: Vec<Entry>,
}

impl ElementPowers {
    /// Prepares `P(<element>)` for every element of `source` whose current is either one of the
    /// run's `unknowns` or one of `derived_currents` (the names
    /// [`ElementCurrents::names`](crate::element_currents::ElementCurrents::names) gives, in its
    /// order). An element whose current is in neither has no power column: nothing is made up.
    pub fn for_netlist(
        source: &str,
        dialect: Dialect,
        unknowns: &[String],
        derived_currents: &[String],
    ) -> Result<Self, DaeError> {
        let statements =
            general_mna::parse_and_flatten_typed(source, dialect).map_err(DaeError::Parse)?;
        let position = |list: &[String], name: &str| -> Option<usize> {
            list.iter().position(|u| u.eq_ignore_ascii_case(name))
        };
        let node = |n: &str| -> Option<Option<usize>> {
            if is_ground(n) {
                Some(None)
            } else {
                position(unknowns, &format!("V({n})")).map(Some)
            }
        };

        let mut names = Vec::new();
        let mut entries = Vec::new();
        for statement in &statements {
            let Statement::ElementInstance(element) = statement else {
                continue;
            };
            let letter = element.device_letter;
            if !BRANCH_LETTERS.contains(&letter) && !REPORTED_LETTERS.contains(&letter) {
                continue;
            }
            let [p, n, ..] = element.nodes.as_slice() else {
                continue;
            };
            let column = format!("I({})", element.name);
            let current = match position(unknowns, &column) {
                Some(i) => CurrentAt::Unknown(i),
                None => match position(derived_currents, &column) {
                    Some(i) => CurrentAt::Derived(i),
                    None => continue,
                },
            };
            let (Some(positive), Some(negative)) = (node(p), node(n)) else {
                continue;
            };
            names.push(format!("P({})", element.name));
            entries.push(Entry {
                positive,
                negative,
                current,
            });
        }
        Ok(ElementPowers { names, entries })
    }

    /// The column names, `P(<element>)`, in the order [`push`](Self::push) writes the values.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Appends each element's absorbed power at a step to `out`, in [`names`](Self::names)
    /// order: `x` is the step's unknowns and `derived` the derived currents of the same step.
    pub fn push(&self, x: &[f64], derived: &[f64], out: &mut Vec<f64>) {
        let at = |i: Option<usize>| i.map_or(0.0, |i| x.get(i).copied().unwrap_or(f64::NAN));
        for e in &self.entries {
            let v = at(e.positive) - at(e.negative);
            let i = match e.current {
                CurrentAt::Unknown(k) => x.get(k).copied().unwrap_or(f64::NAN),
                CurrentAt::Derived(k) => derived.get(k).copied().unwrap_or(f64::NAN),
            };
            out.push(v * i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn every_recorded_current_gets_a_power_with_the_passive_sign() {
        // V1 drives 10 V into R1 (2 ohm) then L1 to ground; I1 is a 1 A source.
        let deck = "* powers\nV1 a 0 10\nR1 a b 2\nL1 b 0 1u\nI1 0 b 1\n.end\n";
        let unknowns = names(&["V(a)", "V(b)", "I(V1)", "I(L1)"]);
        let derived = names(&["I(R1)", "I(I1)"]);
        let powers = ElementPowers::for_netlist(deck, Dialect::Ngspice, &unknowns, &derived)
            .expect("builds");
        assert_eq!(
            powers.names(),
            &names(&["P(V1)", "P(R1)", "P(L1)", "P(I1)"])
        );

        // A DC point: V(b) = 0 (the inductor shorts it), I(R1) = 5 A from a to b, so I(V1) =
        // -5 A (SPICE: positive from + through the source to -), and the inductor carries the
        // resistor's 5 A plus the source's 1 A into b.
        let x = [10.0, 0.0, -5.0, 6.0];
        let derived_values = [5.0, 1.0];
        let mut out = Vec::new();
        powers.push(&x, &derived_values, &mut out);
        assert_eq!(out, vec![-50.0, 50.0, 0.0, 0.0]);
        assert_eq!(out.iter().sum::<f64>(), 0.0);
    }

    #[test]
    fn an_element_whose_current_is_not_recorded_has_no_power() {
        let deck = "* powers\nV1 a 0 1\nR1 a 0 1\n.end\n";
        let unknowns = names(&["V(a)", "I(V1)"]);
        let powers =
            ElementPowers::for_netlist(deck, Dialect::Ngspice, &unknowns, &[]).expect("builds");
        assert_eq!(powers.names(), &names(&["P(V1)"]));
    }
}

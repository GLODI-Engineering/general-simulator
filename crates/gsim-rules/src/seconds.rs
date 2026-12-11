//! A time in seconds, printed for a person, in rule messages (#248).
//!
//! The same rule as `dae_runtime::Seconds` (#217): a magnitude in $[10^{-3}, 10^{3})$ prints as
//! a plain decimal and anything else in exponent form, so a rule window of a few seconds reads
//! `1 s .. 3.5 s` rather than `1e0 s .. 3.5e0 s`, and the microsecond times a converter runs at
//! keep the form they had.
//!
//! # A checked copy, not a second definition
//!
//! This crate depends on nothing but serde, and `dae-runtime` depends on far more than a rule
//! engine should, so the function is copied rather than shared. A copy is only acceptable if
//! it cannot drift: `general-simulator-cli/tests/one_way_to_print_a_time.rs`, which can see both
//! crates, runs one table of times through both and fails if any line differs. Change one,
//! and that test says the other must change too.

use std::fmt;

/// `value` seconds, as a rule message prints it. [`exact`](Self::exact) is the shortest decimal
/// that reads back as the same `f64`; [`significant`](Self::significant) rounds to that many
/// significant figures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seconds {
    value: f64,
    significant: Option<usize>,
}

impl Seconds {
    /// Every digit `value` needs to read back as itself.
    pub fn exact(value: f64) -> Self {
        Self {
            value,
            significant: None,
        }
    }

    /// `value` rounded to `figures` significant figures (at least 1).
    pub fn significant(value: f64, figures: usize) -> Self {
        Self {
            value,
            significant: Some(figures.max(1)),
        }
    }
}

impl fmt::Display for Seconds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let magnitude = self.value.abs();
        let plain =
            self.value == 0.0 || !self.value.is_finite() || (1e-3..1e3).contains(&magnitude);
        match (plain, self.significant) {
            (true, None) => write!(f, "{}", self.value),
            (true, Some(figures)) => {
                let decimals = if self.value == 0.0 || !self.value.is_finite() {
                    figures - 1
                } else {
                    // In range, so the exponent is in -3..=2 and this cannot underflow.
                    (figures as i32 - 1 - magnitude.log10().floor() as i32).max(0) as usize
                };
                write!(f, "{:.*}", decimals, self.value)
            }
            (false, None) => write!(f, "{:e}", self.value),
            (false, Some(figures)) => write!(f, "{:.*e}", figures - 1, self.value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Seconds;

    #[test]
    fn a_rule_window_of_a_few_seconds_reads_as_seconds() {
        assert_eq!(Seconds::exact(1.0).to_string(), "1");
        assert_eq!(Seconds::exact(3.5).to_string(), "3.5");
        assert_eq!(Seconds::exact(1e-6).to_string(), "1e-6");
        assert_eq!(Seconds::exact(5.001e-3).to_string(), "0.005001");
        assert_eq!(Seconds::significant(4.4e-6, 5).to_string(), "4.4000e-6");
        assert_eq!(Seconds::significant(2.5, 5).to_string(), "2.5000");
    }
}

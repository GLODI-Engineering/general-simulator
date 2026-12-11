//! A time in seconds, printed for a person (#217).
//!
//! Messages used to print times with `{:e}`, which suits `1e-5` and reads badly between 1 and
//! 10 s: `t = 3.5e0 s` is correct, and a person has to stop and work it out. [`Seconds`] prints
//! a magnitude in $[10^{-3}, 10^{3})$ as a plain decimal and anything else as `{:e}` did, so a
//! message never shows `e0`, `e1` or `e2`, and the small times converter runs live at keep the
//! form they had.
//!
//! Only the text changes. Every L4 record carries its time as a JSON number in `when.time`, and
//! that is the field a tool reads.

use std::fmt;

/// `value` seconds, as a message prints it. [`exact`](Self::exact) is the shortest decimal that
/// reads back as the same `f64`, as `{}` and `{:e}` are; [`significant`](Self::significant)
/// rounds to that many significant figures, as `{:.6e}` did with 7.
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
    fn a_time_between_a_millisecond_and_a_thousand_seconds_is_a_plain_decimal() {
        assert_eq!(Seconds::exact(3.5).to_string(), "3.5");
        assert_eq!(Seconds::exact(0.25).to_string(), "0.25");
        assert_eq!(Seconds::exact(1e-3).to_string(), "0.001");
        assert_eq!(Seconds::exact(999.5).to_string(), "999.5");
        assert_eq!(Seconds::exact(0.0).to_string(), "0");
    }

    #[test]
    fn a_time_outside_that_range_keeps_the_exponent() {
        assert_eq!(Seconds::exact(1e-5).to_string(), "1e-5");
        assert_eq!(
            Seconds::exact(5.000000000000056e-4).to_string(),
            "5.000000000000056e-4"
        );
        assert_eq!(Seconds::exact(1e3).to_string(), "1e3");
    }

    #[test]
    fn no_time_prints_a_bare_small_exponent() {
        for value in [
            1e-3, 2.0e-3, 0.0105, 0.5, 1.0, 3.5, 9.99, 10.0, 42.0, 123.4, 999.0,
        ] {
            for text in
                [Seconds::exact(value), Seconds::significant(value, 7)].map(|s| s.to_string())
            {
                assert!(!text.contains('e'), "{value} printed as {text}");
                assert_eq!(text.parse::<f64>().unwrap(), value, "{text}");
            }
        }
    }

    #[test]
    fn significant_figures_match_the_exponent_form_they_replace() {
        // The `{:.6e}` a located failure used: seven figures either way.
        assert_eq!(Seconds::significant(5e-4, 7).to_string(), "5.000000e-4");
        assert_eq!(Seconds::significant(3.5, 7).to_string(), "3.500000");
        assert_eq!(
            Seconds::significant(0.0012345678, 7).to_string(),
            "0.001234568"
        );
        assert_eq!(
            Seconds::significant(0.0005000000000000421, 7).to_string(),
            "5.000000e-4"
        );
    }
}

//! A time, a frequency or any other quantity, printed for a person, in rule messages (#248).
//!
//! The same rule as `dae_runtime::Si`: an SI prefix and no trailing zeros, so a rule window of a
//! few seconds reads `1 s .. 3.5 s` and a switching frequency `200 kHz`, never `3.5e0 s` or
//! `2.0000e5 Hz`.
//!
//! # A checked copy, not a second definition
//!
//! This crate depends on nothing but serde, and `dae-runtime` depends on far more than a rule
//! engine should, so the file is copied rather than shared. A copy is only acceptable if it
//! cannot drift: `general-simulator-cli/tests/one_way_to_print_a_time.rs`, which can see both
//! crates, runs one table of values through both and fails if any line differs. Change one, and
//! that test says the other must change too.

use std::fmt;

/// A value with its unit, printed for a person: an SI prefix and no trailing zeros
/// (`200 kHz`, `1.5 MHz`, `4.4 us`, `0 s`).
///
/// The digits are never recomputed by scaling. They are the ones `{:e}` (or `{:.*e}`) prints,
/// with the decimal point moved, so [`exact`](Self::exact) reads back as the same `f64` exactly
/// as `{:e}` does. Micro is written `u`, as SPICE writes it, so a message stays ASCII.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Si {
    value: f64,
    unit: &'static str,
    significant: Option<usize>,
}

impl Si {
    /// Every digit `value` needs to read back as itself.
    pub fn exact(value: f64, unit: &'static str) -> Self {
        Self {
            value,
            unit,
            significant: None,
        }
    }

    /// `value` rounded to `figures` significant figures (at least 1), trailing zeros dropped.
    pub fn significant(value: f64, unit: &'static str, figures: usize) -> Self {
        Self {
            value,
            unit,
            significant: Some(figures.max(1)),
        }
    }
}

/// Seconds, the unit every time in a message is in.
pub struct Seconds;

impl Seconds {
    /// `value` seconds, every digit it needs: see [`Si::exact`].
    pub fn exact(value: f64) -> Si {
        Si::exact(value, "s")
    }

    /// `value` seconds to `figures` significant figures: see [`Si::significant`].
    pub fn significant(value: f64, figures: usize) -> Si {
        Si::significant(value, "s", figures)
    }
}

/// The SI prefixes from pico to tera, by their power of ten.
const PREFIXES: [(i32, &str); 9] = [
    (-12, "p"),
    (-9, "n"),
    (-6, "u"),
    (-3, "m"),
    (0, ""),
    (3, "k"),
    (6, "M"),
    (9, "G"),
    (12, "T"),
];

impl fmt::Display for Si {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.value == 0.0 || !self.value.is_finite() {
            // `-0` stays `0`: a time or a frequency has no signed zero worth showing.
            let shown = if self.value == 0.0 { 0.0 } else { self.value };
            return write!(f, "{shown} {}", self.unit);
        }
        let scientific = match self.significant {
            None => format!("{:e}", self.value),
            Some(figures) => format!("{:.*e}", figures - 1, self.value),
        };
        let (mantissa, exponent) = scientific
            .split_once('e')
            .expect("`{:e}` of a finite number has an exponent");
        let exponent: i32 = exponent.parse().expect("the exponent is an integer");
        let (sign, mantissa) = match mantissa.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", mantissa),
        };
        let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
        let power = (exponent.div_euclid(3) * 3).clamp(-12, 12);
        let prefix = PREFIXES
            .iter()
            .find(|(p, _)| *p == power)
            .map(|(_, name)| *name)
            .expect("every multiple of three in range has a prefix");
        // The decimal point sits after the first digit at `exponent`; at `power` it moves right
        // by the difference, which is 0..=2 inside the prefix range.
        let point = 1 + exponent - power;
        let number = if point <= 0 {
            format!("0.{}{digits}", "0".repeat((-point) as usize))
        } else if point as usize >= digits.len() {
            format!("{digits}{}", "0".repeat(point as usize - digits.len()))
        } else {
            let (whole, fraction) = digits.split_at(point as usize);
            format!("{whole}.{fraction}")
        };
        let number = if number.contains('.') {
            number.trim_end_matches('0').trim_end_matches('.')
        } else {
            number.as_str()
        };
        write!(f, "{sign}{number} {prefix}{}", self.unit)
    }
}

#[cfg(test)]
mod tests {
    use super::{Seconds, Si};

    #[test]
    fn a_value_takes_the_prefix_of_its_thousands() {
        assert_eq!(Si::exact(200e3, "Hz").to_string(), "200 kHz");
        assert_eq!(Si::exact(1.5e6, "Hz").to_string(), "1.5 MHz");
        assert_eq!(Seconds::exact(4.4e-6).to_string(), "4.4 us");
        assert_eq!(Seconds::exact(5.001e-3).to_string(), "5.001 ms");
        assert_eq!(Seconds::exact(3.5).to_string(), "3.5 s");
        assert_eq!(Seconds::exact(1e-6).to_string(), "1 us");
        assert_eq!(Seconds::exact(0.25).to_string(), "250 ms");
        assert_eq!(Seconds::exact(1e3).to_string(), "1 ks");
        assert_eq!(Seconds::exact(-1e-5).to_string(), "-10 us");
        assert_eq!(Seconds::exact(0.0).to_string(), "0 s");
        assert_eq!(Seconds::exact(-0.0).to_string(), "0 s");
    }

    #[test]
    fn exact_keeps_every_digit_and_reads_back() {
        for value in [
            5.000000000000056e-4,
            0.0012345678,
            123.456789,
            2.5e-9,
            7e-13,
        ] {
            let text = Seconds::exact(value).to_string();
            let (number, unit) = text.split_once(' ').unwrap();
            let scale = match unit {
                "ps" => 1e-12,
                "ns" => 1e-9,
                "us" => 1e-6,
                "ms" => 1e-3,
                "s" => 1.0,
                other => panic!("{other}"),
            };
            // Read back through the decimal string, not by scaling, as `{:e}` would be.
            let back: f64 = format!("{number}e{}", (scale as f64).log10().round() as i32)
                .parse()
                .unwrap();
            assert_eq!(back, value, "{text}");
        }
    }

    #[test]
    fn significant_figures_drop_trailing_zeros_and_carry_across_a_thousand() {
        assert_eq!(Seconds::significant(4.4e-6, 5).to_string(), "4.4 us");
        assert_eq!(
            Seconds::significant(0.0005000000000000421, 7).to_string(),
            "500 us"
        );
        assert_eq!(
            Seconds::significant(0.0012345678, 7).to_string(),
            "1.234568 ms"
        );
        assert_eq!(
            Si::significant(100033.3444, "Hz", 5).to_string(),
            "100.03 kHz"
        );
        assert_eq!(Si::significant(999.99999, "Hz", 3).to_string(), "1 kHz");
    }

    #[test]
    fn no_message_prints_an_exponent() {
        for value in [
            1e-12, 3e-9, 1e-6, 4.4e-6, 1e-3, 0.5, 3.5, 42.0, 999.0, 2.5e4, 1.5e6, 1e9,
        ] {
            for text in
                [Seconds::exact(value), Seconds::significant(value, 7)].map(|s| s.to_string())
            {
                assert!(!text.contains('e'), "{value} printed as {text}");
            }
        }
    }
}

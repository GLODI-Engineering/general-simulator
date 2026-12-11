//! One way to print a time (#248).
//!
//! `gsim-rules` cannot depend on `dae-runtime`, so it carries its own copy of
//! `dae_runtime::Si` and `Seconds` (#217). A copy is acceptable only if it cannot drift, and this crate
//! is the one that can see both: one table of times goes through both formatters, in both
//! forms, and any line that differs fails here.

/// Times across every branch: zero, the plain-decimal range $[10^{-3}, 10^{3})$ and both of its
/// edges, the exponent forms below and above it, negatives, a value that rounds across a power
/// of ten, and the non-finite ones.
const TIMES: &[f64] = &[
    0.0,
    7e-13,
    1e-15,
    1.5e6,
    2e5,
    100033.3444,
    999.99999e3,
    5e13,
    -0.0,
    1e-12,
    2.5e-9,
    1e-6,
    4.4e-6,
    5.000000000000056e-4,
    0.0005000000000000421,
    9.9999e-4,
    1e-3,
    0.0012345678,
    5.001e-3,
    0.0105,
    0.25,
    0.5,
    0.99999999,
    1.0,
    3.5,
    9.99,
    10.0,
    42.0,
    123.4,
    999.0,
    999.99999,
    1e3,
    2.5e4,
    1e9,
    -3.5,
    -1e-5,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
];

#[test]
fn the_rule_engine_prints_a_time_as_the_runtime_does() {
    let mut differ = Vec::new();
    for &t in TIMES {
        let pairs = std::iter::once((
            "Seconds::exact".to_string(),
            gsim_rules::Seconds::exact(t).to_string(),
            dae_runtime::Seconds::exact(t).to_string(),
        ))
        .chain(std::iter::once((
            "Si::exact(Hz)".to_string(),
            gsim_rules::Si::exact(t, "Hz").to_string(),
            dae_runtime::Si::exact(t, "Hz").to_string(),
        )))
        .chain([1, 3, 5, 7, 12].into_iter().map(|figures| {
            (
                format!("Seconds::significant({figures})"),
                gsim_rules::Seconds::significant(t, figures).to_string(),
                dae_runtime::Seconds::significant(t, figures).to_string(),
            )
        }));
        for (form, rules, runtime) in pairs {
            if rules != runtime {
                differ.push(format!(
                    "{t:e} {form}: gsim-rules '{rules}', dae-runtime '{runtime}'"
                ));
            }
        }
    }
    assert!(
        differ.is_empty(),
        "gsim_rules::Si is a checked copy of dae_runtime::Si and has drifted; change \
         both together:\n{}",
        differ.join("\n")
    );
}

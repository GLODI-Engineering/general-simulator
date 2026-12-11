//! The footer's `sources` field (#233): written as given, empty when none were set, and absent
//! from an older file without that file failing to read.

use gsim_samples::{Index, Reader, SourceWindow, VectorMeta, Writer};

fn written(sources: Option<Vec<SourceWindow>>) -> Index {
    let mut buffer = Vec::new();
    let mut w = Writer::new(
        &mut buffer,
        VectorMeta::new("t"),
        vec![VectorMeta::new("V(out)")],
    )
    .unwrap();
    if let Some(sources) = sources {
        w.set_sources(sources);
    }
    for k in 0..10 {
        w.push(k as f64 * 1e-6, &[k as f64]).unwrap();
    }
    w.finish().unwrap();
    Reader::open(buffer).unwrap().index().clone()
}

#[test]
fn the_footer_carries_each_sources_window() {
    let windows = vec![
        SourceWindow {
            block: "SCOPE".into(),
            covered: [0.0, 1e-3],
        },
        SourceWindow {
            block: "LOG".into(),
            covered: [2e-4, 5e-4],
        },
    ];
    assert_eq!(written(Some(windows.clone())).sources, windows);
}

#[test]
fn a_run_that_set_none_has_an_empty_list() {
    assert!(written(None).sources.is_empty());
}

#[test]
fn a_footer_written_before_the_field_existed_reads_as_no_sources() {
    let json = r#"{"version":1,"rows":0,"stripe_rows":65536,"factor":64,"levels":2,
        "stripes":0,"last_stripe_rows":0,"data_start":16,"directory_offset":16,
        "summary_offset":16,"sweep":{"name":"t"},"signals":[{"name":"V(out)"}]}"#;
    let index: Index = serde_json::from_str(json).unwrap();
    assert!(index.sources.is_empty());
}

//! The `.gsim_samples` footer says where each file source's capture ends (#233).
//!
//! A file source with `after=hold` drives the circuit past its capture with its last value.
//! That is right for the solver, and a viewer that draws the whole trace as a measurement shows
//! a flat line nobody recorded. The footer now carries each file source's covered span, after
//! `tshift`, so the viewer can stop the measurement there (omni-schematics#108).

use std::path::PathBuf;
use std::process::Command;

use gsim_samples::{Reader, SourceWindow};

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-window-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `deck` to `t_final` into a samples file and returns the footer's `sources`.
fn sources_of(dir: &std::path::Path, deck: &str, t_final: &str) -> Vec<SourceWindow> {
    let netlist = dir.join("deck.cir");
    std::fs::write(&netlist, deck).unwrap();
    let out = dir.join("run.gsim_samples");
    let output = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .arg(&netlist)
        .args(["--mode", "transient", "--tfinal", t_final, "--dt", "1e-5"])
        .args(["--format", "samples", "--out"])
        .arg(&out)
        .output()
        .expect("failed to run general-simulator binary");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reader = Reader::open(std::fs::read(&out).unwrap()).expect("it opens");
    reader.index().sources.clone()
}

#[test]
fn a_short_capture_held_past_its_end_says_where_it_ends() {
    let dir = scratch("short");
    // 0 to 1 ms in the file, shifted by 0.5 ms, so it covers 0.5 ms to 1.5 ms of a 3 ms run.
    let capture = dir.join("capture.csv");
    std::fs::write(&capture, "t,v\n0,0\n0.0005,1\n0.001,2\n").unwrap();
    let deck = format!(
        "SCOPE kind=filewave path={} outputs=VM after=hold tshift=0.0005\n\
         DRIVE kind=sig2phys domain=voltage in=SCOPE\n\
         V1 in 0 DRIVE\nR1 in 0 1000\n",
        capture.display()
    );
    let sources = sources_of(&dir, &deck, "3e-3");
    assert_eq!(
        sources,
        vec![SourceWindow {
            block: "SCOPE".into(),
            covered: [0.0005, 0.0015],
        }]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_capture_longer_than_the_run_still_reports_its_span() {
    // Present whether or not the capture is shorter than the run: a consumer never infers
    // "covers the whole run" from a missing entry.
    let dir = scratch("long");
    let capture = dir.join("capture.csv");
    std::fs::write(&capture, "t,v\n0,1\n0.01,1\n").unwrap();
    let deck = format!(
        "SCOPE kind=filewave path={} outputs=VM\n\
         DRIVE kind=sig2phys domain=voltage in=SCOPE\n\
         V1 in 0 DRIVE\nR1 in 0 1000\n",
        capture.display()
    );
    let sources = sources_of(&dir, &deck, "1e-3");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].covered, [0.0, 0.01]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_with_no_file_source_says_so_with_an_empty_list() {
    let dir = scratch("none");
    let sources = sources_of(&dir, "V1 in 0 1\nR1 in 0 1000\nC1 in 0 1u\n", "1e-4");
    assert!(sources.is_empty());
    // And the key is written, not left out.
    let bytes = std::fs::read(dir.join("run.gsim_samples")).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("\"sources\":[]"),
        "the footer omits `sources`"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

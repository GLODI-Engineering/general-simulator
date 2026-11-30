//! A block can publish a value the circuit does not carry (#65).
//!
//! Until now a block that computed something could only fold it into an output signal and hope
//! a rule was written against the number — so an estimated flux, a computed temperature or a
//! state machine's state had to become a circuit-facing output, or stay invisible.

use std::io::Write;
use std::process::Command;

use cscript_ffi::CScriptRegistry;

/// Compiles a block from `body`, which is spliced into `cscript_output`. Returns its stem.
fn block(
    name: &str,
    body: &str,
    implement_host: bool,
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let cc = ["cc", "gcc", "clang"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })?;
    let dir = std::env::temp_dir().join(format!("gsim-watch-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let header = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("include");
    let source = dir.join("blk.c");
    let prologue = if implement_host {
        "#define GSIM_CSCRIPT_IMPLEMENT_HOST\n#include \"gsim_cscript.h\"\n"
    } else {
        // Deliberately not including the header: a library written before reporting existed.
        "#include <stddef.h>\n"
    };
    let mut file = std::fs::File::create(&source).unwrap();
    file.write_all(
        format!(
            "{prologue}\
             int cscript_arity(int *i, int *o) {{ *i = 1; *o = 1; return 0; }}\n\
             void *cscript_start(void) {{ return 0; }}\n\
             void cscript_output(void *s, const double *in, int n, double dt, double *out, int m) {{\n\
               (void)s; (void)n; (void)dt; (void)m;\n\
               out[0] = 2.0 * in[0];\n\
               {body}\n\
             }}\n\
             void cscript_free(void *s) {{ (void)s; }}\n"
        )
        .as_bytes(),
    )
    .unwrap();

    let artifact = dir.join(if cfg!(target_os = "macos") {
        "libblk.dylib"
    } else if cfg!(windows) {
        "blk.dll"
    } else {
        "libblk.so"
    });
    let built = Command::new(cc)
        .args(["-shared", "-fPIC", "-O0", "-I"])
        .arg(&header)
        .arg("-o")
        .arg(&artifact)
        .arg(&source)
        .output()
        .ok()?;
    assert!(
        built.status.success(),
        "the fixture did not compile: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    let stem = dir.join("blk");
    Some((dir, stem))
}

#[test]
fn a_published_value_reaches_the_host() {
    let Some((dir, stem)) = block("basic", r#"gsim_watch("half", in[0] * 0.5);"#, true) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).expect("the block loads");

    assert!(
        registry.drain_watches().is_empty(),
        "nothing is published before the block has run"
    );
    let out = instance.call(&[6.0], 1e-6, 1);
    assert_eq!(out, vec![12.0], "the ordinary output still works");
    assert_eq!(registry.drain_watches(), vec![("half".to_string(), 3.0)]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn draining_takes_the_values_once() {
    // The engine drains after each block call and keeps what an accepted step produced. A drain
    // that left the values behind would re-publish a step's values on the next one.
    let Some((dir, stem)) = block("once", r#"gsim_watch("x", 1.0);"#, true) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[1.0], 1e-6, 1);
    assert_eq!(registry.drain_watches().len(), 1);
    assert!(
        registry.drain_watches().is_empty(),
        "a second drain found the same values again"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn several_values_arrive_in_the_order_they_were_published() {
    let Some((dir, stem)) = block(
        "several",
        r#"gsim_watch("a", 1.0); gsim_watch("b", 2.0); gsim_watch("c", 3.0);"#,
        true,
    ) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[0.0], 1e-6, 1);
    assert_eq!(
        registry.drain_watches(),
        vec![
            ("a".to_string(), 1.0),
            ("b".to_string(), 2.0),
            ("c".to_string(), 3.0)
        ]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_library_that_knows_nothing_about_this_still_loads_and_runs() {
    // The whole reason this is an optional symbol: every library compiled before reporting
    // existed must load exactly as it did, with no recompilation and no ABI split.
    let Some((dir, stem)) = block("legacy", "", false) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry
        .instantiate(&stem)
        .expect("an old library still loads");
    assert_eq!(instance.call(&[4.0], 1e-6, 1), vec![8.0]);
    assert!(registry.drain_watches().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_value_that_is_not_a_number_is_dropped_rather_than_published() {
    // A NaN published under a name would travel into a waveform and a rule as if it were a
    // measurement. The block has the bug; the log should not repeat it as data.
    let Some((dir, stem)) = block(
        "nan",
        r#"gsim_watch("bad", 0.0 / 0.0); gsim_watch("good", 1.0);"#,
        true,
    ) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[0.0], 1e-6, 1);
    assert_eq!(registry.drain_watches(), vec![("good".to_string(), 1.0)]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_block_that_does_both_still_computes_its_output() {
    // Reporting is beside the signal path, not in it. A block that watches and reports must
    // return exactly what it would have returned otherwise -- the whole facility is worthless
    // if using it changes the answer.
    let Some((dir, stem)) = block(
        "event",
        r#"gsim_event(GSIM_WARNING, "flux", "saturating"); gsim_watch("x", 2.0);"#,
        true,
    ) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    assert_eq!(instance.call(&[1.0], 1e-6, 1), vec![2.0]);
    assert_eq!(registry.drain_watches(), vec![("x".to_string(), 2.0)]);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// The other half: a block reports something (#65)
// ---------------------------------------------------------------------------

#[test]
fn a_reported_event_reaches_the_host_with_its_severity_and_message() {
    let Some((dir, stem)) = block(
        "event-live",
        r#"gsim_event(GSIM_WARNING, "flux_saturation", "estimated flux above the knee");"#,
        true,
    ) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[1.0], 1e-6, 1);

    let reported = registry.drain_reports();
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].severity, 1, "GSIM_WARNING is 1");
    assert_eq!(reported[0].name, "flux_saturation");
    assert_eq!(reported[0].message, "estimated flux above the knee");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reports_and_watches_are_separate_streams() {
    // A block does both in one call, and neither drains the other: a watched value is a
    // number a rule bounds, a report is something that happened.
    let Some((dir, stem)) = block(
        "both",
        r#"gsim_watch("x", 2.0); gsim_event(GSIM_ERROR, "limit", "clamped");"#,
        true,
    ) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[1.0], 1e-6, 1);

    assert_eq!(registry.drain_watches(), vec![("x".to_string(), 2.0)]);
    let reported = registry.drain_reports();
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].severity, 2, "GSIM_ERROR is 2");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_report_with_no_message_is_still_a_report() {
    // The message is the explanation; the name is the thing that happened. A block that
    // passes an empty one has still said something.
    let Some((dir, stem)) = block("no-message", r#"gsim_event(GSIM_INFO, "mode", "");"#, true)
    else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[0.0], 1e-6, 1);

    let reported = registry.drain_reports();
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].name, "mode");
    assert!(reported[0].message.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_report_with_no_name_is_dropped() {
    // A nameless event cannot become a log line anyone can act on, and inventing a name here
    // would put a word in the author's mouth.
    let Some((dir, stem)) = block(
        "no-name",
        r#"gsim_event(GSIM_WARNING, "", "something");"#,
        true,
    ) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[0.0], 1e-6, 1);
    assert!(registry.drain_reports().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn draining_reports_takes_them_once() {
    let Some((dir, stem)) = block("once-r", r#"gsim_event(GSIM_INFO, "tick", "x");"#, true) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    let mut instance = registry.instantiate(&stem).unwrap();
    instance.call(&[0.0], 1e-6, 1);
    assert_eq!(registry.drain_reports().len(), 1);
    assert!(registry.drain_reports().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

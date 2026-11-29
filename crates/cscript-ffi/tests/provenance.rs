//! A loaded library can be shown to be what it is (#139).
//!
//! A `lib=` names a file; nothing in a netlist says what that file was compiled from or with
//! which constants. A C block is routinely rebuilt per operating point with `-D` defines
//! derived from the same parameters that generate the netlist, so an artifact on disk belongs
//! to *a* circuit — and one built last week, on another branch, or at another sweep point is
//! newer than every source and loads cleanly. The run exits 0 with somebody else's constants.
//!
//! The engine does not judge that here; it records what it loaded, so the failure leaves a
//! trace no front end's check can be bypassed out of.

use std::io::Write;
use std::process::Command;

use cscript_ffi::CScriptRegistry;

/// Compiles a minimal block and returns (dir, the stem the netlist would write).
fn build(name: &str, record: Option<&str>) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let cc = ["cc", "gcc", "clang"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })?;
    let dir = std::env::temp_dir().join(format!("gsim-prov-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let source = dir.join("ctrl.c");
    let mut file = std::fs::File::create(&source).unwrap();
    file.write_all(
        b"#include <stddef.h>\n\
          int cscript_arity(int *i, int *o) { *i = 1; *o = 1; return 0; }\n\
          void *cscript_start(void) { return NULL; }\n\
          void cscript_output(void *s, const double *in, int n, double dt, double *out, int m) {\n\
            (void)s; (void)n; (void)dt; (void)m; out[0] = 2.0 * in[0];\n\
          }\n\
          void cscript_free(void *s) { (void)s; }\n",
    )
    .unwrap();

    // The stem, as a portable netlist writes it -- `lib=<dir>/ctrl`, with no suffix.
    let stem = dir.join("ctrl");
    let artifact = dir.join(if cfg!(target_os = "macos") {
        "libctrl.dylib"
    } else if cfg!(windows) {
        "ctrl.dll"
    } else {
        "libctrl.so"
    });
    let built = Command::new(cc)
        .args(["-shared", "-fPIC", "-O0", "-o"])
        .arg(&artifact)
        .arg(&source)
        .output()
        .ok()?;
    if !built.status.success() {
        return None;
    }
    if let Some(text) = record {
        let mut name = artifact.clone().into_os_string();
        name.push(".gsim-build.json");
        std::fs::write(std::path::PathBuf::from(name), text).unwrap();
    }
    Some((dir, stem))
}

#[test]
fn a_loaded_library_says_which_file_it_actually_is() {
    let Some((dir, stem)) = build("resolved", None) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    registry.instantiate(&stem).expect("the block loads");

    let loaded = registry.loaded();
    assert_eq!(loaded.len(), 1);
    // The netlist wrote a stem; the file is a platform-specific name. A reader of the log needs
    // the second, and only the loader knows it.
    assert_eq!(loaded[0].declared, stem);
    assert_ne!(
        loaded[0].resolved, stem,
        "the resolved path is the stem again"
    );
    assert!(
        loaded[0].resolved.is_file(),
        "the resolved path is not a file: {:?}",
        loaded[0].resolved
    );
    assert!(
        loaded[0].build_record.is_none(),
        "a hand-compiled library has no record, and that is not an error"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_build_record_beside_the_artifact_is_carried_verbatim() {
    // Decision 0009 writes the resolved defines *themselves*, not a digest, so a mismatch can
    // say which define disagrees and what each side says. Carried as text: this crate has no
    // business deciding what a well-formed record is.
    let record = r#"{"step":"ctrl","defines":["L_F=2.8e-06","FSW=250000"]}"#;
    let Some((dir, stem)) = build("record", Some(record)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    registry.instantiate(&stem).expect("the block loads");

    let loaded = registry.loaded();
    assert_eq!(loaded[0].build_record.as_deref(), Some(record));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_record_that_is_not_json_is_still_reported() {
    // Evidence, not validation. A record this crate could not parse is still worth putting in
    // front of a human, and refusing the run over it would make a diagnostic into an outage.
    let Some((dir, stem)) = build("garbage", Some("not json at all")) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    registry.instantiate(&stem).expect("the block still loads");
    assert_eq!(
        registry.loaded()[0].build_record.as_deref(),
        Some("not json at all")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_blocks_sharing_one_library_are_reported_once() {
    // The registry caches by path, and the question "which artifacts did this run load" has one
    // answer per artifact however many blocks used it.
    let Some((dir, stem)) = build("shared", None) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let mut registry = CScriptRegistry::new();
    registry.instantiate(&stem).unwrap();
    registry.instantiate(&stem).unwrap();
    assert_eq!(registry.loaded().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

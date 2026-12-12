//! An `octfunc` block whose function name or parameter count disagrees with the block says so
//! (#276).
//!
//! Octave calls a function file by its file name and runs the first function in it, whatever
//! its `function` line says, so `function=foo` on a `foo.m` defining `bar` ran `bar` and exited
//! 0 in silence. And a function taking two parameters on a block wiring one failed with
//! Octave's `'v' undefined`, which does not say the block wires one input. Driven through the
//! binary, because both are about what a user running the deck reads.

use std::process::Command;

/// Writes `file` (named `<stem>.m`) and a deck with one `octfunc` block naming `function`,
/// wiring one constant input; runs it for two steps.
fn run(name: &str, stem: &str, file: &str, function: &str) -> (Option<i32>, String, String) {
    let dir = std::env::temp_dir().join(format!("gsim-octfunc-276-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{stem}.m")), file).unwrap();
    std::fs::write(
        dir.join("case.cir"),
        format!(
            "V1 a 0 1\nR1 a 0 1k\nU kind=const value=3\n\
             F kind=octfunc path=./{stem}.m function={function} inputs=U\n"
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(&dir)
        .args([
            "case.cir",
            "--mode",
            "transient",
            "--tfinal",
            "2e-6",
            "--dt",
            "1e-6",
            "--events",
            "events.jsonl",
        ])
        .output()
        .expect("failed to run general-simulator");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default(),
    )
}

#[test]
fn a_function_name_the_file_does_not_define_is_a_warning_naming_both() {
    let (code, stderr, events) = run(
        "name",
        "foo",
        "function y = bar(u)\n  y = 2*u;\nend\n",
        "foo",
    );
    // Not refused: the file's function is what runs, and the run completes.
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        stderr.contains(
            "warning: block `F` names the function `foo`, and ./foo.m defines `bar`; Octave runs \
             the file's function under the file's name, so `bar` is what runs"
        ),
        "{stderr}"
    );
    assert!(
        events.contains("\"code\":\"oct-function-name-differs\""),
        "{events}"
    );
    assert!(events.contains("\"severity\":\"warning\""), "{events}");
}

#[test]
fn a_matching_name_says_nothing() {
    let (code, stderr, events) = run(
        "same",
        "dbl",
        "% doubles\nfunction y = dbl(u)\n  y = 2*u;\nend\n",
        "dbl",
    );
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!stderr.contains("warning"), "{stderr}");
    assert!(!events.contains("oct-function-name-differs"), "{events}");
}

#[test]
fn a_function_taking_more_parameters_than_the_block_wires_says_both_counts_first() {
    let (code, stderr, _) = run(
        "arity",
        "two",
        "function y = two(u, v)\n  y = u + v;\nend\n",
        "two",
    );
    assert_eq!(code, Some(1), "{stderr}");
    let ours = stderr
        .find("block `F` wires 1 input(s); `two` takes 2.")
        .unwrap_or_else(|| panic!("{stderr}"));
    let octaves = stderr
        .find("'v' undefined")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(ours < octaves, "{stderr}");
}

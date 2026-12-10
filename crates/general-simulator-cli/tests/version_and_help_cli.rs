//! `--version` and `--help`, and what happens to a flag typed before the netlist.
//!
//! Every argument used to be a netlist path to this CLI, so `--version` came back as
//! `error: reading --version: No such file or directory` with status 1. That is not a
//! cosmetic problem: anything probing the binary to decide whether it works read that as
//! "not a working solver". The VS Code front end's own discovery did exactly that, and
//! rejected every binary it was pointed at.

use std::process::Command;

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args(args)
        .output()
        .expect("failed to run general-simulator binary");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn version_succeeds_and_names_the_program_not_the_crate() {
    for flag in ["--version", "-V"] {
        let (ok, stdout, stderr) = run(&[flag]);
        assert!(ok, "{flag} must exit 0; stderr: {stderr}");
        // The crate is `general-simulator-cli`; the binary it produces, and the name
        // anything searching for it uses, is `general-simulator`.
        assert!(
            stdout.starts_with("general-simulator "),
            "{flag} printed {stdout:?}"
        );
        assert!(
            !stdout.contains("general-simulator-cli"),
            "{flag} leaked the crate name: {stdout:?}"
        );
        assert_eq!(stdout.lines().count(), 1, "{flag} printed more than a line");
        assert!(stderr.is_empty(), "{flag} wrote to stderr: {stderr:?}");
    }
}

#[test]
fn help_succeeds_on_stdout_and_covers_every_flag_the_parser_accepts() {
    for flag in ["--help", "-h"] {
        let (ok, stdout, stderr) = run(&[flag]);
        assert!(ok, "{flag} must exit 0; stderr: {stderr}");
        assert!(stderr.is_empty(), "{flag} wrote to stderr: {stderr:?}");

        // Asking for help is not a misuse, so it goes to stdout with a passing status --
        // the opposite of `usage()`, which is for arguments that really are wrong.
        assert!(stdout.contains("USAGE"), "{flag} has no synopsis: {stdout}");

        // Every flag the argument loop accepts has to appear, or the help is already
        // drifting from the parser.
        for expected in [
            "--devices",
            "--mode",
            "--tfinal",
            "--dt",
            "--dt-max",
            "--dt-min",
            "--dt-init",
            "--reltol",
            "--abstol",
            "--max-steps",
            "--format",
            "--out",
            "--out-every",
            "--checkpoint-out",
            "--checkpoint-every",
            "--resume",
            "--progress",
            "--help",
            "--version",
        ] {
            assert!(stdout.contains(expected), "{flag} omits {expected}");
        }

        // Defaults are the part a reader cannot infer.
        assert!(stdout.contains("[default: dc]"), "no --mode default");
        assert!(stdout.contains("[default: csv]"), "no --format default");
    }
}

#[test]
fn a_flag_before_the_netlist_says_so_instead_of_blaming_a_missing_file() {
    // Previously: `error: reading --tfinal: No such file or directory`, which names the
    // wrong problem -- the flag is in the wrong place and the netlist is absent.
    let (ok, _stdout, stderr) = run(&["--tfinal", "1e-3"]);
    assert!(!ok, "a flag before the netlist must fail");
    assert!(
        stderr.contains("unrecognized argument '--tfinal'"),
        "stderr was: {stderr}"
    );
    assert!(
        stderr.contains("netlist path comes first"),
        "the message must say where the netlist goes: {stderr}"
    );
    assert!(
        !stderr.contains("No such file or directory"),
        "it must not blame a missing file: {stderr}"
    );
}

#[test]
fn no_arguments_still_prints_the_usage_text() {
    let (ok, _stdout, stderr) = run(&[]);
    assert!(!ok);
    assert!(
        stderr.contains("usage: general-simulator <netlist>"),
        "{stderr}"
    );
}

/// `--capabilities` says what *this* binary can run, so a front end does not have to find out
/// by failing.
///
/// The question it answers is not cosmetic. `kind=pyblock` and `kind=pyfunc` need a
/// `--features python` build, and **the binary the release workflow publishes is not one** --
/// deliberately, because linking against one specific libpython would make it a worse download.
/// So a user who downloads a release, or who follows the build line in a front end's own
/// setting description, gets an engine that silently excludes the two most-used extensibility
/// blocks. Until now the only way to discover that was to draw a sheet, press Run and read
/// `PythonSupportNotCompiledIn`.
///
/// `--help` cannot answer it: its text says `kind=pyblock and kind=pyfunc need a --features
/// python build of this binary` whatever this binary is, so screen-scraping it tells a caller
/// nothing about the binary in front of them.
#[test]
fn capabilities_says_whether_this_binary_can_run_a_python_block() {
    let (ok, stdout, stderr) = run(&["--capabilities"]);
    assert!(ok, "--capabilities must exit 0; stderr: {stderr}");
    assert!(
        stderr.is_empty(),
        "--capabilities wrote to stderr: {stderr:?}"
    );

    // `key=value`, one per line: greppable from a shell, parseable in four lines of any
    // language, and extensible without breaking a reader that does not know a new key.
    let fields: std::collections::BTreeMap<&str, &str> = stdout
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect();

    assert_eq!(
        fields.get("program"),
        Some(&"general-simulator"),
        "no program name: {stdout}"
    );
    assert!(fields.contains_key("version"), "no version: {stdout}");
    assert_eq!(
        fields.get("python"),
        Some(&if cfg!(feature = "python") {
            "yes"
        } else {
            "no"
        }),
        "`python` does not report this build's own feature set: {stdout}"
    );
    // Octave is a subprocess, so the binary is always *able* to try; whether `octave-cli` is on
    // PATH is a different question and not one a build can answer.
    assert_eq!(
        fields.get("octave"),
        Some(&"subprocess"),
        "`octave` does not say how Octave is reached: {stdout}"
    );
    assert_eq!(
        fields.get("cscript"),
        Some(&"load-only"),
        "`cscript` does not say that this binary never compiles: {stdout}"
    );
}

/// The answer is machine-readable and stays so: every line is `key=value` with no blanks, no
/// prose and no banner. A front end that regexes prose is a front end that breaks on a reword.
#[test]
fn capabilities_is_only_key_equals_value_lines() {
    let (_, stdout, _) = run(&["--capabilities"]);
    assert!(!stdout.trim().is_empty(), "--capabilities printed nothing");
    for line in stdout.lines() {
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("`{line}` is not key=value"));
        assert!(
            !key.is_empty() && !value.is_empty(),
            "`{line}` has an empty half"
        );
        assert!(
            key.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
            "`{key}` is not a lowercase key"
        );
    }
}

/// `--help` lists it, because a flag nobody can find is a flag nobody uses.
#[test]
fn help_mentions_capabilities() {
    let (_, stdout, _) = run(&["--help"]);
    assert!(
        stdout.contains("--capabilities"),
        "--help omits it: {stdout}"
    );
}

// ---------------------------------------------------------------------------
// Finding the C-script header without a checkout (#138)
// ---------------------------------------------------------------------------

/// `cscript.md` tells a user to compile with `-I <the include directory>`, and until #138
/// nothing could fill that in: no flag, no environment variable, and the published
/// `cscript-ffi` crate carries no `include/`. A front end that is a Rust program can call
/// `cscript_ffi::header()`; the schematic editor is not one.
#[test]
fn the_binary_hands_over_the_header_it_tells_users_to_include() {
    let (ok, stdout, stderr) = run(&["--cscript-header"]);
    assert!(ok, "--cscript-header must exit 0; stderr: {stderr}");
    assert!(
        stderr.trim().is_empty(),
        "--cscript-header wrote to stderr: {stderr:?}"
    );
    // The prototypes a block implements. Not a substring of prose: these are the symbols a
    // compiler needs declared, and a header missing one is a header that does not do its job.
    for symbol in [
        "cscript_arity",
        "cscript_start",
        "cscript_output",
        "cscript_free",
    ] {
        assert!(
            stdout.contains(symbol),
            "the printed header does not declare `{symbol}`: {stdout:.200}"
        );
    }
    assert!(
        stdout.contains("GSIM_CSCRIPT_H"),
        "the printed header has no include guard, so including it twice would break"
    );
}

/// Written to stdout verbatim and alone, because the caller redirects it into a file.
#[test]
fn the_printed_header_is_the_file_and_nothing_else() {
    let (_, stdout, _) = run(&["--cscript-header"]);
    assert!(
        stdout.starts_with("/*"),
        "the header does not begin with its own comment, so something was printed before it"
    );
    assert!(
        !stdout.contains("program=general-simulator"),
        "the header carries banner output, which would land in the file the caller writes"
    );
}

/// `--capabilities` says the header can be had, so a front end knows the flag is there without
/// parsing `--help`. Always true: the text is embedded at compile time, so no packaging can
/// take it away.
#[test]
fn capabilities_says_the_header_is_embedded() {
    let (_, stdout, _) = run(&["--capabilities"]);
    assert!(
        stdout.lines().any(|line| line == "cscript_header=embedded"),
        "--capabilities does not advertise the embedded header: {stdout}"
    );
}

/// And names an include directory **only when one exists**, because a `-I` pointing at a
/// directory that is not there turns a build into a confusing error about a missing header.
///
/// This test is run from a checkout, so the key must be present and must be real. A downloaded
/// binary with no `include/` beside it legitimately omits the key, which is why a reader is
/// told to treat it as optional.
#[test]
fn capabilities_names_an_include_directory_that_actually_holds_the_header() {
    let (_, stdout, _) = run(&["--capabilities"]);
    let named = stdout
        .lines()
        .find_map(|line| line.strip_prefix("cscript_include="))
        .expect("built from a checkout, so an include directory exists and must be named");
    let header = std::path::Path::new(named).join("gsim_cscript.h");
    assert!(
        header.is_file(),
        "`cscript_include={named}` does not hold gsim_cscript.h"
    );
}

/// The two paths agree. A caller may take either -- write the header beside its source, or
/// point `-I` at the directory -- and must not get two different ABIs for doing so.
#[test]
fn the_printed_header_is_the_one_in_the_named_directory() {
    let (_, capabilities, _) = run(&["--capabilities"]);
    let (_, printed, _) = run(&["--cscript-header"]);
    let named = capabilities
        .lines()
        .find_map(|line| line.strip_prefix("cscript_include="))
        .expect("an include directory is named in a checkout");
    let on_disk = std::fs::read_to_string(std::path::Path::new(named).join("gsim_cscript.h"))
        .expect("the named directory holds the header");
    assert_eq!(
        printed, on_disk,
        "the printed header and the one in `cscript_include` are different files"
    );
}

/// `--help` lists it, because a flag nobody can find is a flag nobody uses.
#[test]
fn help_mentions_the_header_flag() {
    let (_, stdout, _) = run(&["--help"]);
    assert!(
        stdout.contains("--cscript-header"),
        "--help does not mention --cscript-header: {stdout}"
    );
}

/// A block author and a front end both need to know what a block may report back, without
/// reading the header or guessing from a version number (#65).
#[test]
fn capabilities_says_what_a_cscript_block_may_report() {
    let (_, stdout, _) = run(&["--capabilities"]);
    // Both halves of #65 are delivered now, and the key says so. It moved from `watch` to
    // `watch,event` in the same commit that wired the second -- a capability and the behaviour
    // behind it cannot be allowed to drift, since the whole point of the key is that a caller
    // trusts it instead of guessing from a version number.
    let reported = stdout
        .lines()
        .find_map(|line| line.strip_prefix("cscript_report="))
        .expect("--capabilities says what a cscript block may report");
    let kinds: Vec<&str> = reported.split(',').collect();
    assert!(
        kinds.contains(&"watch"),
        "watching is not advertised: {stdout}"
    );
    assert!(
        kinds.contains(&"event"),
        "reporting is not advertised: {stdout}"
    );
}

/// And where it says which artifact a block's `lib=` actually resolved to (#139).
///
/// The same contract as the key above, for the same reason: a front end that wants to show a
/// result's provenance must be able to ask whether this binary leaves any, rather than inferring
/// it from a version number.
#[test]
fn capabilities_says_where_it_reports_what_it_loaded() {
    let (_, stdout, _) = run(&["--capabilities"]);
    let where_said = stdout
        .lines()
        .find_map(|line| line.strip_prefix("cscript_provenance="))
        .expect("--capabilities says where the loaded artifact is reported");
    let surfaces: Vec<&str> = where_said.split(',').collect();
    assert!(
        surfaces.contains(&"log"),
        "the run log is the surface every caller has, and it is not advertised: {stdout}"
    );
    assert!(
        surfaces.contains(&"events"),
        "the events log carries a record per artifact, and it is not advertised: {stdout}"
    );
}

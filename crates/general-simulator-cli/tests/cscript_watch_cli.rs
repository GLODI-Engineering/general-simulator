//! A `cscript` block publishes a value and an ordinary rule bounds it (#65).
//!
//! This is the half of #65 the issue calls "the smaller and arguably more useful": a block
//! exposes an internal quantity — an estimated flux, a computed temperature, a state machine's
//! state — without it becoming a circuit-facing output. Before this, the only way to get such a
//! number out was to declare it as an output and hope a rule was written against it.
//!
//! Driven through the binary, because the claim is about what a deck can say.

use std::io::Write;
use std::process::Command;

fn compiler() -> Option<&'static str> {
    ["cc", "gcc", "clang"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// A block whose output is `2*u` and which publishes `u/4` under `flux_est`.
fn fixture(name: &str) -> Option<std::path::PathBuf> {
    let cc = compiler()?;
    let dir = std::env::temp_dir().join(format!("gsim-watchcli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let header = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("cscript-ffi")
        .join("include");
    let source = dir.join("flux.c");
    let mut file = std::fs::File::create(&source).unwrap();
    file.write_all(
        b"#define GSIM_CSCRIPT_IMPLEMENT_HOST\n\
          #include \"gsim_cscript.h\"\n\
          int cscript_arity(int *i, int *o) { *i = 1; *o = 1; return 0; }\n\
          void *cscript_start(void) { return 0; }\n\
          void cscript_output(void *s, const double *in, int n, double dt, double *out, int m) {\n\
            (void)s; (void)n; (void)dt; (void)m;\n\
            gsim_watch(\"flux_est\", in[0] * 0.25);\n\
            if (in[0] * 0.25 > 1.0) {\n\
              gsim_event(GSIM_ERROR, \"flux_saturation\", \"estimated flux is above the knee\");\n\
            }\n\
            out[0] = 2.0 * in[0];\n\
          }\n\
          void cscript_free(void *s) { (void)s; }\n\
          void *cscript_clone(void *s) { (void)s; return 0; }\n",
    )
    .unwrap();

    let artifact = dir.join(if cfg!(target_os = "macos") {
        "libflux.dylib"
    } else if cfg!(windows) {
        "flux.dll"
    } else {
        "libflux.so"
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
    Some(dir)
}

fn run(dir: &std::path::Path, deck: &str) -> (i32, String) {
    run_with(dir, deck, &["--dt", "1e-5"])
}

/// The same run with the stepping flags the caller chooses, so the **adaptive** path can be
/// exercised as well as the fixed one. The run loop accepts a step in two places and each
/// forwards a block's reports separately.
fn run_with(dir: &std::path::Path, deck: &str, stepping: &[&str]) -> (i32, String) {
    std::fs::write(dir.join("case.cir"), deck).unwrap();
    let mut args = vec!["case.cir", "--mode", "transient", "--tfinal", "3e-5"];
    args.extend_from_slice(stepping);
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(dir)
        .args(&args)
        .output()
        .expect("failed to run general-simulator");
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// A deck whose constant feeds the block. `8` puts the estimated flux above the knee the
/// fixture reports on; `2` keeps it below, which is what a test about something *else* wants.
fn deck_with(value: &str) -> String {
    DECK.replace("value=8", &format!("value={value}"))
}

const DECK: &str = "V1 n1 0 SIN(0 10 1k)\n\
                    R1 n1 n2 1k\n\
                    C1 n2 0 1u\n\
                    SRC kind=const value=8\n\
                    G1 kind=cscript lib=./libflux inputs=SRC\n";

#[test]
fn a_rule_can_bound_a_value_the_circuit_does_not_carry() {
    let Some(dir) = fixture("bound") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    // 8 * 0.25 = 2, bounded at 1. Nothing on the sheet carries this number: it is the block's
    // own, and before #65 the only way to reach it was to make it an output.
    let deck = format!("{DECK}FLUX kind=rule type=above target=G1.flux_est max=1 severity=error\n");
    let (code, said) = run(&dir, &deck);

    assert_ne!(
        code, 0,
        "an error-severity rule that fired must fail the run: {said}"
    );
    assert!(
        said.contains("G1.flux_est"),
        "the report does not name the published value: {said}"
    );
    // The number itself, not merely that something fired: a rule reporting the wrong value is
    // the failure this whole family is about.
    assert!(
        said.contains("2.0000"),
        "the reported value is not the published one: {said}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_same_deck_passes_when_the_bound_allows_it() {
    let Some(dir) = fixture("pass") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    // Below the knee, so the block reports nothing and this test is about the *rule* -- which
    // is what it was always about. The fixture gained a report after this was written, and for
    // an input of 8 the run would now fail for a reason that has nothing to do with the bound.
    let deck = format!(
        "{}FLUX kind=rule type=above target=G1.flux_est max=5 severity=error\n",
        deck_with("2")
    );
    let (code, said) = run(&dir, &deck);
    assert_eq!(code, 0, "a bound the value respects must not fail: {said}");
    assert!(
        !said.contains("flux_saturation"),
        "the block reported below the knee, so this is not a test about the bound: {said}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn publishing_does_not_disturb_the_block_s_own_output() {
    // The ordinary signal path is untouched: `G1` is still 2*8.
    let Some(dir) = fixture("output") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    std::fs::write(dir.join("case.cir"), DECK).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(&dir)
        .args([
            "case.cir",
            "--mode",
            "transient",
            "--tfinal",
            "3e-5",
            "--dt",
            "1e-5",
            "--format",
            "csv",
        ])
        .output()
        .unwrap();
    let csv = String::from_utf8_lossy(&out.stdout);
    let last = csv.lines().last().expect("a waveform was printed");
    assert!(last.ends_with(",16"), "G1 is not 2*8 any more: {last}");

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// The other half: a block reports, and the report reaches the log (#65)
// ---------------------------------------------------------------------------

#[test]
fn a_block_s_report_reaches_the_console_naming_the_block_and_what_it_said() {
    // The fixture reports when its estimated flux exceeds the knee, which it does for an input
    // of 8. Until now a block that noticed something could only fold it into an output signal
    // and hope a rule was written against the number.
    let Some(dir) = fixture("report") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (_code, said) = run(&dir, DECK);

    assert!(
        said.contains("G1.flux_saturation"),
        "the report does not name the block and the observation: {said}"
    );
    assert!(
        said.contains("estimated flux is above the knee"),
        "the block's own message is missing: {said}"
    );
    // A report is not a comparison, and must not print as one. `at 0.0000 limit 0.0000` would
    // be claiming a comparison that never happened.
    assert!(
        !said.contains("limit 0.0000"),
        "a report printed as though it compared something: {said}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_error_a_block_reported_fails_the_run_even_with_no_rules_in_the_deck() {
    // `--fail-on error` must mean what it says when the error came from a block. This deck
    // declares no `kind=rule` card at all, so there is no reporter to tally it -- the tally has
    // to exist anyway, or a block's error would be printed and then ignored.
    let Some(dir) = fixture("failon") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(&dir, DECK);
    assert_ne!(
        code, 0,
        "an error-severity report must fail the run: {said}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_report_below_the_threshold_does_not_fail_the_run() {
    // The control. Without it the test above passes against an implementation that fails every
    // run with a reporting block.
    let Some(dir) = fixture("info") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    // The same block, with a source that only ever reports at `info`.
    let source = std::fs::read_to_string(dir.join("flux.c"))
        .unwrap()
        .replace("GSIM_ERROR", "GSIM_INFO");
    std::fs::write(dir.join("flux.c"), source).unwrap();
    let cc = compiler().expect("a compiler was found above");
    let header = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("cscript-ffi")
        .join("include");
    let artifact = dir.join(if cfg!(target_os = "macos") {
        "libflux.dylib"
    } else if cfg!(windows) {
        "flux.dll"
    } else {
        "libflux.so"
    });
    let built = std::process::Command::new(cc)
        .args(["-shared", "-fPIC", "-O0", "-I"])
        .arg(&header)
        .arg("-o")
        .arg(&artifact)
        .arg(dir.join("flux.c"))
        .output()
        .expect("the rebuild runs");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );

    let (code, said) = run(&dir, DECK);
    assert_eq!(
        code, 0,
        "an info-severity report must not fail the run: {said}"
    );
    assert!(
        said.contains("G1.flux_saturation"),
        "the report was not printed at all: {said}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_report_survives_the_adaptive_path_too() {
    // The run loop accepts a step in two places -- the fixed path and the adaptive one -- and
    // each forwards a block's reports separately. A mutation that removed the forward from the
    // adaptive branch broke **no test at all**, which is what prompted this one: a block under
    // `--dt-min`/`--dt-max` would have reported into nothing and nobody would have known.
    //
    // The adaptive path also requires `cscript_clone`, because the engine clones a block's
    // state to try a step it may reject -- the same mechanism that makes holding a report until
    // the step is accepted necessary in the first place.
    let Some(dir) = fixture("adaptive") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run_with(&dir, DECK, &["--dt-min", "1e-7", "--dt-max", "1e-5"]);

    assert!(
        said.contains("G1.flux_saturation"),
        "a block's report did not survive the adaptive path: {said}"
    );
    assert!(
        said.contains("estimated flux is above the knee"),
        "the message was lost on the adaptive path: {said}"
    );
    assert_ne!(
        code, 0,
        "the error-severity report must still fail the run: {said}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

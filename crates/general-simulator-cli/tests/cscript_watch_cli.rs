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
            out[0] = 2.0 * in[0];\n\
          }\n\
          void cscript_free(void *s) { (void)s; }\n",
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
    std::fs::write(dir.join("case.cir"), deck).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(dir)
        .args([
            "case.cir",
            "--mode",
            "transient",
            "--tfinal",
            "3e-5",
            "--dt",
            "1e-5",
        ])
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
    let deck = format!("{DECK}FLUX kind=rule type=above target=G1.flux_est max=5 severity=error\n");
    let (code, said) = run(&dir, &deck);
    assert_eq!(code, 0, "a bound the value respects must not fail: {said}");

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

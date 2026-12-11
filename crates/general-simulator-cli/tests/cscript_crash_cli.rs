//! A fatal signal inside a C-script library names the block, the entry point, the instant and
//! the step before the process dies (#272).
//!
//! Before this the process ended with status 139 and an empty stderr. Driven through the binary,
//! because the claim is about what a user running a deck sees. Unix only: see
//! `cscript_ffi::crash_report` for the Windows gap.
#![cfg(unix)]

use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;

fn compiler() -> Option<&'static str> {
    ["cc", "gcc", "clang"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// A library whose `body` runs inside `cscript_output` on its third call.
fn fixture(name: &str, body: &str) -> Option<std::path::PathBuf> {
    let cc = compiler()?;
    let dir = std::env::temp_dir().join(format!("gsim-crashcli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let header = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("cscript-ffi")
        .join("include");
    let source = dir.join("crash.c");
    let mut file = std::fs::File::create(&source).unwrap();
    write!(
        file,
        "#include \"gsim_cscript.h\"\n\
         void *cscript_start(void) {{ return 0; }}\n\
         void cscript_output(void *s, const double *in, int n, double dt, double *out, int m) {{\n\
           (void)s; (void)n; (void)dt; (void)m;\n\
           static int calls;\n\
           if (++calls == 3) {{ {body} }}\n\
           out[0] = in[0];\n\
         }}\n"
    )
    .unwrap();
    let artifact = dir.join(if cfg!(target_os = "macos") {
        "libcrash.dylib"
    } else {
        "libcrash.so"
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
    std::fs::write(
        dir.join("case.cir"),
        "V1 a 0 1\nR1 a 0 1k\nU kind=const value=1\nCTL kind=cscript lib=./libcrash inputs=U outputs=CTL\n",
    )
    .unwrap();
    Some(dir)
}

fn run(dir: &std::path::Path) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(dir)
        .args([
            "case.cir",
            "--mode",
            "transient",
            "--tfinal",
            "1e-5",
            "--dt",
            "1e-6",
        ])
        .output()
        .expect("failed to run general-simulator");
    (
        out.status.signal(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_segfault_in_a_library_names_the_block_and_still_ends_the_process_by_the_signal() {
    let Some(dir) = fixture("segv", "volatile int *p = 0; *p = 1;") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (signal, stderr) = run(&dir);
    // SIGSEGV is 11 and SIGFPE 8 on Linux and macOS alike.
    assert_eq!(signal, Some(11), "{stderr}");
    assert!(
        stderr.contains(
            "the C-script block `CTL` (./libcrash) crashed with SIGSEGV (an invalid memory access) \
             inside `cscript_output`, at t = 3e-6 s, step 2"
        ),
        "{stderr}"
    );
}

#[test]
fn an_integer_division_by_zero_in_a_library_is_named_as_an_arithmetic_fault() {
    // x86 raises SIGFPE for an integer division by zero; other architectures return a value
    // instead, and then there is nothing to report.
    if !cfg!(any(target_arch = "x86_64", target_arch = "x86")) {
        return;
    }
    let Some(dir) = fixture("fpe", "volatile int z = 0; out[0] = 1 / z; return;") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (signal, stderr) = run(&dir);
    assert_eq!(signal, Some(8), "{stderr}");
    assert!(
        stderr.contains("`CTL` (./libcrash) crashed with SIGFPE"),
        "{stderr}"
    );
}

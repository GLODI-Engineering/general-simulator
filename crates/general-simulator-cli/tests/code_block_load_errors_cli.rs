//! A code block missing a function its `xc_count` requires says which functions, in the block
//! author's terms (#274).
//!
//! The messages named `CScriptRegistry::instantiate_xc`, a Rust function nobody writing a block
//! has heard of. Driven through the binary, because the claim is about what the author reads.

use std::process::Command;

fn compiler() -> Option<&'static str> {
    ["cc", "gcc", "clang"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// A library exporting only `cscript_start`, and a deck declaring it with `extra` fields.
fn run_bare_library(name: &str, extra: &str) -> Option<String> {
    let cc = compiler()?;
    let dir = std::env::temp_dir().join(format!("gsim-loaderr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("bare.c"),
        "void *cscript_start(void) { return 0; }\n",
    )
    .unwrap();
    let artifact = dir.join(if cfg!(target_os = "macos") {
        "libbare.dylib"
    } else if cfg!(windows) {
        "bare.dll"
    } else {
        "libbare.so"
    });
    let built = Command::new(cc)
        .args(["-shared", "-fPIC", "-o"])
        .arg(&artifact)
        .arg(dir.join("bare.c"))
        .output()
        .ok()?;
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    std::fs::write(
        dir.join("case.cir"),
        format!("V1 a 0 1\nR1 a 0 1k\nU kind=const value=1\nC kind=cscript lib=./libbare inputs=U {extra}\n"),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(&dir)
        .args([
            "case.cir",
            "--mode",
            "transient",
            "--tfinal",
            "1e-6",
            "--dt",
            "1e-6",
        ])
        .output()
        .expect("failed to run general-simulator");
    assert!(!out.status.success());
    Some(String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn a_library_without_cscript_output_says_what_xc_count_0_requires() {
    let Some(stderr) = run_bare_library("plain", "") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    assert!(
        stderr.contains(
            "missing required symbol `cscript_output`: the block's `xc_count` is 0, so the \
             library must export `cscript_output`; with `xc_count` above 0 it must export \
             `cscript_derivative` and `cscript_output_xc` instead"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("Registry"), "{stderr}");
}

#[test]
fn a_library_without_cscript_derivative_says_what_xc_count_above_0_requires() {
    let Some(stderr) = run_bare_library("xc", "xc_count=1") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    assert!(
        stderr.contains(
            "missing required symbol `cscript_derivative`: the block's `xc_count` is above 0"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("Registry"), "{stderr}");
}

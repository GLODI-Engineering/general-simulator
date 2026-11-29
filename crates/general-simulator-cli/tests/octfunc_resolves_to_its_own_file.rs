//! An `octfunc` block runs the file its netlist names, or refuses (#123).
//!
//! The defect this pins was the worst class available here: the run **succeeded**, exited 0 and
//! produced a complete waveform computed by a file the netlist never mentioned. Octave resolves
//! a function name against its whole search path and the working directory comes first, so
//! `path=` only added one more place the name might be found.
//!
//! Driven through the binary rather than the library, because "exit 0 with plausible numbers"
//! is a property of the whole run and that is what a user experiences.

use std::io::Write;
use std::process::Command;

/// Two directories, each defining `dbl2` differently: 999 here, `2*u` there.
fn fixture(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("gsim-octfunc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let here = root.join("here");
    let other = root.join("other");
    std::fs::create_dir_all(&here).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let write = |dir: &std::path::Path, body: &str| {
        let mut file = std::fs::File::create(dir.join("dbl2.m")).unwrap();
        file.write_all(format!("function y = dbl2(u)\n  {body}\nend\n").as_bytes())
            .unwrap();
    };
    write(&here, "y = 999;");
    write(&other, "y = 2*u;");
    (root, here, other)
}

/// The netlist from the issue, with the path spelled relative to the working directory.
fn netlist(path: &str) -> String {
    format!(
        "V1 n1 0 SIN(0 10 1k)\n\
         R1 n1 n2 1k\n\
         C1 n2 0 1u\n\
         SRC kind=const value=3\n\
         G1 kind=octfunc path={path} function=dbl2 inputs=SRC outputs=y\n"
    )
}

fn run_in(dir: &std::path::Path, deck: &str, name: &str) -> (bool, String, String) {
    let file = dir.join(name);
    std::fs::write(&file, deck).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(dir)
        .args([
            name,
            "--mode",
            "transient",
            "--tfinal",
            "2e-5",
            "--dt",
            "1e-5",
            "--format",
            "csv",
            "--out",
            "out.csv",
        ])
        .output()
        .expect("failed to run general-simulator");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn octave_available() -> bool {
    Command::new("octave-cli")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

#[test]
fn a_shadowed_function_refuses_and_names_both_files() {
    if !octave_available() {
        eprintln!("skipping: octave-cli is not on PATH");
        return;
    }
    let (root, here, _other) = fixture("shadowed");
    // Run from `here`, which holds its own `dbl2.m` -- the working directory Octave searches
    // first. This is exactly the measurement in #123.
    let (ok, stdout, stderr) = run_in(&here, &netlist("../other/dbl2.m"), "case.cir");
    let said = format!("{stdout}{stderr}");

    assert!(
        !ok,
        "the run must not succeed: it would compute a complete answer from ../here/dbl2.m"
    );
    // Both files, because the user has to see which one was going to run.
    assert!(
        said.contains("other/dbl2.m"),
        "the refusal does not name the file the netlist declared: {said}"
    );
    assert!(
        said.contains("here/dbl2.m"),
        "the refusal does not name the file Octave resolved: {said}"
    );
    // And it says *why*, because "they differ" is not actionable on its own.
    assert!(
        said.contains("working directory comes first"),
        "the refusal does not explain the resolution order: {said}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_path_that_does_not_exist_refuses_even_when_the_name_is_reachable() {
    if !octave_available() {
        eprintln!("skipping: octave-cli is not on PATH");
        return;
    }
    let (root, here, _other) = fixture("typo");
    // `dbl2` resolves fine -- `here/dbl2.m` is right there -- so before #123 this succeeded and
    // a path typo was not an error at all.
    let (ok, stdout, stderr) = run_in(&here, &netlist("./nope.m"), "typo.cir");
    let said = format!("{stdout}{stderr}");

    assert!(!ok, "a path= that does not exist must refuse: {said}");
    assert!(
        said.contains("nope.m"),
        "the refusal does not name the missing file: {said}"
    );
    // The *right* refusal. Without the existence check this still fails -- as a shadowed-file
    // mismatch against a path that is not there -- which names a second file the user never
    // wrote and buries the typo. A mutation found exactly that.
    assert!(
        said.contains("which does not exist"),
        "reported as a resolution mismatch rather than a missing file: {said}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A name that resolves to **nothing** is left to Octave, which names the function.
///
/// The two failures are different and deserve different sentences: "your file is shadowed" is
/// about a file, and "no such function" is about a name. Claiming a mismatch here would print
/// an empty resolved path and bury the real problem.
#[test]
fn a_function_that_exists_nowhere_gets_octaves_own_error() {
    if !octave_available() {
        eprintln!("skipping: octave-cli is not on PATH");
        return;
    }
    let (root, _here, other) = fixture("absent");
    let deck = netlist("./dbl2.m").replace("function=dbl2", "function=totally_absent");
    let (ok, stdout, stderr) = run_in(&other, &deck, "absent.cir");
    let said = format!("{stdout}{stderr}");

    assert!(!ok, "a function defined nowhere must not run: {said}");
    assert!(
        said.contains("totally_absent"),
        "the error does not name the function: {said}"
    );
    assert!(
        !said.contains("resolves that function to"),
        "reported as a shadowed file, which it is not: {said}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_netlist_telling_the_truth_still_runs_and_uses_its_own_file() {
    if !octave_available() {
        eprintln!("skipping: octave-cli is not on PATH");
        return;
    }
    let (root, _here, other) = fixture("honest");
    // Run from `other`, whose `dbl2.m` is the one the netlist names: no shadow, no refusal.
    let (ok, stdout, stderr) = run_in(&other, &netlist("./dbl2.m"), "ok.cir");
    assert!(ok, "a correct netlist must still run: {stdout}{stderr}");

    // The waveform arrives on stdout, which is where `--format csv` writes it.
    let last = stdout.lines().last().expect("the run printed a waveform");
    // 2 * 3 = 6, from `other/dbl2.m`. The shadowing file would have said 999.
    assert!(
        last.ends_with(",6"),
        "the run used the wrong file -- last row is {last}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

//! Runs the actual built `general-simulator` binary against netlists using `kind=pyblock`,
//! against the `.py` fixture in `tests/fixtures/` (no compile step needed, unlike `cscript`'s
//! `.c` fixtures -- an end-to-end check through the real CLI parser and `dae-runtime`'s block
//! graph, not just `pyblock-ffi`'s own lower-level unit tests. Same dummy always-off ideal switch
//! pattern `cscript.rs`'s own tests use, for the same reason.

use std::path::PathBuf;
use std::process::Command;

// Copied into a temp dir (never the crate's own source tree, which on this machine lives under
// a path containing a space -- "Github Works/..." -- breaking the netlist grammar's own
// whitespace-delimited field parser) before being referenced from netlist text.
fn fixture(name: &str) -> PathBuf {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let out_dir = std::env::temp_dir().join("general-simulator-cli-test-fixtures");
    std::fs::create_dir_all(&out_dir).expect("create fixture output dir");
    let dest = out_dir.join(name);
    std::fs::copy(&source, &dest).expect("copy fixture into a space-free temp dir");
    dest
}

fn write_devices_file(contents: &str) -> PathBuf {
    let out_dir = std::env::temp_dir().join("general-simulator-cli-test-fixtures");
    std::fs::create_dir_all(&out_dir).expect("create fixture output dir");
    let path = out_dir.join(format!(
        "devices-pyblock-{}.txt",
        std::process::id() as u64 * 1000 + contents.len() as u64
    ));
    std::fs::write(&path, contents).expect("write devices file");
    path
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args(args)
        .output()
        .expect("failed to run general-simulator binary")
}

#[test]
fn pyblock_gain_reproduces_a_hand_known_result_every_step() {
    let py_path = fixture("pyblock_gain.py");
    let devices = write_devices_file(&format!(
        "OFFVAL kind=const value=0\n\
         OFFGATE kind=sig2phys domain=voltage in=OFFVAL\n\
         D1 kind=ideal_switch r_on=0.1 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=0 body_v_f=0.7 body_g_on=1 gate=block ctrl=OFFGATE\n\
         SRC kind=const value=5\n\
         PG kind=pyblock path={} in=SRC\n",
        py_path.display()
    ));
    let netlist = write_devices_file("V1 a 0 5\nD1 a b idealswitchmodel\nR1 b 0 1000\n");

    let output = run(&[
        netlist.to_str().unwrap(),
        "--devices",
        devices.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "0.001",
        "--dt",
        "0.0002",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines[0].ends_with(",PG"), "header: {}", lines[0]);
    for line in &lines[1..] {
        let pg: f64 = line.split(',').next_back().unwrap().parse().unwrap();
        assert!((pg - 10.0).abs() < 1e-12, "expected PG=10 (5*2), got {pg}");
    }
}

/// A block importing a module in its own directory runs end to end, with no `PYTHONPATH` set.
///
/// Measured before the fix, from a directory holding both files:
///
/// ```text
/// error: PyBlock(Load { path: "./ctrl_sib.py", message: "ModuleNotFoundError: No module named 'helper'" })
/// ```
///
/// The fixtures are written fresh into their own temp directory rather than copied from
/// `tests/fixtures`, because the sibling has to be *next to* the block and `fixture()` above
/// flattens everything into one shared directory.
#[test]
fn a_block_imports_a_module_in_its_own_directory_end_to_end() {
    let dir = std::env::temp_dir().join("gsim-pyblock-sibling-cli");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch directory");
    std::fs::write(dir.join("shared_constants.py"), "GAIN = 3.0\n").unwrap();
    std::fs::write(
        dir.join("ctrl_sibling.py"),
        "import shared_constants\n\n\n\
         def start():\n    return {}\n\n\n\
         def output(state, t, dt, inputs):\n    return shared_constants.GAIN * inputs[0]\n",
    )
    .unwrap();

    let devices = write_devices_file(&format!(
        "OFFVAL kind=const value=0\n\
         OFFGATE kind=sig2phys domain=voltage in=OFFVAL\n\
         D1 kind=ideal_switch r_on=0.1 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=0 body_v_f=0.7 body_g_on=1 gate=block ctrl=OFFGATE\n\
         SRC kind=const value=5\n\
         PG kind=pyblock path={} in=SRC\n",
        dir.join("ctrl_sibling.py").display()
    ));
    let netlist = write_devices_file("V1 a 0 5\nD1 a b idealswitchmodel\nR1 b 0 1000\n");

    let output = run(&[
        netlist.to_str().unwrap(),
        "--devices",
        devices.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "0.001",
        "--dt",
        "0.0002",
    ]);
    assert!(
        output.status.success(),
        "a block importing its own sibling must run; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    for line in stdout.lines().skip(1) {
        let pg: f64 = line.split(',').next_back().unwrap().parse().unwrap();
        assert!(
            (pg - 15.0).abs() < 1e-12,
            "expected PG=15 (5 * shared_constants.GAIN), got {pg}"
        );
    }
}

/// Writes `source` as `<name>.py` beside a one-block deck reading a constant, runs it for two
/// steps, and returns the exit code and stderr (#275).
fn run_inline_block(name: &str, kind: &str, source: &str, extra: &str) -> (Option<i32>, String) {
    let dir = std::env::temp_dir().join(format!("gsim-pyblock-275-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.py")), source).unwrap();
    std::fs::write(
        dir.join("case.cir"),
        format!(
            "V1 a 0 1\nR1 a 0 1k\nU kind=const value=1\nP kind={kind} path=./{name}.py inputs=U {extra}\n"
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
        ])
        .output()
        .expect("failed to run general-simulator binary");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn returning_more_values_than_the_block_declares_is_reported_as_a_count_mismatch() {
    let (code, stderr) = run_inline_block(
        "ptwo",
        "pyblock",
        "def start():\n    return {}\ndef output(state, t, dt, inputs):\n    return (1.0, 2.0)\n",
        "",
    );
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("block `P` declares 1 output(s); `output` in ./ptwo.py returned 2"),
        "{stderr}"
    );
    assert!(!stderr.contains("must be real number"), "{stderr}");
}

#[test]
fn output_defined_with_the_wrong_parameters_names_the_ones_it_is_called_with() {
    let (_, stderr) = run_inline_block(
        "psig",
        "pyblock",
        "def start():\n    return {}\ndef output(state, t):\n    return 1.0\n",
        "",
    );
    assert!(
        stderr.contains("`output` is called as `output(state, t, dt, inputs)`"),
        "{stderr}"
    );
}

#[test]
fn a_type_error_inside_the_body_is_not_blamed_on_the_signature() {
    let (_, stderr) = run_inline_block(
        "pbody",
        "pyblock",
        "def start():\n    return {}\ndef output(state, t, dt, inputs):\n    return len(1.0)\n",
        "",
    );
    assert!(stderr.contains("TypeError"), "{stderr}");
    assert!(!stderr.contains("is called as"), "{stderr}");
}

#[test]
fn a_pyfunc_with_the_wrong_number_of_parameters_says_how_it_is_called() {
    let (_, stderr) = run_inline_block(
        "pf",
        "pyfunc",
        "def f(a, b):\n    return a + b\n",
        "function=f",
    );
    assert!(
        stderr.contains("`f` is called with 1 argument(s), one per input"),
        "{stderr}"
    );
}

/// #274: a missing `output` says what the block's `xc_count` asks for, not a Rust function name.
#[test]
fn a_file_without_output_says_what_xc_count_0_requires() {
    let (_, stderr) = run_inline_block("pnoout", "pyblock", "def start():\n    return {}\n", "");
    assert!(
        stderr.contains(
            "missing required function `output`: the block's `xc_count` is 0, so the file must \
             define `output(state, t, dt, inputs)`"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("Registry"), "{stderr}");
}

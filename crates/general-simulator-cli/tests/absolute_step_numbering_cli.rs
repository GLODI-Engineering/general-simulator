//! A resumed run names the step a straight-through run names (#209).
//!
//! Owner decision: every record a run writes counts steps from the start of the original run,
//! as `t` already does, so a record does not depend on whether the run was split. Before this,
//! the finite check, a block's own report and the rules engine counted from the resume, while
//! the runtime's located failures and `sample-period-below-step` counted from the start.
//!
//! One deck raises all of them, at fixed $\Delta t = 1\,\mu\text{s}$, so step $k$ ends at
//! $t = (k + 1)\,\mu\text{s}$:
//!
//! - a `cscript` block reports on every step after $t = 0.3\,\text{ms}$;
//! - a rule enters at $t = 0.35\,\text{ms}$;
//! - `BAD` goes non-finite at $t = 0.5\,\text{ms}$, which stops the run with a finite-check
//!   event and a `non-finite-block-output` diagnostic;
//! - `FAST` runs faster than the step, which is reported on the first step of each invocation.
//!
//! The run is split by a checkpoint at $t = 0.2\,\text{ms}$, before any of them.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn compiler() -> Option<&'static str> {
    ["cc", "gcc", "clang"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// A stateless block that passes its input through and reports once its input, the time, is
/// past $0.3\,\text{ms}$. It exports an empty checkpoint state, so a run with it can be split.
fn fixture(tag: &str) -> Option<PathBuf> {
    let cc = compiler()?;
    let dir = std::env::temp_dir().join(format!("gsim-absstep-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let header = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("cscript-ffi")
        .join("include");
    let source = dir.join("rep.c");
    std::fs::File::create(&source)
        .unwrap()
        .write_all(
            b"#define GSIM_CSCRIPT_IMPLEMENT_HOST\n\
              #include \"gsim_cscript.h\"\n\
              #include <stddef.h>\n\
              int cscript_arity(int *i, int *o) { *i = 1; *o = 1; return 0; }\n\
              void *cscript_start(void) { return 0; }\n\
              void cscript_output(void *s, const double *in, int n, double dt, double *out, int m) {\n\
                (void)s; (void)n; (void)dt; (void)m;\n\
                if (in[0] > 3e-4) gsim_event(GSIM_WARNING, \"late\", \"past 0.3 ms\");\n\
                out[0] = in[0];\n\
              }\n\
              void cscript_free(void *s) { (void)s; }\n\
              void *cscript_clone(void *s) { (void)s; return 0; }\n\
              size_t cscript_state_size(const void *s) { (void)s; return 0; }\n\
              void cscript_state_write(const void *s, unsigned char *o) { (void)s; (void)o; }\n\
              void *cscript_state_read(const unsigned char *i, size_t l) { (void)i; (void)l; return 0; }\n",
        )
        .unwrap();
    let artifact = dir.join(if cfg!(target_os = "macos") {
        "librep.dylib"
    } else if cfg!(windows) {
        "rep.dll"
    } else {
        "librep.so"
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
        dir.join("deck.cir"),
        "V1 a 0 5\n\
         R1 a 0 1k\n\
         T kind=time\n\
         REP kind=cscript lib=./librep inputs=T\n\
         FAST kind=discretetf num=[1] den=[1] ts=1e-7 in=T\n\
         LIM kind=const value=4.995e-4\n\
         GAP kind=sum inputs=LIM,T signs=1,-1\n\
         BAD kind=sqrt in=GAP\n\
         LATE kind=rule type=above target=T max=3.5e-4\n",
    )
    .unwrap();
    Some(dir)
}

/// Runs the deck in `dir` with `extra` flags and returns the process's stderr and the records
/// it wrote to `events`.
fn run(dir: &Path, events: &str, extra: &[&str]) -> (String, Vec<Value>) {
    let mut args = vec!["deck.cir", "--mode", "transient", "--dt", "1e-6"];
    args.extend_from_slice(extra);
    if !events.is_empty() {
        args.extend_from_slice(&["--events", events]);
    }
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .current_dir(dir)
        .args(&args)
        .output()
        .expect("failed to run general-simulator");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let records = if events.is_empty() {
        Vec::new()
    } else {
        std::fs::read_to_string(dir.join(events))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("a JSON record"))
            .collect()
    };
    (stderr, records)
}

/// The step of the first record matching `pick`, from its `step` or its `when.step`.
fn step_of(records: &[Value], what: &str, pick: impl Fn(&Value) -> bool) -> u64 {
    let record = records
        .iter()
        .find(|r| pick(r))
        .unwrap_or_else(|| panic!("no {what} record in {records:#?}"));
    record["step"]
        .as_u64()
        .or_else(|| record["when"]["step"].as_u64())
        .unwrap_or_else(|| panic!("{what} has no step: {record}"))
}

fn event(rule: &'static str, kind: &'static str) -> impl Fn(&Value) -> bool {
    move |r| r["record"] == "event" && r["rule"] == rule && r["kind"] == kind
}

fn diagnostic(code: &'static str) -> impl Fn(&Value) -> bool {
    move |r| r["record"] == "diagnostic" && r["code"] == code
}

#[test]
fn a_resumed_run_names_the_steps_a_straight_run_names() {
    let Some(dir) = fixture("resume") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (straight_err, straight) = run(&dir, "straight.jsonl", &["--tfinal", "1e-3"]);
    let (first_err, _) = run(
        &dir,
        "",
        &["--tfinal", "2e-4", "--checkpoint-out", "half.ckpt"],
    );
    assert!(
        dir.join("half.ckpt").exists(),
        "the first half wrote no checkpoint: {first_err}"
    );
    let (resumed_err, resumed) = run(
        &dir,
        "resumed.jsonl",
        &["--tfinal", "1e-3", "--resume", "half.ckpt"],
    );

    // Step k ends at t = (k + 1) us: the values every record should carry, either way.
    for (what, pick, expected) in [
        (
            "a block's report",
            Box::new(event("late", "report")) as Box<dyn Fn(&Value) -> bool>,
            299,
        ),
        ("a rule's enter", Box::new(event("LATE", "enter")), 349),
        (
            "the finite check",
            Box::new(event("finite", "instant")),
            499,
        ),
        (
            "non-finite-block-output",
            Box::new(diagnostic("non-finite-block-output")),
            499,
        ),
    ] {
        assert_eq!(
            step_of(&straight, what, &pick),
            expected,
            "straight: {what}"
        );
        assert_eq!(step_of(&resumed, what, &pick), expected, "resumed: {what}");
    }

    // Reported on the first step of each invocation, so not the same step in both: but each is
    // the step that ended at the time it names.
    let fast = diagnostic("sample-period-below-step");
    assert_eq!(step_of(&straight, "sample-period-below-step", &fast), 0);
    assert_eq!(step_of(&resumed, "sample-period-below-step", &fast), 200);

    // And the sentence on stderr says the same step the record does.
    for stderr in [&straight_err, &resumed_err] {
        assert!(stderr.contains("abandoned at step 499 "), "{stderr}");
    }
}

#[test]
fn a_count_of_steps_says_it_covers_this_invocation() {
    // A step *number* is absolute; a step *count* is what this process did. A rule that never
    // read its quantity says how many of this invocation's steps had none.
    let Some(dir) = fixture("count") else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    std::fs::write(
        dir.join("deck.cir"),
        "V1 a 0 5\nR1 a 0 1k\nT kind=time\nGONE kind=rule type=above target=NOPE max=1\n",
    )
    .unwrap();
    let (stderr, _) = run(&dir, "", &["--tfinal", "1e-5"]);
    assert!(
        stderr.contains("10 step(s) of this invocation had no such quantity"),
        "{stderr}"
    );
}

//! The engine says which artifact it loaded, and what was beside it (#139).
//!
//! A `lib=` names a file. Nothing in a netlist says what that file was compiled from or with
//! which `-D` defines, so a library built last week, on another branch or at another sweep point
//! is newer than every source, loads cleanly, and the run exits 0 with somebody else's constants
//! inside the block. #139 chose to **report** rather than to refuse: the engine knows only half
//! the netlist's own parameters, and a false refusal on a correct deck is worse than the silence
//! it replaced.
//!
//! So these tests are about evidence, and they are driven through the binary because the claim
//! is about what a run leaves behind for someone who was not there.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn compiler() -> Option<&'static str> {
    ["cc", "gcc", "clang"].into_iter().find(|c| {
        Command::new(c)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

fn artifact_name(stem: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{stem}.dylib")
    } else if cfg!(windows) {
        format!("{stem}.dll")
    } else {
        format!("lib{stem}.so")
    }
}

/// A trivial doubling block, built as `lib<stem>`, with `record` written beside the artifact as
/// its `.gsim-build.json` when one is given.
fn fixture(name: &str, stem: &str, record: Option<&str>) -> Option<PathBuf> {
    let cc = compiler()?;
    let dir = std::env::temp_dir().join(format!("gsim-prov-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let header = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("cscript-ffi")
        .join("include");
    let source = dir.join(format!("{stem}.c"));
    let mut file = std::fs::File::create(&source).unwrap();
    file.write_all(
        b"#include \"gsim_cscript.h\"\n\
          int cscript_arity(int *i, int *o) { *i = 1; *o = 1; return 0; }\n\
          void *cscript_start(void) { return 0; }\n\
          void cscript_output(void *s, const double *in, int n, double dt, double *out, int m) {\n\
            (void)s; (void)n; (void)dt; (void)m;\n\
            out[0] = 2.0 * in[0];\n\
          }\n\
          void cscript_free(void *s) { (void)s; }\n",
    )
    .unwrap();

    let artifact = dir.join(artifact_name(stem));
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
    if let Some(record) = record {
        let mut name = artifact.clone().into_os_string();
        name.push(".gsim-build.json");
        std::fs::write(PathBuf::from(name), record).unwrap();
    }
    Some(dir)
}

fn run(dir: &Path, deck: &str, extra: &[&str]) -> (i32, String) {
    std::fs::write(dir.join("case.cir"), deck).unwrap();
    let mut args = vec![
        "case.cir",
        "--mode",
        "transient",
        "--tfinal",
        "3e-5",
        "--dt",
        "1e-5",
    ];
    args.extend_from_slice(extra);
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

/// A deck carrying one `cscript` block, declared by the bare stem that `#125` made portable.
fn deck(stem: &str) -> String {
    format!(
        "V1 n1 0 SIN(0 10 1k)\n\
         R1 n1 n2 1k\n\
         C1 n2 0 1u\n\
         SRC kind=const value=8\n\
         G1 kind=cscript lib=./lib{stem} inputs=SRC\n"
    )
}

const RECORD: &str = "{\"step\":\"gain\",\"artifact\":\"libgain.so\",\
                      \"defines\":[\"K_GAIN=3\",\"FSW=250000\"]}";

/// The declaration and the file that answered it, both, because for a bare stem they differ --
/// and which candidate loaded is exactly what a reader cannot reconstruct afterwards.
#[test]
fn the_run_log_names_what_was_declared_and_what_loaded() {
    let Some(dir) = fixture("named", "gain", Some(RECORD)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(&dir, &deck("gain"), &[]);
    assert_eq!(code, 0, "the run should have succeeded: {said}");
    assert!(
        said.contains("--- libraries ---"),
        "the run log says nothing about what it loaded: {said}"
    );
    // The arrow line itself, not merely the two names somewhere in the output: the build
    // record below it mentions the artifact too, so a log that printed the declaration on both
    // sides would satisfy a looser assertion while losing the one fact a reader cannot
    // reconstruct.
    let arrow = said
        .lines()
        .find(|l| l.contains(" -> "))
        .unwrap_or_else(|| panic!("no declared -> resolved line: {said}"));
    let (declared, resolved) = arrow.split_once(" -> ").expect("the line has an arrow");
    assert_eq!(
        declared.trim(),
        "./libgain",
        "the log does not say what the netlist declared: {arrow}"
    );
    assert!(
        resolved.trim().ends_with(&artifact_name("gain")),
        "the log does not say which candidate actually loaded: {arrow}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Verbatim, and that is the point: a digest would say the artifact disagrees and never say
/// *which define* does.
#[test]
fn the_build_record_is_reported_verbatim() {
    let Some(dir) = fixture("record", "gain", Some(RECORD)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (_, said) = run(&dir, &deck("gain"), &[]);
    assert!(
        said.contains("K_GAIN=3") && said.contains("FSW=250000"),
        "the defines are the evidence and they are not in the log: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The control for the test above: a hand-compiled library has no record, which is the ordinary
/// case and must be *stated* rather than left as an absence the reader has to notice.
#[test]
fn an_artifact_with_no_record_beside_it_says_so() {
    let Some(dir) = fixture("norecord", "gain", None) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(&dir, &deck("gain"), &[]);
    assert_eq!(code, 0, "a missing record is not an error: {said}");
    assert!(
        said.contains("no build record beside the artifact"),
        "the log leaves the absence for the reader to spot: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The machine-readable half, and the reason it is a third tagged shape rather than an event:
/// a library that loaded has no time, no severity and no action.
#[test]
fn the_events_log_carries_it_as_its_own_tagged_record() {
    let Some(dir) = fixture("jsonl", "gain", Some(RECORD)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    // A rule, because the two event files exist only for a deck that declared one -- the same
    // way `kind=measure` only ever writes its `.log` for a deck that asks.
    let with_rule = format!(
        "{}OK kind=rule type=above target=V(n2) max=1e6 severity=warning\n",
        deck("gain")
    );
    let (_, said) = run(&dir, &with_rule, &[]);
    let jsonl = std::fs::read_to_string(dir.join("case.events.jsonl")).expect("a JSONL log");
    let line = jsonl
        .lines()
        .find(|l| l.contains("\"record\":\"library\""))
        .unwrap_or_else(|| panic!("no library record in the log:\n{jsonl}\n--- run said:\n{said}"));
    assert!(
        line.starts_with("{\"record\":\"library\","),
        "a reader discriminates on a field that is there: {line}"
    );
    assert!(
        line.contains("K_GAIN=3"),
        "the record is not carried into the log: {line}"
    );
    // And the human twin, which is the file somebody actually opens.
    let text = std::fs::read_to_string(dir.join("case.events.txt")).expect("a text log");
    assert!(
        text.contains("--- libraries ---") && text.contains(&artifact_name("gain")),
        "the text log does not name the artifact: {text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library that loaded is **not a finding**. `--fail-on info` is the sharpest way to say so:
/// if the record were an event of any severity, every deck with a `cscript` block would start
/// failing under it.
#[test]
fn reporting_what_loaded_does_not_fail_the_run() {
    let Some(dir) = fixture("failon", "gain", Some(RECORD)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(&dir, &deck("gain"), &["--fail-on", "info"]);
    assert_eq!(
        code, 0,
        "the engine reports what it loaded; it does not judge it: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two blocks, one artifact, one line: the question is about the file, not about the block, and
/// the registry caches by path so the count follows from that rather than from deduplication
/// after the fact.
#[test]
fn two_blocks_sharing_a_library_are_reported_once() {
    let Some(dir) = fixture("shared", "gain", Some(RECORD)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let two = format!("{}G2 kind=cscript lib=./libgain inputs=SRC\n", deck("gain"));
    let (code, said) = run(&dir, &two, &[]);
    assert_eq!(code, 0, "the run should have succeeded: {said}");
    assert_eq!(
        said.matches("build record:").count(),
        1,
        "one line per artifact, not per block: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The control that keeps every other run's log unchanged: a deck that loads nothing gets no
/// heading, not a heading with nothing under it.
#[test]
fn a_deck_that_loads_nothing_says_nothing() {
    let dir = std::env::temp_dir().join(format!("gsim-prov-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let plain = "V1 n1 0 SIN(0 10 1k)\nR1 n1 n2 1k\nC1 n2 0 1u\n";
    let (code, said) = run(&dir, plain, &[]);
    assert_eq!(code, 0, "the run should have succeeded: {said}");
    assert!(
        !said.contains("libraries"),
        "a run with no cscript block should not mention libraries: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- `expect=`: the deck states the defines, and the engine checks them (#155) ----

const FORMATTED: &str = "{\"format\":\"gsim-build-record/1\",\"step\":\"gain\",\
                         \"artifact\":\"libgain.so\",\"defines\":[\"K_GAIN=3\",\"FSW=250000\"]}";

fn expecting(stem: &str, stated: &str) -> String {
    format!(
        "V1 n1 0 SIN(0 10 1k)\n\
         R1 n1 n2 1k\n\
         C1 n2 0 1u\n\
         SRC kind=const value=8\n\
         G1 kind=cscript lib=./lib{stem} inputs=SRC expect=\"{stated}\"\n"
    )
}

/// Every `"record": "diagnostic"` line of the run's diagnostics stream.
fn diagnostics(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| value["record"] == "diagnostic")
        .collect()
}

#[test]
fn stated_defines_the_record_agrees_with_run() {
    let Some(dir) = fixture("expect-agree", "gain", Some(FORMATTED)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(&dir, &expecting("gain", "K_GAIN=3, FSW=250000"), &[]);
    assert_eq!(code, 0, "an agreeing record is not a finding: {said}");
    assert!(
        !said.contains("expect="),
        "an agreement is not reported: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_disagreeing_record_refuses_the_run_before_the_first_step() {
    let Some(dir) = fixture("expect-disagree", "gain", Some(FORMATTED)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(
        &dir,
        &expecting("gain", "K_GAIN=4,FSW=250000"),
        &["--events", "events.jsonl"],
    );
    assert_ne!(
        code, 0,
        "a library built with other constants must not run: {said}"
    );
    assert!(
        said.contains("K_GAIN=4 and the artifact was built with K_GAIN=3"),
        "the refusal must name the define and both values: {said}"
    );
    let records = diagnostics(&dir);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["code"], "c-script-build-record-disagrees");
    assert_eq!(records[0]["where"]["element"], "G1");
    assert!(records[0]["hint"]
        .as_str()
        .is_some_and(|h| h.contains("Rebuild")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_record_under_expect_is_refused() {
    let Some(dir) = fixture("expect-norecord", "gain", None) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(&dir, &expecting("gain", "K_GAIN=3"), &[]);
    assert_ne!(
        code, 0,
        "a deck that states a claim is asking for it to be checked: {said}"
    );
    assert!(said.contains("no build record beside it"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unreadable_record_is_a_warning_and_the_run_goes_on() {
    // The record #139's tests use: no `format`, so this engine cannot say what it is.
    let Some(dir) = fixture("expect-unreadable", "gain", Some(RECORD)) else {
        eprintln!("skipping: no C compiler available");
        return;
    };
    let (code, said) = run(
        &dir,
        &expecting("gain", "K_GAIN=9"),
        &["--events", "events.jsonl"],
    );
    assert_eq!(
        code, 0,
        "an unreadable record must never become an outage: {said}"
    );
    assert!(
        said.contains("warning:") && said.contains("names no format"),
        "the run must say nothing was checked: {said}"
    );
    let records = diagnostics(&dir);
    assert!(
        records
            .iter()
            .any(|r| r["code"] == "c-script-build-record-unreadable" && r["severity"] == "warning"),
        "{records:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

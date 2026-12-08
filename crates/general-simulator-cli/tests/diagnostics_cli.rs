//! L4 diagnostics through the real binary (#188): a failure leaves as a record as well as a
//! sentence, and the two halves say the same thing.
//!
//! The record's *shape* is pinned by unit tests in `dae_runtime::diagnostic`. What is pinned
//! here is everything those cannot see: that the record reaches the event stream at all, that it
//! joins a stream the rules reporter already opened rather than replacing it, that stderr's
//! prose is unchanged by its existence, and that a run nobody asked for a stream from does not
//! acquire a file beside its netlist as a side effect of failing.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-diag-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

fn write(name: &str, contents: &str) -> PathBuf {
    let path = scratch(name);
    fs::write(&path, contents).expect("writing the netlist");
    path
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args(args)
        .output()
        .expect("failed to run general-simulator binary")
}

/// Every `"record": "diagnostic"` line of a JSONL stream, as parsed objects.
fn diagnostics(path: &Path) -> Vec<serde_json::Value> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap_or_else(|e| {
                panic!("every line of the stream is one JSON object: {e}\n{line}")
            })
        })
        .filter(|value| value["record"] == "diagnostic")
        .collect()
}

/// A `kind=sig2phys` converter wired into the circuit as if it were a device with terminals --
/// the one refusal that reaches both halves of the contract's rule 2, naming the element line
/// and the node token it wired.
const CONVERTER_AS_A_WIRE: &str = "\
V1 vdrv 0 1
R1 vdrv 0 1k
VDRV kind=sig2phys domain=voltage in=SRC
SRC kind=const value=3
";

#[test]
fn a_failure_leaves_as_a_record_as_well_as_a_sentence() {
    let netlist = write("converter_as_a_wire.cir", CONVERTER_AS_A_WIRE);
    let events = scratch("converter_as_a_wire.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-5",
        "--dt",
        "1e-6",
        "--events",
        events.to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "this deck must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    // L1 is untouched: the variant path, then the sentence, exactly as before this existed.
    assert!(
        stderr.contains("error: Sig2PhysUsedAsCircuitNode: "),
        "{stderr}"
    );

    let records = diagnostics(&events);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["code"], "sig2phys-used-as-circuit-node");
    assert_eq!(record["severity"], "error");
    // Rule 2's netlist half: the element line to edit, and the node it wired.
    assert_eq!(record["where"]["element"], "V1");
    assert_eq!(record["where"]["net"], "vdrv");
    assert_eq!(record["fields"]["block"], "VDRV");
    // Rule 1: the message is the sentence a person reads, carried verbatim, and parsed by
    // nobody -- so it is the same text stderr showed.
    assert!(
        stderr.contains(record["message"].as_str().expect("a message is a string")),
        "the record's message and stderr's must be one sentence\n{stderr}\n{record}"
    );
    // Rule 3: nothing this failure does not know is present as a zero or a null. A netlist
    // refused before the first step has no time and no step (general-simulator#187).
    assert!(record.get("when").is_none(), "{record}");
    assert!(record.get("hint").is_none(), "{record}");
    assert!(record["where"].get("blocks").is_none(), "{record}");
}

#[test]
fn a_failing_run_nobody_asked_a_stream_from_writes_no_file() {
    // Deliberate: a failing run must not drop a file beside the netlist it was pointed at. The
    // record goes where a caller asked for it, and the sentence goes to stderr regardless.
    let netlist = write("no_stream_asked.cir", CONVERTER_AS_A_WIRE);
    let default_stream = scratch("no_stream_asked.events.jsonl");
    let _ = fs::remove_file(&default_stream);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-5",
        "--dt",
        "1e-6",
    ]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Sig2PhysUsedAsCircuitNode"),
        "the sentence is unconditional"
    );
    assert!(
        !default_stream.exists(),
        "a failing run acquired {} as a side effect",
        default_stream.display()
    );
}

/// A deck whose `kind=filewave` capture ends before the run does, with `after=error`: a failure
/// raised up front, from a deck that also declares a `kind=rule` card -- so the diagnostic has
/// an event stream that the reporter opened by the `<stem>` convention, with no `--events`.
#[test]
fn a_record_joins_the_stream_the_rules_reporter_opened() {
    let capture = scratch("short_capture.csv");
    fs::write(&capture, "t,v\n0,0\n1e-6,1\n").expect("writing the capture");
    let netlist = write(
        "short_capture.cir",
        &format!(
            "V1 a 0 CMD\nR1 a 0 1k\n\
             CMD kind=filewave path={} outputs=CMD after=error\n\
             WATCH kind=rule type=above target=V(a) max=1e9 severity=warning action=log\n",
            capture.display()
        ),
    );
    let stream = scratch("short_capture.events.jsonl");
    let _ = fs::remove_file(&stream);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-3",
        "--dt",
        "1e-6",
    ]);
    assert!(
        !out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stream.exists(),
        "the rule card's own stream: {}",
        stream.display()
    );
    let records = diagnostics(&stream);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["code"], "wave-capture-too-short");
    // `covered` and `t_final` are the variant's own field names, which is what `fields` is for.
    assert_eq!(records[0]["fields"]["t_final"], 1e-3);
    assert_eq!(records[0]["where"]["element"], "CMD");
}

#[test]
fn an_unreadable_netlist_is_a_parse_record_not_a_solve_one() {
    let netlist = write("nonsense.cir", "V1 a\nR1 a 0 1k\n");
    let events = scratch("nonsense.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "dc",
        "--events",
        events.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    // Whether this particular deck is refused by the parser or by this binary's own
    // declaration pass is not the point of the test; what is, is that a record written for it
    // never claims the run died in the solver.
    for record in diagnostics(&events) {
        assert_ne!(
            record["stage"], "solve",
            "a netlist that never reached the solver: {record}"
        );
    }
}

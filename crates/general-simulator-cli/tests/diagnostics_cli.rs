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
    // Rule 1: the message is the sentence a person reads, parsed by nobody. Since #196 the
    // record carries it in two halves -- what happened, then what to do -- and stderr shows the
    // two joined, so stderr holds exactly `message. hint`.
    let message = record["message"].as_str().expect("a message is a string");
    let hint = record["hint"].as_str().expect("this failure has advice");
    assert!(
        hint.starts_with("A converter is consumed by name"),
        "{record}"
    );
    assert!(
        stderr.contains(&format!("{message}. {hint}")),
        "stderr must be the record's message and hint, joined\n{stderr}\n{record}"
    );
    // Rule 3: nothing this failure does not know is present as a zero or a null. This deck is
    // refused before the first step is solved, so there is no instant to report -- the located
    // records #187 added are the ones raised *during* a step, and this is not one.
    assert!(record.get("when").is_none(), "{record}");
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

/// A short that appears in the middle of a run, through the real binary: the record carries the
/// step, the instant and the two switches that were conducting (#187).
///
/// Two ideal switches (`r_on=1e-15`) across one ideal source, both gated from the same
/// `kind=filewave` card whose capture steps from $0$ to $1$ at
/// $4.995 \times 10^{-4}\,\text{s}$ with `interp=hold`. Before that the switches are their
/// body diodes, blocking, and the deck is an RC across a source; from the first step at or past
/// it they short `V1`, and the elimination is left a pivot of about $-R_{on}/2$, below the
/// $10^{-12}$ tolerance: a singular matrix. Not `r_on=0`, which stamps $+\infty$ and has failed
/// as `non-finite-matrix` since general-mna#110 (#220).
///
/// With $\Delta t = 10^{-6}\,\text{s}$ the first such step is
/// $\lceil 4.995 \times 10^{-4} / 10^{-6} \rceil = 500$ counting from one, index 499 counting
/// from zero, at $t = 5 \times 10^{-4}\,\text{s}$. The capture's edge sits deliberately between
/// two samples of that grid: a threshold exactly on one would make which step fails a question
/// about a loop's accumulated rounding.
#[test]
fn a_run_that_died_in_the_solver_records_which_step_and_which_switches() {
    let capture = scratch("gate_edge.csv");
    fs::write(&capture, "t,g\n0,0\n4.995e-4,1\n").expect("writing the gate capture");
    let switch = "r_on=1e-15 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=0 body_v_f=0.7 \
                  body_g_on=1 gate=block ctrl=ONGATE";
    let netlist = write(
        "shorted_source.cir",
        &format!(
            "V1 a 0 5\nR1 a 0 10\nC1 a 0 1u\n\
             DSW1 a 0 idealswitchmodel\nDSW2 a 0 idealswitchmodel\n\
             DSW1 kind=ideal_switch {switch}\nDSW2 kind=ideal_switch {switch}\n\
             GWAVE kind=filewave path={} outputs=GWAVE interp=hold after=hold tshift=none\n\
             ONGATE kind=sig2phys domain=voltage in=GWAVE\n",
            capture.display()
        ),
    );
    let events = scratch("shorted_source.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-3",
        "--dt",
        "1e-6",
        "--events",
        events.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "two ideal switches across an ideal source is a short"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    // L1 is still the variant path and the sentence, and the sentence now ends with the
    // instant and the configuration -- the difference between "your circuit is broken" and an
    // instant to put a marker on.
    assert!(stderr.contains("error: Linear: "), "{stderr}");
    assert!(
        stderr.contains(
            "at t = 500 us, step 499, DSW1 and DSW2 were conducting and nothing was \
             blocking"
        ),
        "{stderr}"
    );

    let records = diagnostics(&events);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["code"], "linear");
    assert_eq!(record["when"]["step"], 499);
    assert!(
        (record["when"]["time"].as_f64().unwrap() - 5e-4).abs() < 1e-12,
        "{record}"
    );
    assert_eq!(
        record["fields"]["conducting"],
        serde_json::json!(["DSW1", "DSW2"])
    );
    assert_eq!(
        record["fields"]["gated_on"],
        serde_json::json!(["DSW1", "DSW2"])
    );
    // The same sentence in both halves, as rule 1 requires.
    assert!(
        stderr.contains(record["message"].as_str().expect("a message is a string")),
        "{stderr}\n{record}"
    );
}

/// The *series* form of the same mistake, through the real binary: two ideal switches in series
/// across an ideal source. Before #199 the elimination computed $\infty - \infty = \text{NaN}$,
/// and the run wrote a `NaN` column and exited zero (GOTCHA-007); from #199 the state check
/// caught it. Since general-mna#110 the factorisation refuses the infinite entry itself, and
/// the run fails as `non-finite-matrix`, with the exit code the deck already had (#220).
///
/// Same gate edge and grid as the parallel case above, so the first failing step is again index
/// 499 at $t = 5 \times 10^{-4}\,\text{s}$. The body diodes leak, `body_g_off=1e-9`, because
/// with $g_{off} = 0$ the node between two *open* switches floats and the run would fail as a
/// singular matrix on its first step instead.
#[test]
fn a_run_whose_matrix_met_an_infinite_entry_fails_and_says_which_unknown() {
    let capture = scratch("series_gate_edge.csv");
    fs::write(&capture, "t,g\n0,0\n4.995e-4,1\n").expect("writing the gate capture");
    let switch = "r_on=0 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=1e-9 body_v_f=0.7 \
                  body_g_on=1 gate=block ctrl=ONGATE";
    let netlist = write(
        "series_short.cir",
        &format!(
            "V1 a 0 5\nR1 a 0 10\nC1 a 0 1u\n\
             DSW1 a m idealswitchmodel\nDSW2 m 0 idealswitchmodel\n\
             DSW1 kind=ideal_switch {switch}\nDSW2 kind=ideal_switch {switch}\n\
             GWAVE kind=filewave path={} outputs=GWAVE interp=hold after=hold tshift=none\n\
             ONGATE kind=sig2phys domain=voltage in=GWAVE\n",
            capture.display()
        ),
    );
    let events = scratch("series_short.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-3",
        "--dt",
        "1e-6",
        "--events",
        events.to_str().unwrap(),
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(4),
        "a NaN waveform is not a successful run; 4 is the documented code for a run abandoned \
         for a non-finite value\n{stderr}"
    );
    // The NaN row is not written: the step that went non-finite is the failure, not a sample.
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("NaN"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(stderr.contains("error: NonFiniteMatrix: "), "{stderr}");

    let records = diagnostics(&events);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["code"], "non-finite-matrix");
    assert_eq!(record["when"]["step"], 499);
    assert!(
        (record["when"]["time"].as_f64().unwrap() - 5e-4).abs() < 1e-12,
        "{record}"
    );
    assert_eq!(
        record["fields"]["conducting"],
        serde_json::json!(["DSW1", "DSW2"])
    );
    assert_eq!(record["fields"]["column"], 0, "{record}");
    assert_eq!(record["fields"]["unknown"], "V(a)", "{record}");
    assert!(
        stderr.contains(record["message"].as_str().expect("a message is a string")),
        "{stderr}\n{record}"
    );
}

/// What the state check still catches through the real binary, now that the zero-ohm decks fail
/// at the factorisation (#220): a matrix it accepted whose solve overflowed. With
/// $C/\Delta t = 10\,\text{S}$ the backward-Euler first step gives $V_0 \approx 10^{307}$, and
/// the first trapezoidal step's right-hand side, $(I_n + I_{n+1})/2$ with $I = 10^{308}$, is
/// already past the largest `f64` -- so step 1, at $t = 2 \times 10^{-7}\,\text{s}$.
#[test]
fn a_run_whose_state_went_non_finite_fails_and_says_which_unknowns() {
    let netlist = write("overflow.cir", "I1 0 a 1e308\nR1 a 0 1e10\nC1 a 0 1u\n");
    let events = scratch("overflow.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-5",
        "--dt",
        "1e-7",
        "--events",
        events.to_str().unwrap(),
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("inf"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(stderr.contains("error: NonFiniteState: "), "{stderr}");

    let records = diagnostics(&events);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record["code"], "non-finite-state");
    assert_eq!(record["when"]["step"], 1, "{record}");
    assert_eq!(record["fields"]["unknowns"], serde_json::json!(["V(a)"]));
    assert!(
        stderr.contains(record["message"].as_str().expect("a message is a string")),
        "{stderr}\n{record}"
    );
}

/// `sqrt(4.995e-4 - t)`: a block output, not a solved unknown, that first goes `NaN` at
/// $t = 5 \times 10^{-4}$ s -- step 499 under $\Delta t = 1\,\mu\text{s}$, the first accepted
/// step being step 0. The solver's own check (#199) never sees it, because it is not part of the
/// solved state; the CLI's per-row finite check does (#210).
const LATE_NAN_OUTPUT: &str = "V1 a 0 5\nR1 a 0 1k\nT kind=time\nLIM kind=const value=4.995e-4\n\
                               GAP kind=sum inputs=LIM,T signs=1,-1\nBAD kind=sqrt in=GAP\n";

/// Runs `deck` into its own `--events` stream and returns the stream's diagnostics and stderr.
fn non_finite_output_run(deck: &str, name: &str) -> (Vec<serde_json::Value>, String) {
    let netlist = write(&format!("{name}.cir"), deck);
    let events = scratch(&format!("{name}.events.jsonl"));
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-3",
        "--dt",
        "1e-6",
        "--events",
        events.to_str().unwrap(),
        "--events-text",
        events.with_extension("txt").to_str().unwrap(),
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        out.status.code(),
        Some(4),
        "a non-finite run exits 4\n{stderr}"
    );
    (diagnostics(&events), stderr)
}

fn assert_is_the_non_finite_output_record(records: &[serde_json::Value], stderr: &str) {
    assert_eq!(records.len(), 1, "{records:#?}");
    let record = &records[0];
    assert_eq!(record["stage"], "solve");
    assert_eq!(record["code"], "non-finite-block-output");
    assert_eq!(record["severity"], "error");
    assert_eq!(record["where"]["element"], "BAD");
    assert_eq!(record["fields"]["output"], "BAD");
    assert_eq!(record["when"]["step"], 499);
    assert_eq!(record["when"]["time"], 5.000000000000056e-4);
    // One sentence for both halves: the record's message is the line stderr ends the run with.
    let message = record["message"].as_str().expect("a message is a string");
    assert!(
        stderr.contains(message),
        "the record's message and stderr's must be one sentence\n{stderr}\n{record}"
    );
}

#[test]
fn a_non_finite_block_output_leaves_a_record_without_a_rule_card() {
    // #210: this exited 4 with the stream empty, so a consumer saw a failed run and no reason.
    let (records, stderr) = non_finite_output_run(LATE_NAN_OUTPUT, "late_nan_output");
    assert_is_the_non_finite_output_record(&records, &stderr);
}

#[test]
fn a_non_finite_block_output_leaves_the_same_record_with_a_rule_card() {
    // With a rule card the reporter already wrote a FATAL `event`; the L4 record joins it, and
    // is the same record a deck without one gets.
    let deck = format!("{LATE_NAN_OUTPUT}R_v kind=rule type=above target=V(a) max=1e9\n");
    let (records, stderr) = non_finite_output_run(&deck, "late_nan_output_rule");
    assert_is_the_non_finite_output_record(&records, &stderr);
}

/// #273: the same late `NaN`, now driving a voltage source through `sig2phys`. It used to reach
/// the matrix and stop the run as `non-finite-state`, whose sentence blames "a source or a gain"
/// for overflowing the solve. It is the block's value, and is now reported as that block's,
/// before the solve, with the converter that carried it.
#[test]
fn a_non_finite_block_output_that_drives_the_circuit_is_blamed_on_the_block() {
    let deck = "V1 a 0 VDRV\nR1 a 0 1k\nT kind=time\nLIM kind=const value=4.995e-4\n\
                GAP kind=sum inputs=LIM,T signs=1,-1\nBAD kind=sqrt in=GAP\n\
                VDRV kind=sig2phys domain=voltage in=BAD\n";
    let (records, stderr) = non_finite_output_run(deck, "late_nan_drive");
    assert_is_the_non_finite_output_record(&records, &stderr);
    assert_eq!(
        records[0]["fields"]["converter"], "VDRV",
        "{:#}",
        records[0]
    );
    assert!(
        stderr.contains(
            "'BAD' is not a finite number, and it drives the circuit through the converter `VDRV`"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("a source or a gain"), "{stderr}");
}

/// #194: a netlist with a syntax error on line 4 leaves a `parse` record whose
/// `where.netlist_line` is 4. Read from the record, never from stderr, and with a `kind=measure`
/// line above the error, whose blanking must not move the numbering.
#[test]
fn a_syntax_error_record_carries_its_netlist_line() {
    let netlist = write(
        "syntax_error_line_4.cir",
        "V1 in 0 12\nR1 in out 1k\nM kind=measure type=rms out=V(out)\nR2 out\nC1 out 0 1u\n",
    );
    let events = scratch("syntax_error_line_4.events.jsonl");
    let _ = fs::remove_file(&events);
    let out = run(&[
        netlist.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-5",
        "--dt",
        "1e-7",
        "--events",
        events.to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "this deck must be refused");
    let stderr = String::from_utf8_lossy(&out.stderr);

    let records = diagnostics(&events);
    assert_eq!(records.len(), 1, "{records:?}\n{stderr}");
    let record = &records[0];
    assert_eq!(record["stage"], "parse", "{record}");
    assert_eq!(record["code"], "parse", "{record}");
    assert_eq!(record["where"]["netlist_line"], 4, "{record}");
    assert_eq!(
        record["fields"]["file"],
        netlist.to_str().unwrap(),
        "{record}"
    );
    // The sentence is the one a person always read, line prefix included.
    let message = record["message"].as_str().expect("a message is a string");
    assert!(message.contains("line 4: "), "{message}");
    assert!(stderr.contains(message), "{stderr}\n{message}");
}

/// #264: a source inside a `.subckt` driven by a converter of the wrong domain is refused as it
/// is at the top level. Its flattened name `X1.Vs` starts with the instance's `X`, which used to
/// skip the check; the run printed a waveform.
#[test]
fn a_wrong_domain_converter_inside_a_subckt_is_refused_like_at_the_top_level() {
    let deck = |domain: &str| {
        format!(
            ".SUBCKT LEAF a b\nVs a b Vs_u\nSIG kind=sinwave va=5 freq=50\n\
             Vs_u kind=sig2phys domain={domain} in=SIG\n.ENDS LEAF\n\
             X1 n1 0 LEAF\nRload n1 0 10\n"
        )
    };
    let args = |p: &Path| {
        run(&[
            p.to_str().unwrap(),
            "--mode",
            "transient",
            "--tfinal",
            "2e-3",
            "--dt",
            "1e-3",
        ])
    };
    let wrong = write("subckt-wrong-domain.cir", &deck("current"));
    let out = args(&wrong);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "source `X1.Vs` takes its value from block `X1.Vs_u`, which is a \
             `sig2phys(domain=current)`. A source driven by a block must name a \
             `sig2phys(domain=voltage)` converter"
        ),
        "{stderr}"
    );
    let right = write("subckt-right-domain.cir", &deck("voltage"));
    let out = args(&right);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// #280: a DC operating point evaluates no blocks, so a source whose value is a converter's
/// output is refused with the reason, instead of failing with "missing value for symbol".
#[test]
fn a_dc_run_with_a_block_driven_source_is_refused_with_the_reason() {
    let deck = "V1 a 0 VDRV\nR1 a 0 1k\nSRC kind=const value=3\n\
                VDRV kind=sig2phys domain=voltage in=SRC\n";
    let path = write("dc-block-driven.cir", deck);
    let events = scratch("dc-block-driven.jsonl");
    let out = run(&[
        path.to_str().unwrap(),
        "--mode",
        "dc",
        "--events",
        events.to_str().unwrap(),
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "source 'V1' takes its value from the converter 'VDRV', a block output, and a DC \
             operating point evaluates no blocks"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("missing value for symbol"), "{stderr}");
    let records = diagnostics(&events);
    assert_eq!(records.len(), 1, "{records:#?}");
    assert_eq!(records[0]["code"], "bad-value", "{:#}", records[0]);
    // The same deck runs in transient.
    let out = run(&[
        path.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "2e-6",
        "--dt",
        "1e-6",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs `deck` for two steps with an event stream; returns the diagnostic records and stderr.
fn run_with_records(name: &str, deck: &str, mode: &str) -> (Vec<serde_json::Value>, String) {
    let path = write(&format!("{name}.cir"), deck);
    let events = scratch(&format!("{name}.jsonl"));
    let _ = fs::remove_file(&events);
    let mut args = vec![
        path.to_str().unwrap().to_string(),
        "--mode".into(),
        mode.into(),
        "--events".into(),
        events.to_str().unwrap().to_string(),
    ];
    if mode == "transient" {
        args.extend(["--tfinal", "2e-6", "--dt", "1e-6"].map(String::from));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(&args);
    assert!(!out.status.success());
    (
        diagnostics(&events),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// #270: a `D` element with no `kind=ideal_diode` card is refused before any step, naming the
/// element and its line, in both modes -- not as an unresolved `D1_Ioff` at the first step.
#[test]
fn a_diode_with_no_parameters_is_refused_naming_the_element_and_the_line() {
    for mode in ["transient", "dc"] {
        let (records, stderr) = run_with_records(
            &format!("diode-no-params-{mode}"),
            "V1 1 0 1\nR1 1 2 1k\nD1 2 0\n",
            mode,
        );
        assert_eq!(records.len(), 1, "{mode}: {records:#?}");
        let r = &records[0];
        assert_eq!(r["code"], "diode-without-parameters", "{r:#}");
        assert_eq!(r["where"]["element"], "D1", "{r:#}");
        assert_eq!(r["where"]["netlist_line"], 3, "{r:#}");
        assert!(r.get("when").is_none(), "refused before any step: {r:#}");
        assert!(stderr.contains("kind=ideal_diode"), "{stderr}");
        assert!(!stderr.contains("D1_Ioff"), "{stderr}");
    }
}

/// #270: a `kind=ideal_diode` card naming no `D` element is `unknown-diode-input`, with the
/// card's line, and its sentence says that case rather than the opposite one.
#[test]
fn diode_parameters_for_no_element_are_refused_naming_the_card_and_its_line() {
    let deck = "V1 1 0 1\nR1 1 2 1k\nD1 2 0 idealdiodemodel\n\
                D1 kind=ideal_diode g_breakdown=0 v_breakdown=-100 g_off=0 v_f=0.4 g_on=100\n\
                D9 kind=ideal_diode g_breakdown=0 v_breakdown=-100 g_off=0 v_f=0.4 g_on=100\n";
    let (records, stderr) = run_with_records("diode-params-no-element", deck, "transient");
    assert_eq!(records.len(), 1, "{records:#?}");
    let r = &records[0];
    assert_eq!(r["code"], "unknown-diode-input", "{r:#}");
    assert_eq!(r["where"]["element"], "D9", "{r:#}");
    assert_eq!(r["where"]["netlist_line"], 5, "{r:#}");
    assert!(
        stderr.contains(
            "a `kind=ideal_diode` card gives parameters for `D9`, and the netlist has no diode \
             element of that name"
        ),
        "{stderr}"
    );
}

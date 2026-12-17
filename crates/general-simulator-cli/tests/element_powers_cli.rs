//! #271: a transient run reports the power every element absorbs, `P(<element>)`, with
//! `--powers all`, and `kind=measure` reads `P(<element>)` with or without it, so average input
//! power, output power and efficiency need no blocks on the sheet.
//!
//! Every check is against something computed here, independently of the code under test: the
//! product of the CSV's own voltage and current columns, the same trapezoidal average done in
//! this file, Tellegen's theorem, and a hand-built `phys2sig`/`product` chain.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-element-powers-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args(args)
        .output()
        .expect("failed to run general-simulator binary")
}

/// A textbook buck: 24 V in, 100 kHz, $D = 0.5$, an R load. Window and step chosen so the
/// debug-build test stays short.
const BUCK: &str = "\
VIN in 0 24
RIN in a 0.02
DSW a sw idealswitchmodel
DSW kind=ideal_switch r_on=0.02 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=1e-6 body_v_f=0.7 body_g_on=100 gate=block ctrl=GATE
D1 0 sw idealdiodemodel
D1 kind=ideal_diode g_breakdown=0 v_breakdown=-100 g_off=1e-6 v_f=0.4 g_on=100
L1 sw out 47e-6
RL out o2 0.03
C1 o2 0 47e-6
R1 o2 0 2.5
DUTY kind=const value=0.5
PWM1 kind=pwm freq=100000 in=DUTY
GATE kind=sig2phys domain=voltage in=PWM1
PIN_AVG  kind=measure type=avg out=P(VIN) from=1.8m to=2m
PDEL_AVG kind=measure type=avg out=-P(VIN) from=1.8m to=2m
POUT_AVG kind=measure type=avg out=P(R1) from=1.8m to=2m
ETA      kind=measure type=efficiency in=-P(VIN) out=P(R1) from=1.8m to=2m
PV  kind=phys2sig node=in
PI  kind=phys2sig branch=VIN
PWR kind=product inputs=PV,PI
BLOCK_AVG kind=measure type=avg out=PWR from=1.8m to=2m
";

/// Every element of [`BUCK`] whose current is recorded, with its terminals.
const ELEMENTS: [(&str, &str, &str); 8] = [
    ("VIN", "in", "0"),
    ("RIN", "in", "a"),
    ("DSW", "a", "sw"),
    ("D1", "0", "sw"),
    ("L1", "sw", "out"),
    ("RL", "out", "o2"),
    ("C1", "o2", "0"),
    ("R1", "o2", "0"),
];

const WINDOW: (f64, f64) = (1.8e-3, 2e-3);

struct Run {
    headers: Vec<String>,
    rows: Vec<Vec<f64>>,
    log: String,
}

impl Run {
    fn of(stem: &str, extra: &[&str]) -> Run {
        let path = scratch(&format!("{stem}.cir"));
        fs::write(&path, BUCK).expect("writing the netlist");
        let mut args = vec![
            path.to_str().unwrap(),
            "--mode",
            "transient",
            "--tfinal",
            "2e-3",
            "--dt",
            "1e-7",
        ];
        args.extend_from_slice(extra);
        let out = run(&args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let csv = String::from_utf8(out.stdout).unwrap();
        let mut lines = csv.lines();
        let headers = lines
            .next()
            .unwrap()
            .split(',')
            .map(str::to_string)
            .collect();
        let rows = lines
            .map(|l| l.split(',').map(|v| v.parse().unwrap()).collect())
            .collect();
        let log = fs::read_to_string(path.with_extension("log")).unwrap();
        Run { headers, rows, log }
    }

    fn column(&self, name: &str) -> usize {
        self.headers
            .iter()
            .position(|h| h == name)
            .unwrap_or_else(|| panic!("no column {name} in {:?}", self.headers))
    }

    fn voltage(&self, row: &[f64], node: &str) -> f64 {
        if node == "0" {
            0.0
        } else {
            row[self.column(&format!("V({node})"))]
        }
    }

    /// $(v_p - v_n)\,i$ from the CSV's voltage and current columns, at every row.
    fn product(&self, element: &str) -> Vec<f64> {
        let (_, p, n) = ELEMENTS.iter().find(|e| e.0 == element).unwrap();
        let i = self.column(&format!("I({element})"));
        self.rows
            .iter()
            .map(|r| (self.voltage(r, p) - self.voltage(r, n)) * r[i])
            .collect()
    }

    fn measured(&self, name: &str) -> f64 {
        self.log
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("no {name} in\n{}", self.log))
            .parse()
            .unwrap()
    }

    /// The trapezoidal average of `values` over [`WINDOW`], with the value linearly interpolated
    /// at both edges: the rule `type=avg` documents, done here on its own.
    fn average(&self, values: &[f64]) -> f64 {
        let (t0, t1) = WINDOW;
        let t: Vec<f64> = self.rows.iter().map(|r| r[0]).collect();
        let at = |x: f64| -> f64 {
            let k = t.partition_point(|&ti| ti < x).clamp(1, t.len() - 1);
            let f = (x - t[k - 1]) / (t[k] - t[k - 1]);
            values[k - 1] + f * (values[k] - values[k - 1])
        };
        let mut points = vec![(t0, at(t0))];
        points.extend(
            t.iter()
                .zip(values)
                .filter(|(ti, _)| **ti > t0 && **ti < t1)
                .map(|(ti, v)| (*ti, *v)),
        );
        points.push((t1, at(t1)));
        let area: f64 = points
            .windows(2)
            .map(|w| 0.5 * (w[1].0 - w[0].0) * (w[0].1 + w[1].1))
            .sum();
        area / (t1 - t0)
    }
}

fn close(a: f64, b: f64, rel: f64) -> bool {
    (a - b).abs() <= rel * b.abs()
}

#[test]
fn every_element_power_is_its_voltage_times_its_current_and_they_sum_to_zero() {
    let run = Run::of("buck-powers-all", &["--powers", "all"]);

    // After the currents and before the blocks, one per element, in netlist order.
    let powers: Vec<&str> = run
        .headers
        .iter()
        .filter(|h| h.starts_with("P("))
        .map(String::as_str)
        .collect();
    assert_eq!(
        powers,
        ELEMENTS
            .iter()
            .map(|e| format!("P({})", e.0))
            .collect::<Vec<_>>()
    );
    assert!(run.column("P(VIN)") > run.column("I(R1)"));
    assert!(run.column("P(R1)") < run.column("DUTY"));

    // Each column is the product of the CSV's own voltage and current, bit for bit.
    for (element, _, _) in ELEMENTS {
        let c = run.column(&format!("P({element})"));
        for (row, expected) in run.rows.iter().zip(run.product(element)) {
            assert_eq!(row[c], expected, "P({element}) at t = {}", row[0]);
        }
    }

    // Passive sign convention: the source delivers (negative), the load absorbs (positive).
    let last = run.rows.last().unwrap();
    assert!(last[run.column("P(VIN)")] < 0.0);
    assert!(last[run.column("P(R1)")] > 0.0);

    // Tellegen: every step's powers sum to zero, to rounding against the largest of them.
    let mut largest: f64 = 0.0;
    let mut worst: f64 = 0.0;
    for row in &run.rows {
        let mut sum = 0.0;
        for (element, _, _) in ELEMENTS {
            let p = row[run.column(&format!("P({element})"))];
            largest = largest.max(p.abs());
            sum += p;
        }
        worst = worst.max(sum.abs());
    }
    assert!(
        worst < 1e-9 * largest,
        "largest residual {worst} W against a largest power of {largest} W"
    );
}

#[test]
fn kind_measure_reads_average_powers_and_the_efficiency_without_blocks() {
    let run = Run::of("buck-powers-measure", &["--powers", "all"]);
    let p_in = run.average(&run.product("VIN"));
    let p_out = run.average(&run.product("R1"));
    let rel = 1e-9;

    assert!(
        close(run.measured("PIN_AVG"), p_in, rel),
        "{} against {p_in}",
        run.measured("PIN_AVG")
    );
    assert!(
        close(run.measured("POUT_AVG"), p_out, rel),
        "{} against {p_out}",
        run.measured("POUT_AVG")
    );
    assert_eq!(run.measured("PDEL_AVG"), -run.measured("PIN_AVG"));
    assert!(p_in < 0.0 && p_out > 0.0);
    let eta = run.measured("ETA");
    assert!(close(eta, p_out / -p_in, rel), "{eta}");
    assert!(eta > 0.9 && eta < 1.0, "{eta}");

    // A hand-built product of two `phys2sig` blocks reads the source's power with the opposite
    // sign: `V(in) I(VIN)` with the SPICE current, which is the power absorbed. Its one-step lag
    // costs it a little agreement.
    assert!(
        close(run.measured("BLOCK_AVG"), run.measured("PIN_AVG"), 1e-3),
        "{} against {}",
        run.measured("BLOCK_AVG"),
        run.measured("PIN_AVG")
    );
}

#[test]
fn a_measurement_reads_a_power_that_is_not_written() {
    let written = Run::of("buck-powers-written", &["--powers", "all"]);
    let default = Run::of("buck-powers-default", &[]);
    let branches = Run::of("buck-powers-branches", &["--currents", "branches"]);

    // The default output is unchanged: no power column.
    assert!(!default.headers.iter().any(|h| h.starts_with("P(")));
    assert!(!branches.headers.iter().any(|h| h.starts_with("P(")));
    // And the measurements are the same numbers, even where `I(R1)` is not written.
    assert_eq!(default.log, written.log);
    assert_eq!(branches.log, written.log);
}

#[test]
fn an_unknown_powers_value_is_refused_by_name() {
    let path = scratch("buck-powers-bad.cir");
    fs::write(&path, BUCK).unwrap();
    let out = run(&[
        path.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-5",
        "--dt",
        "1e-7",
        "--powers",
        "some",
    ]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--powers") && stderr.contains("none or all"),
        "{stderr}"
    );
}

#[test]
fn a_samples_file_says_a_power_is_in_watts() {
    let path = scratch("buck-powers-samples.cir");
    fs::write(&path, BUCK).unwrap();
    let samples = scratch("buck-powers.gsim_samples");
    let out = run(&[
        path.to_str().unwrap(),
        "--mode",
        "transient",
        "--tfinal",
        "1e-4",
        "--dt",
        "1e-7",
        "--powers",
        "all",
        "--format",
        "samples",
        "--out",
        samples.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reader = gsim_samples::Reader::open(fs::read(&samples).unwrap()).expect("it opens");
    let power = reader
        .signals()
        .iter()
        .find(|m| m.name == "P(R1)")
        .expect("a P(R1) signal");
    assert_eq!(power.quantity, "power");
    assert_eq!(power.unit, "W");
}

//! #291: a transient run reports the current through every element that is not an MNA branch --
//! resistors, capacitors, diodes, ideal switches, current sources and `G`/`F` -- as `I(<name>)`
//! columns, and `kind=measure` reads them like any other column.
//!
//! Each check is against something computed independently of the code under test: a zero-volt
//! sense source in series with the element (whose current the solver solves for), a hand
//! derivation, or a conservation law (KCL, Tellegen's theorem, the charge on a capacitor).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-element-currents-{}", std::process::id()));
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

/// Runs `deck` as a transient and returns `(headers, rows)` of its CSV.
fn transient(name: &str, deck: &str, extra: &[&str]) -> (Vec<String>, Vec<Vec<f64>>) {
    let path = write(name, deck);
    let mut args = vec![path.to_str().unwrap(), "--mode", "transient"];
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
    (headers, rows)
}

fn column(headers: &[String], name: &str) -> usize {
    headers
        .iter()
        .position(|h| h == name)
        .unwrap_or_else(|| panic!("no column {name} in {headers:?}"))
}

/// A buck converter with a zero-volt sense source in series with the switch, the diode and the
/// capacitor, so each of their derived currents has a solved twin to be compared with.
const BUCK: &str = "\
VIN in 0 12
RIN in a 0.05
VS a b 0
DSW b sw idealswitchmodel
DSW kind=ideal_switch r_on=0.01 body_g_breakdown=0 body_v_breakdown=-100 body_g_off=1e-6 body_v_f=0.5 body_g_on=100 gate=block ctrl=GATE
VDS 0 k 0
D1 k sw idealdiodemodel
D1 kind=ideal_diode g_breakdown=0 v_breakdown=-100 g_off=1e-6 v_f=0.4 g_on=100
L1 sw out 100e-6
VCS out c 0
C1 c 0 22e-6
R1 out 0 5
DUTY kind=const value=0.4
PWM1 kind=pwm freq=50000 in=DUTY
GATE kind=sig2phys domain=voltage in=PWM1
";

/// Every two-terminal element of [`BUCK`], with its terminals, for the power balance.
const BUCK_ELEMENTS: [(&str, &str, &str); 10] = [
    ("VIN", "in", "0"),
    ("RIN", "in", "a"),
    ("VS", "a", "b"),
    ("DSW", "b", "sw"),
    ("VDS", "0", "k"),
    ("D1", "k", "sw"),
    ("L1", "sw", "out"),
    ("VCS", "out", "c"),
    ("C1", "c", "0"),
    ("R1", "out", "0"),
];

const BUCK_ARGS: [&str; 4] = ["--tfinal", "2e-3", "--dt", "1e-7"];

fn node_voltage(headers: &[String], row: &[f64], node: &str) -> f64 {
    if node == "0" {
        0.0
    } else {
        row[column(headers, &format!("V({node})"))]
    }
}

#[test]
fn a_buck_reports_each_element_current_equal_to_a_series_sense_source() {
    let (headers, rows) = transient("buck-sense.cir", BUCK, &BUCK_ARGS);
    for name in ["I(RIN)", "I(DSW)", "I(D1)", "I(C1)", "I(R1)"] {
        column(&headers, name);
    }
    // The switch's channel and body diode, the diode's segments and the capacitor's integrator
    // recursion, each against the branch current the solver solved for in series with it.
    for (derived, solved) in [
        ("I(DSW)", "I(VS)"),
        ("I(D1)", "I(VDS)"),
        ("I(C1)", "I(VCS)"),
    ] {
        let (d, s) = (column(&headers, derived), column(&headers, solved));
        let worst = rows
            .iter()
            .map(|r| (r[d] - r[s]).abs())
            .fold(0.0_f64, f64::max);
        let scale = rows.iter().map(|r| r[s].abs()).fold(0.0_f64, f64::max);
        assert!(
            worst <= 1e-9 * scale,
            "{derived} differs from {solved} by up to {worst} (largest current {scale})"
        );
    }
}

/// Tellegen's theorem: with every element's voltage and current taken by the same convention,
/// the powers sum to zero at every instant, because the reported currents satisfy KCL at every
/// node. Summed over one switching period, the energy every element absorbs is likewise zero:
/// what the source delivers is what the switch, the diode and the resistors dissipate plus what
/// the inductor and the capacitor store.
#[test]
fn a_buck_conserves_power_at_every_step_and_energy_over_a_period() {
    let (headers, rows) = transient("buck-energy.cir", BUCK, &BUCK_ARGS);
    let elements = &BUCK_ELEMENTS;
    let powers: Vec<(f64, f64, f64)> = rows
        .iter()
        .map(|r| {
            let mut sum = 0.0;
            let mut largest = 0.0_f64;
            for (name, p, n) in elements {
                let v = node_voltage(&headers, r, p) - node_voltage(&headers, r, n);
                let power = v * r[column(&headers, &format!("I({name})"))];
                sum += power;
                largest = largest.max(power.abs());
            }
            (r[0], sum, largest)
        })
        .collect();

    let largest = powers.iter().map(|p| p.2).fold(0.0_f64, f64::max);
    let worst = powers.iter().map(|p| p.1.abs()).fold(0.0_f64, f64::max);
    assert!(
        worst <= 1e-9 * largest,
        "the element powers sum to {worst} W at worst, against {largest} W in the largest one"
    );

    // The last whole 20 us period of the run, trapezoidally.
    let period = 1.0 / 50e3;
    let t_end = rows.last().unwrap()[0];
    let window: Vec<&(f64, f64, f64)> = powers
        .iter()
        .filter(|p| p.0 >= t_end - period - 1e-12)
        .collect();
    let integrate = |f: &dyn Fn(&(f64, f64, f64)) -> f64| -> f64 {
        window
            .windows(2)
            .map(|w| (w[1].0 - w[0].0) * (f(w[0]) + f(w[1])) / 2.0)
            .sum()
    };
    let net = integrate(&|p| p.1);
    let gross = integrate(&|p| p.2);
    assert!(
        net.abs() <= 1e-9 * gross,
        "net energy over a period {net} J against {gross} J moved by the largest element"
    );
}

/// `kind=measure` names an element current like any column, and its RMS agrees with the same
/// integral computed here from the CSV -- and with the RMS of the series sense source.
#[test]
fn kind_measure_reads_an_element_current() {
    let deck = format!(
        "{BUCK}\
         IC_RMS kind=measure type=rms out=I(C1) from=1.6m to=2m\n\
         ICS_RMS kind=measure type=rms out=I(VCS) from=1.6m to=2m\n\
         ISW_RMS kind=measure type=rms out=I(DSW) from=1.6m to=2m\n"
    );
    let path = write("buck-measure.cir", &deck);
    let mut args = vec![path.to_str().unwrap(), "--mode", "transient"];
    args.extend_from_slice(&BUCK_ARGS);
    let out = run(&args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let csv = String::from_utf8(out.stdout).unwrap();
    let mut lines = csv.lines();
    let headers: Vec<String> = lines
        .next()
        .unwrap()
        .split(',')
        .map(str::to_string)
        .collect();
    let rows: Vec<Vec<f64>> = lines
        .map(|l| l.split(',').map(|v| v.parse().unwrap()).collect())
        .collect();
    let log = fs::read_to_string(path.with_extension("log")).unwrap();
    let measured = |name: &str| -> f64 {
        log.lines()
            .find_map(|l| l.strip_prefix(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("no {name} in\n{log}"))
            .parse()
            .unwrap()
    };
    // The exact integral of the square of a piecewise-linear signal, over the samples inside
    // the window.
    let rms = |name: &str| -> f64 {
        let c = column(&headers, name);
        let s: Vec<(f64, f64)> = rows
            .iter()
            .filter(|r| r[0] >= 1.6e-3 - 1e-12)
            .map(|r| (r[0], r[c]))
            .collect();
        let integral: f64 = s
            .windows(2)
            .map(|w| {
                (w[1].0 - w[0].0) / 3.0 * (w[0].1 * w[0].1 + w[0].1 * w[1].1 + w[1].1 * w[1].1)
            })
            .sum();
        (integral / (s.last().unwrap().0 - s[0].0)).sqrt()
    };
    let close = |a: f64, b: f64| ((a - b) / b).abs() < 1e-6;
    for (measure, col) in [("IC_RMS", "I(C1)"), ("ISW_RMS", "I(DSW)")] {
        assert!(
            close(measured(measure), rms(col)),
            "{measure} = {} against {} from the CSV",
            measured(measure),
            rms(col)
        );
    }
    assert!(close(measured("IC_RMS"), measured("ICS_RMS")), "{log}");
}

/// Each linear kind against its hand-derived current, with SPICE's sign conventions: a current
/// source and a `G`/`F` push their current from their first terminal, through themselves, to
/// their second.
#[test]
fn each_linear_kind_reports_its_hand_derived_current() {
    let deck = "\
.param RL=3k
V1 a 0 10
R1 a b 2k
R2 b 0 {RL}
I1 0 c 1m
R3 c 0 1k
G1 0 d b 0 2m
R4 d 0 1k
F1 0 e V1 0.5
R5 e 0 1k
I2 0 f SIN(0 1m 1k)
R6 f 0 1k
";
    let (headers, rows) = transient(
        "linear-kinds.cir",
        deck,
        &["--tfinal", "1e-3", "--dt", "1e-5"],
    );
    let at = |row: &[f64], name: &str| row[column(&headers, name)];
    for row in &rows {
        // V(b) = 10 * 3k / 5k = 6 V, and 10 V / 5 kohm through both resistors.
        assert!((at(row, "I(R1)") - 2e-3).abs() < 1e-12, "{row:?}");
        assert!((at(row, "I(R2)") - 2e-3).abs() < 1e-12, "{row:?}");
        // 1 mA from ground through I1 into c, and on through R3 back to ground.
        assert!((at(row, "I(I1)") - 1e-3).abs() < 1e-12, "{row:?}");
        assert!((at(row, "I(R3)") - 1e-3).abs() < 1e-12, "{row:?}");
        // 2 mS times V(b) = 6 V.
        assert!((at(row, "I(G1)") - 12e-3).abs() < 1e-12, "{row:?}");
        // Half of I(V1), which is -2 mA (it flows into the source's positive terminal).
        assert!((at(row, "I(F1)") - -1e-3).abs() < 1e-12, "{row:?}");
        // A time-varying source reports its value at the row's own time.
        let t = row[0];
        let expected = 1e-3 * (2.0 * std::f64::consts::PI * 1e3 * t).sin();
        assert!((at(row, "I(I2)") - expected).abs() < 1e-12, "{row:?}");
        assert!((at(row, "I(R6)") - expected).abs() < 1e-12, "{row:?}");
    }
}

/// A capacitor's current is the integrator's own. The run opens with a few backward-Euler steps
/// (the first step, then the cooldown after it) and continues trapezoidally, and on every step
/// the change in the capacitor's charge is exactly that step's quadrature of the reported
/// currents: $\Delta q = i_{n+1}\,\Delta t$ on a backward-Euler step and
/// $\Delta q = \tfrac{\Delta t}{2}(i_n + i_{n+1})$ on a trapezoidal one. A finite difference of
/// the voltage would satisfy the first and never the second.
#[test]
fn a_capacitor_current_is_the_integrators_and_conserves_charge() {
    let deck = "V1 a 0 1\nR1 a b 1k\nC1 b 0 1u\n";
    let dt = 1e-5;
    let (headers, rows) = transient("rc.cir", deck, &["--tfinal", "1e-3", "--dt", "1e-5"]);
    let (vb, ic, ir) = (
        column(&headers, "V(b)"),
        column(&headers, "I(C1)"),
        column(&headers, "I(R1)"),
    );
    let c = 1e-6;
    // The first step starts from rest: backward Euler, C v_1 / dt.
    assert!(
        (rows[0][ic] - c * rows[0][vb] / dt).abs() < 1e-15,
        "{:?}",
        rows[0]
    );
    for row in &rows {
        assert!((row[ic] - row[ir]).abs() < 1e-12, "KCL at b: {row:?}");
    }
    let same = |a: f64, b: f64| (a - b).abs() <= 1e-12 * b.abs();
    let mut trapezoidal = Vec::new();
    for w in rows.windows(2) {
        let step = w[1][0] - w[0][0];
        let dq = c * (w[1][vb] - w[0][vb]);
        let euler = same(dq, step * w[1][ic]);
        let trap = same(dq, step * (w[0][ic] + w[1][ic]) / 2.0);
        assert!(
            euler || trap,
            "step to t = {}: the charge moved {dq} C, which is neither quadrature of the currents",
            w[1][0]
        );
        trapezoidal.push(trap);
    }
    // Some opening steps are backward Euler, and from the first trapezoidal one on, all are.
    let first = trapezoidal
        .iter()
        .position(|t| *t)
        .expect("a trapezoidal step");
    assert!(first >= 1, "the first step is backward Euler");
    assert!(trapezoidal[first..].iter().all(|t| *t), "{trapezoidal:?}");
    // And it is the circuit's current: (1/R) exp(-t/RC), to the integrator's accuracy.
    for row in &rows[10..] {
        let exact = 1e-3 * (-row[0] / 1e-3).exp();
        assert!(
            ((row[ic] - exact) / exact).abs() < 1e-3,
            "{row:?} against {exact}"
        );
    }
}

/// An adaptive run picks its own steps and formulas; the capacitor current still follows them.
#[test]
fn an_adaptive_run_keeps_the_capacitor_current_consistent() {
    let deck = "V1 a 0 PULSE(0 1 0 1u 1u 0.5m 1m)\nR1 a b 1k\nC1 b 0 1u\n";
    let (headers, rows) = transient("rc-adaptive.cir", deck, &["--tfinal", "2e-3"]);
    let (ic, ir) = (column(&headers, "I(C1)"), column(&headers, "I(R1)"));
    for row in &rows {
        assert!(
            (row[ic] - row[ir]).abs() <= 1e-9 * (1e-3 + row[ir].abs()),
            "{row:?}"
        );
    }
}

#[test]
fn currents_branches_writes_only_the_solved_currents() {
    let (headers, _) = transient(
        "branches.cir",
        "V1 a 0 1\nR1 a b 1k\nC1 b 0 1u\nL1 b 0 1m\n",
        &["--tfinal", "1e-4", "--dt", "1e-5", "--currents", "branches"],
    );
    assert_eq!(headers, ["t", "V(a)", "V(b)", "I(V1)", "I(L1)"]);

    let path = write("bad-currents.cir", "V1 a 0 1\nR1 a 0 1k\n");
    let out = run(&[
        path.to_str().unwrap(),
        "--mode",
        "transient",
        "--currents",
        "some",
    ]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--currents"), "{stderr}");
    assert!(stderr.contains("all or branches"), "{stderr}");
}

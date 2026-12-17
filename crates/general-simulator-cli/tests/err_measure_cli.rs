//! #303: `kind=measure type=err2` returned a negative number. Xyce's `ERR2` is the mean of the
//! per-sample relative difference's *magnitude*, so it is never negative; the measurement summed
//! the signed terms. And `err1`, `err2` and `error` accepted `from=`/`to=` and read the whole run.
//!
//! Every value is checked against the same quantity computed in this file from the run's CSV.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gs-err-measure-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir.join(name)
}

/// A series RL at 50 Hz and an ammeter on the inductor, the case the issue reports. The ammeter
/// is a block output, so it trails `I(L1)` by one step; that lag is the difference compared.
const RL: &str = "\
V1 in 0 SIN(0 325 50)
R1 in a 470
L1 a 0 1
am_i kind=phys2sig branch=L1
E2_FULL kind=measure type=err2 out=am_i ref=I(L1)
E2_WIN  kind=measure type=err2 out=am_i ref=I(L1) from=20m to=60m
E1_WIN  kind=measure type=err1 out=am_i ref=I(L1) from=20m to=60m
E2_MIN  kind=measure type=err2 out=am_i ref=I(L1) minval=0.05 from=20m to=60m
L2_WIN  kind=measure type=error out=am_i ref=I(L1) norm=l2 from=20m to=60m
";

struct Run {
    t: Vec<f64>,
    m: Vec<f64>,
    c: Vec<f64>,
    log: String,
}

fn run() -> Run {
    let path = scratch("rl.cir");
    fs::write(&path, RL).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_general-simulator"))
        .args([
            path.to_str().unwrap(),
            "--mode",
            "transient",
            "--tfinal",
            "60e-3",
            "--dt",
            "1e-5",
        ])
        .output()
        .expect("runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let csv = String::from_utf8(out.stdout).unwrap();
    let mut lines = csv.lines();
    let headers: Vec<&str> = lines.next().unwrap().split(',').collect();
    let col = |n: &str| headers.iter().position(|h| *h == n).unwrap();
    let (it, im, ic) = (col("t"), col("am_i"), col("I(L1)"));
    let rows: Vec<Vec<f64>> = lines
        .map(|l| l.split(',').map(|v| v.parse().unwrap()).collect())
        .collect();
    Run {
        t: rows.iter().map(|r| r[it]).collect(),
        m: rows.iter().map(|r| r[im]).collect(),
        c: rows.iter().map(|r| r[ic]).collect(),
        log: fs::read_to_string(path.with_extension("log")).unwrap(),
    }
}

impl Run {
    fn measured(&self, name: &str) -> f64 {
        self.log
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("no {name} in\n{}", self.log))
            .parse()
            .unwrap()
    }

    /// Each sample's relative difference inside `[t0, t1]`, both series on one grid already.
    fn terms(&self, minval: f64, t0: f64, t1: f64) -> Vec<f64> {
        (0..self.t.len())
            .filter(|&i| self.t[i] >= t0 && self.t[i] <= t1)
            .map(|i| (self.m[i] - self.c[i]) / minval.max(self.m[i].abs()))
            .collect()
    }
}

fn mean(xs: &[f64]) -> f64 {
    xs.iter().sum::<f64>() / xs.len() as f64
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * b.abs()
}

#[test]
fn err2_is_the_mean_magnitude_and_never_negative() {
    let run = run();
    let all = run.terms(1e-12, f64::NEG_INFINITY, f64::INFINITY);
    // What the issue saw: the signed mean of the whole run is negative, set by the first step,
    // where the ammeter still reads 0 and the inductor already carries current.
    assert!(mean(&all) < 0.0);
    let expected: Vec<f64> = all.iter().map(|x| x.abs()).collect();
    let e2 = run.measured("E2_FULL");
    assert!(e2 > 0.0, "{e2}");
    assert!(
        close(e2, mean(&expected)),
        "{e2} against {}",
        mean(&expected)
    );
}

#[test]
fn the_comparison_measures_honour_their_window() {
    let run = run();
    let win = run.terms(1e-12, 20e-3, 60e-3);
    let abs: Vec<f64> = win.iter().map(|x| x.abs()).collect();
    let sq: Vec<f64> = win.iter().map(|x| x * x).collect();
    assert!(close(run.measured("E2_WIN"), mean(&abs)), "{}", run.log);
    assert!(
        close(run.measured("E1_WIN"), mean(&sq).sqrt()),
        "{}",
        run.log
    );
    let floored: Vec<f64> = run
        .terms(0.05, 20e-3, 60e-3)
        .iter()
        .map(|x| x.abs())
        .collect();
    assert!(close(run.measured("E2_MIN"), mean(&floored)), "{}", run.log);
    let diff_sq: Vec<f64> = (0..run.t.len())
        .filter(|&i| run.t[i] >= 20e-3 && run.t[i] <= 60e-3)
        .map(|i| (run.m[i] - run.c[i]).powi(2))
        .collect();
    assert!(
        close(run.measured("L2_WIN"), mean(&diff_sq).sqrt()),
        "{}",
        run.log
    );
    // The window changes the answer: the start-up step is outside it.
    assert!(run.measured("E2_WIN") < 1.0 && run.measured("E2_FULL") > 1.0);
}

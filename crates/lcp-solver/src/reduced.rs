//! Trying a known active set before pivoting for a new one.
//!
//! Lemke starts every call from the all-blocking basis. In a transient simulation that basis is
//! wrong on most steps — a freewheel diode conducts for most of a switch-off interval — so the
//! algorithm pivots its way back to the active set it found at the previous step, 10 ns earlier.
//! The physical active set changes only at switching instants, a few times per switching period
//! out of thousands of steps.
//!
//! So: take the previous step's active set, solve for it directly, and **check** the result. If
//! every complementarity condition holds, it is a solution. Where the solution is unique — the
//! usual case here, `M` being a P-matrix for a passive network — it is *the* solution, the same
//! one Lemke would have reached by pivoting.
//!
//! This is a verified shortcut, not a guess. It computes a candidate and then tests it against
//! the problem's own conditions; nothing is assumed about which devices ought to be conducting.
//! A candidate that fails any test is discarded and Lemke runs untouched.

/// Tolerance for the sign and complementarity tests on a candidate.
///
/// Deliberately the same `EPS` Lemke's own ratio test and trivial-case check use, so the shortcut
/// cannot accept a point the full algorithm would have rejected.
use crate::tableau::EPS;

/// Solves `a x = b` for a small dense `a`, by Gaussian elimination with partial pivoting.
///
/// Local to this crate on purpose: `lcp-solver` documents having no knowledge of `general-mna`
/// or of circuits, and that isolation is worth more than sharing forty lines of elimination with
/// the factorisation in `general-mna`. `a` is the active set's square sub-matrix, so it is at
/// most the number of device segments and usually far smaller.
///
/// Returns `None` if `a` is singular to within `tolerance`, which is a reason to fall back rather
/// than an error: a singular reduced system means this active set is not the right one.
/// Solves `a x = b` in place for a small dense row-major `a`, by Gaussian elimination with
/// partial pivoting.
///
/// Local to this crate on purpose: `lcp-solver` documents having no knowledge of `general-mna`
/// or of circuits, and that isolation is worth more than sharing forty lines of elimination.
///
/// `a` is flat and row-major rather than `Vec<Vec<f64>>` because this runs once per timestep:
/// a nested matrix of order `k` is `k + 1` allocations where this is one, and on a small circuit
/// the allocations cost more than the arithmetic they carry.
///
/// Returns `false` if `a` is singular to within `tolerance`, which is a reason to fall back
/// rather than an error: a singular reduced system means this active set is not the right one.
fn solve_dense_in_place(a: &mut [f64], b: &mut [f64], n: usize, tolerance: f64) -> bool {
    debug_assert_eq!(a.len(), n * n);
    debug_assert_eq!(b.len(), n);
    for column in 0..n {
        let mut pivot = column;
        let mut best = a[column * n + column].abs();
        for row in column + 1..n {
            let candidate = a[row * n + column].abs();
            if candidate > best {
                best = candidate;
                pivot = row;
            }
        }
        if best <= tolerance {
            return false;
        }
        if pivot != column {
            for col in 0..n {
                a.swap(column * n + col, pivot * n + col);
            }
            b.swap(column, pivot);
        }
        let diagonal = a[column * n + column];
        for row in column + 1..n {
            let factor = a[row * n + column] / diagonal;
            if factor == 0.0 {
                continue;
            }
            for col in column..n {
                a[row * n + col] -= factor * a[column * n + col];
            }
            b[row] -= factor * b[column];
        }
    }
    for row in (0..n).rev() {
        let mut sum = b[row];
        for col in row + 1..n {
            sum -= a[row * n + col] * b[col];
        }
        b[row] = sum / a[row * n + row];
    }
    true
}

/// The candidate solution for `active`, if it satisfies every condition of the LCP.
///
/// `active` is the set of indices a previous solution had `z_i > 0` on. For those,
/// complementarity demands `w_i = 0`, so `(M z + q)_i = 0` with `z` zero off the set — a square
/// system in the active entries alone. The candidate is then accepted only if it passes all of
/// `z >= 0`, `w >= 0` and `w . z = 0`, each tested on the full problem rather than the reduced
/// one.
pub(crate) fn try_active_set(
    m: &[Vec<f64>],
    q: &[f64],
    active: &[usize],
) -> Option<(Vec<f64>, Vec<f64>)> {
    let n = q.len();
    if active.is_empty() || active.len() > n {
        return None;
    }
    let k = active.len();

    // (M z + q)_i = 0 for i in the active set, z zero elsewhere.
    let mut reduced = vec![0.0; k * k];
    for (row_index, &row) in active.iter().enumerate() {
        for (col_index, &col) in active.iter().enumerate() {
            reduced[row_index * k + col_index] = m[row][col];
        }
    }
    let mut solved: Vec<f64> = active.iter().map(|&row| -q[row]).collect();
    if !solve_dense_in_place(&mut reduced, &mut solved, k, EPS) {
        return None;
    }

    let mut z = vec![0.0; n];
    for (&index, &value) in active.iter().zip(solved.iter()) {
        // A conducting device must conduct forwards. A negative answer here means this active
        // set is wrong, not that the problem is.
        if value < -EPS {
            return None;
        }
        z[index] = value.max(0.0);
    }

    // w = M z + q, on the whole problem.
    let mut w = vec![0.0; n];
    for row in 0..n {
        let mut sum = q[row];
        for (col, &z_col) in z.iter().enumerate() {
            if z_col != 0.0 {
                sum += m[row][col] * z_col;
            }
        }
        if sum < -EPS {
            return None;
        }
        w[row] = sum.max(0.0);
    }

    // Complementarity, tested rather than assumed: the active rows were solved for `w_i = 0`,
    // but in finite precision "solved for" is not "is", and an ill-conditioned reduced system
    // can satisfy its own equations while leaving a residual here.
    for &index in active {
        if w[index].abs() > EPS {
            return None;
        }
    }

    Some((w, z))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lemke::solve;

    /// `M = I`, `q` with one negative entry: the solution is `z = -q` there, zero elsewhere.
    fn identity_problem() -> (Vec<Vec<f64>>, Vec<f64>) {
        let m = vec![
            vec![1.0, 0.0, 0.0],
            vec![0.0, 1.0, 0.0],
            vec![0.0, 0.0, 1.0],
        ];
        (m, vec![2.0, -3.0, 1.0])
    }

    #[test]
    fn the_right_active_set_is_accepted_and_agrees_with_lemke() {
        let (m, q) = identity_problem();
        let cold = solve(&m, &q).unwrap();
        let active: Vec<usize> = (0..3).filter(|&i| cold.z[i] > 0.0).collect();
        assert_eq!(
            active,
            vec![1],
            "fixture does not have the active set this test assumes"
        );

        let (w, z) = try_active_set(&m, &q, &active).expect("the correct active set was rejected");
        assert_eq!(z, cold.z, "z differed from Lemke's for the same active set");
        for i in 0..3 {
            assert!(
                w[i] >= -EPS && z[i] >= -EPS,
                "sign condition violated at {i}"
            );
            assert!(w[i] * z[i] <= EPS, "complementarity violated at {i}");
        }
    }

    #[test]
    fn a_wrong_active_set_is_rejected_rather_than_returned() {
        // This is the property the whole shortcut rests on: offered an active set that is not
        // the solution's, it must refuse, not return a plausible-looking answer.
        //
        // What this test does and does not establish, measured by mutation rather than assumed:
        // removing all three acceptance checks makes it fail, so the rejection behaviour is
        // genuinely covered. Removing any *one* of them does not, because they overlap -- a set
        // that drives its own `z` negative also leaves some `w` negative once that `z` is
        // clamped, so a different check catches it. They are defence in depth, and this covers
        // the aggregate, not each branch. Isolating one would need a fixture contrived so that
        // exactly one condition fails, which would test the fixture more than the code.
        //
        // Worth knowing alongside it: `dae-runtime`'s own tests do not fail when the checks are
        // removed either. Their circuits are small enough that the previous active set is simply
        // correct, so nothing needs rejecting. The rejection path is exercised by real converter
        // runs -- about 20% of calls on a twelve-leg bridge, at the switching instants -- not by
        // the unit suite.
        //
        // Index 0 has q = 2 > 0, so forcing it active drives its own z negative.
        let (m, q) = identity_problem();
        assert!(
            try_active_set(&m, &q, &[0]).is_none(),
            "an active set that needs a negative z was accepted"
        );
        // Index 2 likewise: q = 1 > 0.
        assert!(try_active_set(&m, &q, &[2]).is_none());
        // And the set that leaves the genuinely-negative row inactive leaves w < 0 there.
        assert!(try_active_set(&m, &q, &[0, 2]).is_none());
    }

    #[test]
    fn an_empty_or_oversized_active_set_is_refused() {
        let (m, q) = identity_problem();
        assert!(
            try_active_set(&m, &q, &[]).is_none(),
            "empty set must fall through to Lemke"
        );
        assert!(
            try_active_set(&m, &q, &[0, 1, 2, 2]).is_none(),
            "oversized set must be refused"
        );
    }

    #[test]
    fn a_singular_reduced_system_is_refused_rather_than_dividing_by_zero() {
        // Two identical rows: any active set covering both has a singular sub-matrix. The
        // shortcut must fall back, not produce infinities.
        let m = vec![vec![1.0, 1.0], vec![1.0, 1.0]];
        let q = vec![-1.0, -1.0];
        let result = try_active_set(&m, &q, &[0, 1]);
        assert!(
            result.is_none(),
            "a singular reduced system was solved anyway: {result:?}"
        );
    }

    #[test]
    fn coupled_devices_round_trip_through_the_shortcut() {
        // Off-diagonal coupling, which is what makes this a real LCP rather than n scalar
        // decisions -- the case the simulator always has.
        let m = vec![
            vec![2.0, 1.0, 0.0, 0.0],
            vec![1.0, 2.0, 0.5, 0.0],
            vec![0.0, 0.5, 2.0, 1.0],
            vec![0.0, 0.0, 1.0, 2.0],
        ];
        let q = vec![-4.0, -2.0, 3.0, -1.0];
        let cold = solve(&m, &q).unwrap();
        let active: Vec<usize> = (0..4).filter(|&i| cold.z[i] > 0.0).collect();
        assert!(
            active.len() >= 2,
            "fixture is too simple: active set {active:?}"
        );

        let (_, z) = try_active_set(&m, &q, &active).expect("the correct active set was rejected");
        for i in 0..4 {
            assert!(
                (z[i] - cold.z[i]).abs() <= 1e-12 * cold.z[i].abs().max(1.0),
                "z[{i}] differed: {} vs Lemke's {}",
                z[i],
                cold.z[i]
            );
        }
    }
}

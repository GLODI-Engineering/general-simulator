use crate::tableau::{Tableau, EPS};

#[derive(Debug, Clone, PartialEq)]
pub struct Solution {
    pub w: Vec<f64>,
    pub z: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LcpError {
    /// Lemke's algorithm reached a "secondary ray": the entering variable's column had no
    /// positive entry to pivot on, so the almost-complementary path runs off to infinity
    /// instead of finding a solution. This is a valid outcome for some `(M, q)` (e.g. `M` not
    /// copositive-plus) and does not necessarily mean the LCP is infeasible in general — only
    /// that Lemke's path failed to certify a solution.
    RayTermination,
    /// The pivot count exceeded the safety cap without terminating. With Bland's-rule-style
    /// tie-breaking this should not happen on well-posed circuit-sized problems; treat it as a
    /// bug or a pathological input if it does.
    MaxIterationsExceeded,
    /// `M` or `q` contained a NaN or infinity — e.g. from an overflowing upstream device
    /// parameter, or an ill-conditioned circuit. Checked explicitly up front so this returns a
    /// clean error instead of reaching a `partial_cmp().unwrap()` panic partway through pivoting
    /// (`NaN.partial_cmp(_)` is `None`).
    NonFiniteInput,
}

/// Solve `w = M z + q`, `w, z >= 0`, `w . z = 0` via Lemke's algorithm.
///
/// `M` must be `n x n` (row-major, `M[row][col]`), `q` length `n`. Uses the all-ones covering
/// vector `d`, the standard choice unless a problem-specific covering vector is known to do
/// better.
/// Solves the LCP, trying the active set of a previous solution before pivoting for a new one.
///
/// Identical in result to [`solve`]: the shortcut computes a candidate for `previous`'s active
/// set and accepts it only if it satisfies `w = Mz + q`, `w >= 0`, `z >= 0` and `w . z = 0` —
/// the problem's own conditions, tested on the full problem. Where the solution is unique, which
/// is the case for the P-matrices a passive network produces, a point satisfying all of them *is*
/// the solution Lemke would have found. Anything that fails a test is discarded and `solve` runs
/// untouched.
///
/// Pass the `z` of the previous step's solution. `None`, or an all-zero `z`, goes straight to
/// `solve`.
///
/// # Why this is worth a separate entry point
///
/// Lemke begins from the all-blocking basis every time. Measured on a twelve-leg bridge, 50,000
/// steps: 75% of calls had to pivot, 7.2 pivots on average, each a full sweep of a 48 x 98
/// tableau — about 1.3 billion operations to re-derive, step after step, an active set that
/// changes only when a switch moves.
pub fn solve_warm(
    m: &[Vec<f64>],
    q: &[f64],
    previous: Option<&[f64]>,
) -> Result<Solution, LcpError> {
    let n = q.len();
    if let Some(previous) = previous.filter(|previous| previous.len() == n) {
        let active: Vec<usize> = (0..n).filter(|&i| previous[i] > 0.0).collect();
        if let Some((w, z)) = crate::reduced::try_active_set(m, q, &active) {
            // Every simulation test in the workspace runs in debug, so this compares the
            // shortcut against the full algorithm on every LCP call of every one of them.
            // A disagreement means either that this `(M, q)` has more than one solution — in
            // which case the shortcut would quietly change results rather than speed them up —
            // or that the acceptance tests above are too loose.
            // Every simulation test in the workspace runs in debug, so this compares the
            // shortcut against the full algorithm on every LCP call in every one of them.
            //
            // It compares `z`, and deliberately not `w`. `z` is what a caller reads -- it is
            // each device segment's activity, and the fold uses nothing else -- and across
            // 25,827 warm-path calls on two converter decks it agreed with Lemke to within
            // 4.4e-16, one or two units in the last place, with the active set never once
            // differing. `w` disagrees by up to 8e-9 on the same runs, and the reason is worth
            // recording: Lemke reports its basic variables from a tableau that has been pivoted
            // repeatedly, so its `w` carries the accumulated error of those pivots, while the
            // value here is `M z + q` evaluated once. The two are the same quantity and this one
            // is the better estimate of it, so asserting equality with Lemke's would be
            // asserting the less accurate number. `w >= 0` and `w . z = 0` are what actually
            // matter about it, and `try_active_set` tests both before returning.
            debug_assert!(
                {
                    let cold = solve(m, q).expect("the warm path accepted a solvable problem");
                    let same_set = (0..n).all(|i| (cold.z[i] > 0.0) == (z[i] > 0.0));
                    let same_values =
                        (0..n).all(|i| (cold.z[i] - z[i]).abs() <= 1e-9 * cold.z[i].abs().max(1.0));
                    same_set && same_values
                },
                "the warm active set gave a different z than Lemke: either this LCP has more \
                 than one solution, in which case the shortcut would change results rather than \
                 only speed them up, or the acceptance tests in `try_active_set` are too loose"
            );
            return Ok(Solution { w, z });
        }
    }
    solve(m, q)
}

pub fn solve(m: &[Vec<f64>], q: &[f64]) -> Result<Solution, LcpError> {
    let n = q.len();
    assert_eq!(m.len(), n, "M must have n rows");
    for row in m {
        assert_eq!(row.len(), n, "M must have n columns");
    }
    let d = vec![1.0; n];
    solve_with_covering_vector(m, q, &d)
}

/// Same as [`solve`] but with an explicit covering vector `d` (must be strictly positive for
/// Lemke's algorithm's feasibility argument to hold).
pub fn solve_with_covering_vector(
    m: &[Vec<f64>],
    q: &[f64],
    d: &[f64],
) -> Result<Solution, LcpError> {
    let n = q.len();
    if n == 0 {
        return Ok(Solution {
            w: vec![],
            z: vec![],
        });
    }

    if q.iter().any(|v| !v.is_finite())
        || m.iter().flatten().any(|v| !v.is_finite())
        || d.iter().any(|v| !v.is_finite())
    {
        return Err(LcpError::NonFiniteInput);
    }

    // Trivial case: q already feasible with z = 0, no pivoting (and no z0) needed at all.
    if q.iter().all(|&qi| qi >= -EPS) {
        return Ok(Solution {
            w: q.iter().map(|&qi| qi.max(0.0)).collect(),
            z: vec![0.0; n],
        });
    }

    for &di in d {
        assert!(di > 0.0, "covering vector must be strictly positive");
    }
    let mut t = Tableau::new(m, q, d);

    // Drive z0 in: pivot on the row minimizing q_i / d_i, so that after this one pivot every
    // row's RHS becomes q_i - (q_r0/d_r0) * d_i >= 0 (this is why d must be strictly positive
    // and why the ratio, not the raw q_i, is what must be minimized in general).
    let r0 = (0..n)
        .min_by(|&a, &b| (q[a] / d[a]).partial_cmp(&(q[b] / d[b])).unwrap())
        .unwrap();
    let z0_col = t.z0_col();
    let mut leaving = t.pivot(r0, z0_col);

    let max_iters = 200 * n + 1000;
    for _ in 0..max_iters {
        let entering = t.complement(leaving);
        let row = match t.ratio_test(entering) {
            Some(r) => r,
            None => return Err(LcpError::RayTermination),
        };
        let left = t.pivot(row, entering);
        if left == z0_col {
            return Ok(extract(&t));
        }
        leaving = left;
    }
    Err(LcpError::MaxIterationsExceeded)
}

fn extract(t: &Tableau) -> Solution {
    let n = t.n;
    let mut w = vec![0.0; n];
    let mut z = vec![0.0; n];
    let rhs = t.rhs_col();
    for row in 0..n {
        let var = t.basis[row];
        let val = t.rows[row][rhs].max(0.0);
        if var < n {
            w[var] = val;
        } else if var < 2 * n {
            z[var - n] = val;
        }
        // var == z0_col: z0 is nonbasic at solution (0), nothing to record.
    }
    Solution { w, z }
}

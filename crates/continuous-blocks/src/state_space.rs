//! A descriptor state-space system `E * dx/dt = A*x + B*u`, `y = C*x + D*u` — the same
//! `A x + K dx/dt = B u` shape `general-mna` uses for circuits, with `K = E` (a standard
//! "Descriptor State-Space" block, `E dx/dt = Ax + Bu`, is textually identical to this
//! convention — see `docs/architecture.md`). Plain `E = I` is the ordinary (non-descriptor)
//! state-space case.
//!
//! Matrices are plain row-major `Vec<Vec<f64>>` here rather than `general_mna::Matrix`: block
//! parameters (gains, pole/zero locations, PID coefficients) are ordinary known numbers at
//! model-build time, not symbolic netlist parameters, so there is no `Expression` layer to
//! carry — wiring a block's *evaluated* `(A, K, B)` into a circuit's global descriptor system
//! is `dae-runtime`'s job in a later milestone.

#[derive(Debug, Clone, PartialEq)]
pub struct StateSpace {
    /// `n x n` dynamics matrix.
    pub a: Vec<Vec<f64>>,
    /// `n x m` input matrix (`m` = number of inputs).
    pub b: Vec<Vec<f64>>,
    /// `p x n` output matrix (`p` = number of outputs).
    pub c: Vec<Vec<f64>>,
    /// `p x m` feedthrough matrix.
    pub d: Vec<Vec<f64>>,
    /// `n x n` descriptor matrix. `None` means the identity (ordinary state-space); an explicit
    /// non-identity `e` is the "Descriptor State-Space" case.
    pub e: Option<Vec<Vec<f64>>>,
    /// `e`'s elimination, recorded once by [`StateSpace::new`] and replayed against every
    /// right-hand side [`StateSpace::derivative`] solves (#173). `None` exactly when `e` is.
    e_elimination: Option<Elimination>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateSpaceError {
    /// The descriptor matrix `e` is singular — `E * dx/dt = A*x + B*u` has no unique `dx/dt`
    /// for a generic `(A, x, B, u)`, so [`StateSpace::derivative`] could never solve it.
    /// Checked once here, at construction, rather than on every single step's own
    /// [`StateSpace::derivative`] call (which stays infallible as a result) — the same
    /// validate-once-at-construction convention [`crate::Vco`]/[`crate::Pmsm`]/
    /// [`crate::Hysteresis`]/[`crate::Pid`] all use for their own invariants.
    NonInvertibleDescriptorMatrix,
}

impl StateSpace {
    /// Validates `e` (if given) is invertible, then returns the assembled system. Every
    /// [`StateSpace::derivative`] call downstream relies on this having already been checked —
    /// see [`StateSpaceError::NonInvertibleDescriptorMatrix`]'s own doc comment.
    pub fn new(
        a: Vec<Vec<f64>>,
        b: Vec<Vec<f64>>,
        c: Vec<Vec<f64>>,
        d: Vec<Vec<f64>>,
        e: Option<Vec<Vec<f64>>>,
    ) -> Result<Self, StateSpaceError> {
        // The invertibility check *is* the elimination `derivative` replays: one O(n^3) pass,
        // kept rather than thrown away (#173).
        let e_elimination = match &e {
            None => None,
            Some(e) => Some(
                Elimination::of(e).map_err(|_| StateSpaceError::NonInvertibleDescriptorMatrix)?,
            ),
        };
        Ok(StateSpace {
            a,
            b,
            c,
            d,
            e,
            e_elimination,
        })
    }

    pub fn states(&self) -> usize {
        self.a.len()
    }

    pub fn inputs(&self) -> usize {
        self.b.first().map_or(0, |row| row.len())
    }

    pub fn outputs(&self) -> usize {
        self.c.len()
    }

    /// `y = C*x + D*u`.
    pub fn output(&self, x: &[f64], u: &[f64]) -> Vec<f64> {
        (0..self.outputs())
            .map(|row| {
                let cx: f64 = (0..self.states())
                    .map(|col| self.c[row][col] * x[col])
                    .sum();
                let du: f64 = (0..self.inputs())
                    .map(|col| self.d[row][col] * u[col])
                    .sum();
                cx + du
            })
            .collect()
    }

    /// `dx/dt` at the given `(x, u)`, solving `E * dx/dt = A*x + B*u` for `dx/dt` when a
    /// non-identity descriptor matrix `e` is present.
    ///
    /// The solve replays the Gauss-Jordan elimination [`StateSpace::new`] recorded, so it costs
    /// $O(n^2)$ rather than $O(n^3)$, and its result is bit-identical to eliminating `E` afresh
    /// (#173). `e` is a public field: if it has been changed since construction, the recorded
    /// elimination is for another matrix, so it is checked and `E` is eliminated afresh.
    pub fn derivative(&self, x: &[f64], u: &[f64]) -> Vec<f64> {
        let rhs: Vec<f64> = (0..self.states())
            .map(|row| {
                let ax: f64 = (0..self.states())
                    .map(|col| self.a[row][col] * x[col])
                    .sum();
                let bu: f64 = (0..self.inputs())
                    .map(|col| self.b[row][col] * u[col])
                    .sum();
                ax + bu
            })
            .collect();
        match (&self.e, &self.e_elimination) {
            (None, _) => rhs,
            // Unreachable as a panic: `new` recorded this elimination, so `E` was found
            // invertible by the very pass being replayed, and replaying it cannot fail.
            (Some(e), Some(elimination)) if elimination.is_of(e) => elimination.solve(rhs),
            // `e` was edited after construction (it is a public field): eliminate the matrix
            // it holds now. The `expect` is the caller's: an edit that made `E` singular broke
            // the invariant `new` checks, and there is no `dx/dt` to return.
            (Some(e), _) => {
                dense_solve(e, &rhs).expect("StateSpace::e was made singular after construction")
            }
        }
    }

    /// Advances one RK4 step of size `dt`, holding `u` constant over the step (zero-order
    /// hold — matches how a discrete-timestep circuit/controller simulation would drive this
    /// block in `dae-runtime`'s eventual timestep loop). Returns the new state; call
    /// [`StateSpace::output`] separately for `y` at the new state.
    pub fn rk4_step(&self, x: &[f64], u: &[f64], dt: f64) -> Vec<f64> {
        let add = |a: &[f64], b: &[f64], scale: f64| -> Vec<f64> {
            a.iter().zip(b).map(|(ai, bi)| ai + scale * bi).collect()
        };
        let k1 = self.derivative(x, u);
        let k2 = self.derivative(&add(x, &k1, dt / 2.0), u);
        let k3 = self.derivative(&add(x, &k2, dt / 2.0), u);
        let k4 = self.derivative(&add(x, &k3, dt), u);
        (0..x.len())
            .map(|i| x[i] + (dt / 6.0) * (k1[i] + 2.0 * k2[i] + 2.0 * k3[i] + k4[i]))
            .collect()
    }

    /// One step of a genuinely **discrete-time** system: `x[i+1] = A*x[i] + B*u[i]`, plain
    /// linear recursion, no RK4, no `dt`, no numerical integration at all — the discrete-domain
    /// counterpart to [`Self::rk4_step`]. `A`/`B` here are already discrete-domain matrices,
    /// given directly by the caller (this method does no continuous-to-discrete conversion of
    /// its own) — see `book/dev-guide/src/discrete-time-blocks.md`. `dae-runtime` calls this
    /// once per declared sample period instead of once per circuit step, the same zero-order-
    /// hold accumulator `cscript`/`pyblock` already use. Ignores `self.e` entirely — a
    /// descriptor matrix has no meaning for a plain discrete recursion (there is no `dx/dt` to
    /// solve `E` against here).
    pub fn discrete_step(&self, x: &[f64], u: &[f64]) -> Vec<f64> {
        (0..self.states())
            .map(|row| {
                let ax: f64 = (0..self.states())
                    .map(|col| self.a[row][col] * x[col])
                    .sum();
                let bu: f64 = (0..self.inputs())
                    .map(|col| self.b[row][col] * u[col])
                    .sum();
                ax + bu
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SingularMatrix;

/// A Gauss-Jordan elimination of one matrix, recorded so it can be applied to any right-hand
/// side without redoing it (#173).
///
/// # Why a recording, and why it is bit-identical
///
/// In Gauss-Jordan on `[E | b]` every choice and every multiplier comes from `E`'s columns: the
/// pivot row, the pivot, and each row's `factor` are read before the right-hand side is touched,
/// and the right-hand side never feeds back into them. So the operations applied to `b` -- one
/// swap, one division and one `b[row] -= factor * b[pivot]` per row per column -- are a fixed
/// list, and replaying that list performs the same floating-point operations in the same order
/// as eliminating `[E | b]` from scratch. That is what lets a stored elimination replace a
/// fresh one with no change in any result, where an LU factorisation would move the last bits
/// (GOTCHA-003 in general-mna).
///
/// # Why this crate keeps its own elimination
///
/// `dae-runtime`'s solver now factors through `general_mna::factor` (an LU), whose last bits
/// differ from this Gauss-Jordan. Switching would move every descriptor block's committed
/// output for no gain at this size, so the two are kept apart on purpose.
#[derive(Debug, Clone, PartialEq)]
struct Elimination {
    /// The matrix this was recorded from, to tell whether `StateSpace::e` still is that matrix.
    of: Vec<Vec<f64>>,
    /// Per pivot column: the row swapped into place, the pivot, and each row's multiplier.
    steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq)]
struct Step {
    pivot_row: usize,
    pivot: f64,
    /// Indexed by row; the pivot row's own entry is unused.
    factors: Vec<f64>,
}

impl Elimination {
    /// Eliminates `a` once, refusing a non-finite or (to $10^{-12}$) zero pivot.
    fn of(a: &[Vec<f64>]) -> Result<Elimination, SingularMatrix> {
        let n = a.len();
        let mut m: Vec<Vec<f64>> = a.to_vec();
        let mut steps = Vec::with_capacity(n);
        for pivot_col in 0..n {
            // A non-finite candidate is refused before the search, not ranked by it. `total_cmp`
            // orders `NaN` above infinity, so a `max_by` over magnitudes *chooses* a `NaN` when
            // one is present, and the magnitude test below cannot catch it: every comparison
            // against `NaN` is false. That is GOTCHA-007's mechanism, and an `E` with a `NaN` in
            // it was accepted as invertible by exactly this route.
            if (pivot_col..n).any(|row| !m[row][pivot_col].is_finite()) {
                return Err(SingularMatrix);
            }
            let pivot_row = (pivot_col..n)
                .max_by(|&l, &r| m[l][pivot_col].abs().total_cmp(&m[r][pivot_col].abs()))
                .expect("range is nonempty");
            if m[pivot_row][pivot_col].abs() <= 1e-12 {
                return Err(SingularMatrix);
            }
            m.swap(pivot_row, pivot_col);
            let pivot = m[pivot_col][pivot_col];
            for v in m[pivot_col].iter_mut().skip(pivot_col) {
                *v /= pivot;
            }
            let mut factors = vec![0.0; n];
            for row in 0..n {
                if row == pivot_col {
                    continue;
                }
                let factor = m[row][pivot_col];
                factors[row] = factor;
                if factor == 0.0 {
                    continue;
                }
                // Indexed deliberately, against `clippy::needless_range_loop`: this reads one row
                // while writing another, and `m[row][col] -= factor * m[pivot_col][col]` is the
                // textbook spelling of a Gauss-Jordan row operation.
                #[allow(clippy::needless_range_loop)]
                for col in pivot_col..n {
                    m[row][col] -= factor * m[pivot_col][col];
                }
            }
            steps.push(Step {
                pivot_row,
                pivot,
                factors,
            });
        }
        Ok(Elimination {
            of: a.to_vec(),
            steps,
        })
    }

    fn is_of(&self, a: &[Vec<f64>]) -> bool {
        self.of == a
    }

    /// The recorded operations applied to `b`: the solution of `of * x = b`.
    fn solve(&self, mut b: Vec<f64>) -> Vec<f64> {
        for (pivot_col, step) in self.steps.iter().enumerate() {
            b.swap(step.pivot_row, pivot_col);
            b[pivot_col] /= step.pivot;
            let pivot_value = b[pivot_col];
            for (row, &factor) in step.factors.iter().enumerate() {
                if row == pivot_col || factor == 0.0 {
                    continue;
                }
                b[row] -= factor * pivot_value;
            }
        }
        b
    }
}

/// `a * x = b` by Gauss-Jordan with partial pivoting: [`Elimination::of`] then
/// [`Elimination::solve`], so there is one elimination in this crate, not two.
fn dense_solve(a: &[Vec<f64>], b: &[f64]) -> Result<Vec<f64>, SingularMatrix> {
    Ok(Elimination::of(a)?.solve(b.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The augmented Gauss-Jordan this crate ran before #173, verbatim, as the reference the
    /// recorded elimination must reproduce to the last bit.
    #[allow(clippy::needless_range_loop)]
    fn reference_dense_solve(a: &[Vec<f64>], b: &[f64]) -> Result<Vec<f64>, SingularMatrix> {
        let n = a.len();
        let mut augmented: Vec<Vec<f64>> = a
            .iter()
            .zip(b)
            .map(|(row, &rhs)| {
                let mut r = row.clone();
                r.push(rhs);
                r
            })
            .collect();

        for pivot_col in 0..n {
            // A non-finite candidate is refused before the search, not ranked by it. `total_cmp`
            // orders `NaN` above infinity, so a `max_by` over magnitudes *chooses* a `NaN` when one
            // is present, and the magnitude test below cannot catch it: every comparison against
            // `NaN` is false. That is GOTCHA-007's mechanism, and an `E` with a `NaN` in it was
            // accepted as invertible by exactly this route. Only the matrix columns are checked:
            // the right-hand side never chooses a pivot, and `derivative` relies on a finite,
            // invertible `E` solving whatever `x` it is handed.
            if (pivot_col..n).any(|row| !augmented[row][pivot_col].is_finite()) {
                return Err(SingularMatrix);
            }
            let pivot_row = (pivot_col..n)
                .max_by(|&l, &r| {
                    augmented[l][pivot_col]
                        .abs()
                        .total_cmp(&augmented[r][pivot_col].abs())
                })
                .expect("range is nonempty");
            if augmented[pivot_row][pivot_col].abs() <= 1e-12 {
                return Err(SingularMatrix);
            }
            augmented.swap(pivot_row, pivot_col);
            let pivot = augmented[pivot_col][pivot_col];
            // `skip(pivot_col)` is exactly `pivot_col..=n`: each augmented row is the matrix row
            // plus the RHS, so it holds `n + 1` entries.
            for v in augmented[pivot_col].iter_mut().skip(pivot_col) {
                *v /= pivot;
            }
            for row in 0..n {
                if row == pivot_col {
                    continue;
                }
                let factor = augmented[row][pivot_col];
                if factor == 0.0 {
                    continue;
                }
                // Indexed deliberately, against `clippy::needless_range_loop`: this reads one row
                // while writing another, so an iterator over `augmented` would need the rows split
                // apart or the pivot row copied. `augmented[row][col] -= factor *
                // augmented[pivot_col][col]` is the textbook spelling of a Gauss-Jordan row
                // operation, and in numerical code matching the reference form is worth more than
                // satisfying a style lint. Every index is in `pivot_col..=n`, inside both rows.
                #[allow(clippy::needless_range_loop)]
                for col in pivot_col..=n {
                    augmented[row][col] -= factor * augmented[pivot_col][col];
                }
            }
        }
        Ok((0..n).map(|row| augmented[row][n]).collect())
    }

    /// A deterministic, badly scaled `n x n` matrix and right-hand side, with every pivot
    /// decision non-trivial (rows swap) and some exact zeros (skipped factors).
    fn case(n: usize, seed: u64) -> (Vec<Vec<f64>>, Vec<f64>) {
        let mut state = seed;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        };
        let a = (0..n)
            .map(|r| {
                (0..n)
                    .map(|c| {
                        let v = next();
                        if (r + 2 * c) % 5 == 0 {
                            0.0
                        } else {
                            v * 10f64.powi(((r * 7 + c * 3) % 9) as i32 - 4)
                        }
                    })
                    .collect()
            })
            .collect();
        let b = (0..n).map(|_| next() * 1e3).collect();
        (a, b)
    }

    /// #173: a replayed elimination is the fresh one, bit for bit, on every right-hand side.
    #[test]
    fn the_recorded_elimination_reproduces_a_fresh_one_bit_for_bit() {
        let mut compared = 0;
        for n in 1..=9 {
            for seed in 0..40 {
                let (a, b) = case(n, seed * 31 + n as u64);
                let Ok(expected) = reference_dense_solve(&a, &b) else {
                    assert!(Elimination::of(&a).is_err(), "n={n} seed={seed}");
                    continue;
                };
                let elimination = Elimination::of(&a).expect("the reference accepted it");
                let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
                assert_eq!(
                    bits(&elimination.solve(b.clone())),
                    bits(&expected),
                    "n={n}"
                );
                // A second right-hand side against the same recording.
                let b2: Vec<f64> = b.iter().map(|x| x * -0.37 + 1.0).collect();
                let expected2 = reference_dense_solve(&a, &b2).unwrap();
                assert_eq!(bits(&elimination.solve(b2)), bits(&expected2), "n={n}");
                compared += 1;
            }
        }
        assert!(compared > 300, "{compared}");
    }

    /// `rk4_step` through a descriptor block gives the same bits as the pre-#173 arithmetic.
    #[test]
    fn rk4_with_a_descriptor_matrix_is_unchanged_to_the_bit() {
        let (e, _) = case(4, 7);
        let (a, _) = case(4, 11);
        let ss = StateSpace::new(
            a.clone(),
            vec![vec![1.0]; 4],
            vec![vec![1.0, 0.0, 0.0, 0.0]],
            vec![vec![0.0]],
            Some(e.clone()),
        )
        .unwrap();
        let derivative = |x: &[f64], u: f64| -> Vec<f64> {
            let rhs: Vec<f64> = (0..4)
                .map(|r| (0..4).map(|c| a[r][c] * x[c]).sum::<f64>() + u)
                .collect();
            reference_dense_solve(&e, &rhs).unwrap()
        };
        let mut x = vec![0.1, -0.2, 0.3, 0.0];
        for step in 0..50 {
            let (dt, u) = (1e-3, (step as f64).sin());
            let add = |p: &[f64], q: &[f64], s: f64| -> Vec<f64> {
                p.iter().zip(q).map(|(pi, qi)| pi + s * qi).collect()
            };
            let k1 = derivative(&x, u);
            let k2 = derivative(&add(&x, &k1, dt / 2.0), u);
            let k3 = derivative(&add(&x, &k2, dt / 2.0), u);
            let k4 = derivative(&add(&x, &k3, dt), u);
            let expected: Vec<f64> = (0..4)
                .map(|i| x[i] + (dt / 6.0) * (k1[i] + 2.0 * k2[i] + 2.0 * k3[i] + k4[i]))
                .collect();
            let got = ss.rk4_step(&x, &[u], dt);
            assert_eq!(
                got.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "step {step}"
            );
            x = got;
        }
    }

    /// `e` is a public field: editing it after construction must not be served the recorded
    /// elimination of the old matrix.
    #[test]
    fn an_edited_descriptor_matrix_is_eliminated_afresh() {
        let mut ss = StateSpace::new(
            vec![vec![1.0, 0.0], vec![0.0, 1.0]],
            vec![vec![0.0]; 2],
            vec![vec![1.0, 0.0]],
            vec![vec![0.0]],
            Some(vec![vec![1.0, 0.0], vec![0.0, 1.0]]),
        )
        .unwrap();
        assert_eq!(ss.derivative(&[1.0, 1.0], &[0.0]), vec![1.0, 1.0]);
        ss.e = Some(vec![vec![2.0, 0.0], vec![0.0, 4.0]]);
        assert_eq!(ss.derivative(&[1.0, 1.0], &[0.0]), vec![0.5, 0.25]);
    }

    /// GOTCHA-007's mechanism in this crate's own elimination: before #199 the `NaN` was chosen
    /// as the pivot, passed the magnitude test, and `E` was accepted as invertible.
    #[test]
    fn a_descriptor_matrix_with_a_non_finite_entry_is_refused() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let e = vec![vec![1.0, 0.0], vec![0.0, bad]];
            assert_eq!(
                StateSpace::new(
                    vec![vec![0.0; 2]; 2],
                    vec![vec![1.0]; 2],
                    vec![vec![1.0, 0.0]],
                    vec![vec![0.0]],
                    Some(e),
                )
                .err(),
                Some(StateSpaceError::NonInvertibleDescriptorMatrix),
                "E with {bad} on its diagonal"
            );
        }
    }

    #[test]
    fn a_non_finite_pivot_is_never_chosen() {
        // The NaN is the largest by `total_cmp` and sits below a finite, usable pivot.
        let a = vec![vec![1.0, 2.0], vec![f64::NAN, 1.0]];
        assert_eq!(dense_solve(&a, &[1.0, 1.0]), Err(SingularMatrix));
        // A non-finite right-hand side is not a pivot candidate, and still solves.
        let x = dense_solve(&[vec![2.0]], &[f64::NAN]).expect("E is finite and invertible");
        assert!(x[0].is_nan());
    }

    #[test]
    fn e_none_is_always_valid() {
        let ss = StateSpace::new(
            vec![vec![-1.0]],
            vec![vec![1.0]],
            vec![vec![1.0]],
            vec![vec![0.0]],
            None,
        );
        assert!(ss.is_ok());
    }

    #[test]
    fn a_singular_descriptor_matrix_is_rejected_not_a_panic() {
        // A 2x2 all-zero e: E*dx/dt = A*x+B*u has no unique dx/dt for a generic RHS.
        let e = Some(vec![vec![0.0, 0.0], vec![0.0, 0.0]]);
        let ss = StateSpace::new(
            vec![vec![-1.0, 0.0], vec![0.0, -1.0]],
            vec![vec![1.0], vec![1.0]],
            vec![vec![1.0, 0.0]],
            vec![vec![0.0]],
            e,
        );
        assert_eq!(ss, Err(StateSpaceError::NonInvertibleDescriptorMatrix));
    }

    #[test]
    fn an_invertible_descriptor_matrix_is_accepted() {
        let e = Some(vec![vec![2.0, 0.0], vec![0.0, 3.0]]);
        let ss = StateSpace::new(
            vec![vec![-1.0, 0.0], vec![0.0, -1.0]],
            vec![vec![1.0], vec![1.0]],
            vec![vec![1.0, 0.0]],
            vec![vec![0.0]],
            e,
        );
        assert!(ss.is_ok());
    }

    #[test]
    fn discrete_step_is_a_plain_linear_recursion_no_dt_involved() {
        // x[i+1] = 0.5*x[i] + 2*u[i] -- a first-order decaying discrete system, hand-computed
        // for a few steps starting from x=1, u=1 held constant.
        let ss = StateSpace::new(
            vec![vec![0.5]],
            vec![vec![2.0]],
            vec![vec![1.0]],
            vec![vec![0.0]],
            None,
        )
        .unwrap();
        let mut x = vec![1.0];
        x = ss.discrete_step(&x, &[1.0]);
        assert_eq!(x, vec![0.5 * 1.0 + 2.0 * 1.0]); // 2.5
        x = ss.discrete_step(&x, &[1.0]);
        assert_eq!(x, vec![0.5 * 2.5 + 2.0 * 1.0]); // 3.25
                                                    // output y = C*x + D*u = x here (C=[1], D=[0]).
        assert_eq!(ss.output(&x, &[1.0]), vec![3.25]);
    }
}

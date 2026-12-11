//! The dense linear solve used to fold a generic circuit's linear part into an LCP, and the
//! caches that keep its work across steps.
//!
//! The elimination itself lives in `general-mna` (`factor`: an LU with partial pivoting whose
//! factorisation a caller can keep). This module is the circuit-facing side of it: `factor_once`
//! for the one-shot case, and `SystemCaches` for the things a transient run would otherwise
//! re-derive on every step.
//!
//! It is still hand-rolled rather than `faer`, and `docs/architecture.md` holds the condition for
//! changing that — *once* the circuit-facing crates need it, not as a standing commitment. The
//! measurement there is the reason it has not come due: the factorisation is 0.4% of a run at
//! MNA order 48. A dependency bought to speed up four tenths of one percent would be a
//! dependency bought for nothing.

use general_mna::Matrix;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SingularMatrix {
    pub pivot_column: usize,
}

/// A pivot search met a `NaN` or infinite entry, so the matrix was refused rather than factored.
///
/// Not a [`SingularMatrix`]: nothing here says a node is undetermined. The matrix holds an
/// entry that is not a number at all, almost always an infinite admittance -- a closed ideal
/// switch stamped as $1/R_{on}$ at $R_{on} = 0$ (GOTCHA-007). Before `general-mna` refused it
/// (general-mna#110), a `NaN` candidate *won* the pivot search, passed the tolerance test, and
/// the elimination completed with every unknown `NaN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonFiniteEntry {
    /// The column whose pivot search met the entry: the index of the unknown it belongs to.
    pub column: usize,
    /// The row of the working matrix, after any earlier row swaps, the entry sat in.
    pub row: usize,
}

/// Why the fold's matrix could not be factored: the two ways `general-mna` refuses one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactorFailure {
    Singular(SingularMatrix),
    NonFinite(NonFiniteEntry),
}

/// Solves `a * x = b` for `x`. `a` must be square.
/// The pivot magnitude below which a column is treated as having no pivot.
///
/// Shared with [`factor_once`] so the two paths agree about which systems are singular: a
/// matrix that one refuses and the other accepts would make a run's outcome depend on how many
/// right-hand sides it happened to have.
pub const PIVOT_TOLERANCE: f64 = 1e-12;

/// Factors `a` once, for a caller with more than one right-hand side.
///
/// `dense_solve` eliminates per right-hand side and keeps nothing, which is the wrong shape for
/// `fold_and_solve`: it holds one matrix and `d + 1` columns. This returns the factorisation, so
/// the elimination happens once and each column costs two triangular sweeps.
///
/// The match below has no wildcard on purpose: a new way for `general-mna` to refuse a matrix
/// is a compile error here until someone decides what it means to a user (#220).
pub fn factor_once(a: &Matrix<f64>) -> Result<general_mna::Factored, FactorFailure> {
    #[cfg(test)]
    factorisations::add();
    general_mna::factor(a, PIVOT_TOLERANCE).map_err(failure)
}

/// general-mna's refusal, in this crate's terms.
fn failure(e: general_mna::FactorError) -> FactorFailure {
    match e {
        general_mna::FactorError::Singular { column } => FactorFailure::Singular(SingularMatrix {
            pivot_column: column,
        }),
        general_mna::FactorError::NonFinite { column, row } => {
            FactorFailure::NonFinite(NonFiniteEntry { column, row })
        }
        // `fold_and_solve` builds `a_eff` square by construction, so this cannot arise there;
        // reported as column 0 rather than panicking, because a target that grows a new caller
        // should get an error it can handle rather than an abort.
        general_mna::FactorError::NotSquare { .. } => {
            FactorFailure::Singular(SingularMatrix { pivot_column: 0 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solves_a_hand_checkable_system() {
        // [2 1; 1 3] x = [5; 10]  =>  x = [1, 3] (2*1+1*3=5, 1*1+3*3=10).
        let a = Matrix::from_vec(2, 2, vec![2.0, 1.0, 1.0, 3.0]).unwrap();
        let x = factor_once(&a).unwrap().solve(&[5.0, 10.0]).unwrap();
        assert!((x[0] - 1.0).abs() < 1e-9);
        assert!((x[1] - 3.0).abs() < 1e-9);
    }

    #[test]
    fn reports_singular_matrix() {
        let a = Matrix::from_vec(2, 2, vec![1.0, 1.0, 2.0, 2.0]).unwrap();
        assert!(matches!(
            factor_once(&a),
            Err(FactorFailure::Singular(SingularMatrix { .. }))
        ));
    }

    #[test]
    fn an_infinite_entry_is_refused_as_non_finite_not_as_singular() {
        // The series half of GOTCHA-007 in two unknowns: an infinite conductance in the first
        // column. A magnitude search would choose it, and dividing by it makes every multiplier
        // exactly zero; `general-mna` now refuses it instead (general-mna#110), and the refusal
        // must reach the caller as its own kind, not as a singular matrix.
        let a = Matrix::from_vec(2, 2, vec![f64::INFINITY, 1.0, 1.0, 3.0]).unwrap();
        assert_eq!(
            factor_once(&a).err(),
            Some(FactorFailure::NonFinite(NonFiniteEntry {
                column: 0,
                row: 0
            }))
        );
    }

    #[test]
    fn a_nan_entry_is_refused_as_non_finite() {
        let a = Matrix::from_vec(2, 2, vec![2.0, 1.0, 1.0, f64::NAN]).unwrap();
        assert!(matches!(
            factor_once(&a),
            Err(FactorFailure::NonFinite(NonFiniteEntry { column: 1, .. }))
        ));
    }

    fn m3(values: &[f64]) -> Matrix<f64> {
        Matrix::from_vec(3, 3, values.to_vec()).unwrap()
    }

    #[test]
    fn the_same_matrix_is_factored_once_and_then_reused() {
        // The claim of the cache, and the only way to see it from outside: a second call with
        // an equal matrix must not add an entry. Without this, "it is reused" is an assertion
        // about code nobody checked.
        let a = m3(&[0.0, 2.0, 1.0, 4.0, 1.0, -1.0, 2.0, -3.0, 5.0]);
        let mut cache = FactorCache::default();
        assert!(cache.is_empty());

        let first = cache.factor(&a).unwrap().solve(&[1.0, 2.0, 3.0]).unwrap();
        assert_eq!(cache.len(), 1);

        // Equal by value, not the same allocation -- which is what a fresh `a_eff` is each step.
        let rebuilt = m3(&[0.0, 2.0, 1.0, 4.0, 1.0, -1.0, 2.0, -3.0, 5.0]);
        let again = cache
            .factor(&rebuilt)
            .unwrap()
            .solve(&[1.0, 2.0, 3.0])
            .unwrap();
        assert_eq!(cache.len(), 1, "an equal matrix was factored a second time");
        assert_eq!(
            first, again,
            "the reused factorisation gave a different answer"
        );
    }

    #[test]
    fn two_schemes_at_one_step_both_stay_cached() {
        // The adaptive controller solves backward Euler and trapezoidal at the same `dt`, and
        // those are different matrices (`a + k/dt` against `a/2 + k/dt`). A single slot would
        // miss on every call; this is why the cache holds two.
        let be = m3(&[4.0, 1.0, 0.0, 1.0, 3.0, 1.0, 0.0, 1.0, 2.0]);
        let trap = m3(&[2.0, 0.5, 0.0, 0.5, 1.5, 0.5, 0.0, 0.5, 1.0]);
        let mut cache = FactorCache::default();
        for _ in 0..5 {
            cache.factor(&be).unwrap();
            cache.factor(&trap).unwrap();
        }
        assert_eq!(cache.len(), 2, "alternating schemes should both stay held");
    }

    #[test]
    fn a_changed_matrix_is_not_answered_from_the_cache() {
        // The failure the content key exists to prevent: a gate moves, the matrix changes, and
        // a cache keyed on anything else would answer for the circuit that is no longer drawn.
        let before = m3(&[4.0, 1.0, 0.0, 1.0, 3.0, 1.0, 0.0, 1.0, 2.0]);
        let after = m3(&[4.0, 1.0, 0.0, 1.0, 3.0, 1.0, 0.0, 1.0, 9.0]);
        let b = [1.0, 0.0, 0.0];
        let mut cache = FactorCache::default();
        let x_before = cache.factor(&before).unwrap().solve(&b).unwrap();
        let x_after = cache.factor(&after).unwrap().solve(&b).unwrap();
        assert_ne!(
            x_before, x_after,
            "the changed matrix was answered from the stale entry"
        );
        // And each is right for its own system, checked by substitution.
        for (a, x) in [(&before, &x_before), (&after, &x_after)] {
            for row in 0..3 {
                let residual: f64 = (0..3).map(|col| a[(row, col)] * x[col]).sum::<f64>() - b[row];
                assert!(residual.abs() < 1e-9, "row {row} residual {residual}");
            }
        }
    }

    #[test]
    fn one_factorisation_answers_every_column_of_a_fold() {
        // The shape `fold_and_solve` has: one matrix, several right-hand sides. Each answer is
        // checked by substitution rather than against a number typed here, so the test says
        // "this solves the system" rather than "this matches what I expected it to print".
        let a =
            Matrix::from_vec(3, 3, vec![0.0, 2.0, 1.0, 4.0, 1.0, -1.0, 2.0, -3.0, 5.0]).unwrap();
        let factored = factor_once(&a).unwrap();
        for b in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [3.5, -2.0, 11.25]] {
            let x = factored.solve(&b).unwrap();
            for row in 0..3 {
                let residual: f64 = (0..3).map(|col| a[(row, col)] * x[col]).sum::<f64>() - b[row];
                assert!(
                    residual.abs() < 1e-9,
                    "row {row} of {b:?} residual {residual}"
                );
            }
        }
    }
}

/// Factorisations held across steps, with the matrix each came from.
///
/// `fold_and_solve` rebuilds `a_eff` on every step and, until this existed, factored it on every
/// step too. It is the *same matrix* on most of them: the conductances are built from component
/// values and the timestep, the diode conductances are pinned at their canonical `g_off`, and
/// everything that varies with time lands in the right-hand side. Between two gate edges, at a
/// fixed `dt`, nothing in it moves.
///
/// # Why the key is the matrix itself
///
/// The obvious cache is keyed on `(dt, scheme, gate states)`. That is an argument about which
/// symbols reach `A` today, not a guarantee — `base_values` also carries transient-source values
/// and the whole block-output map, and they stay out of `A` only because a source stamps into the
/// right-hand side. A key that is wrong produces no error: it returns a factorisation of a
/// different circuit, and the run reports plausible numbers for a system nobody asked for.
///
/// So the key *is* the matrix. Building `a_eff` is `O(n²)` and happens anyway; comparing it to a
/// cached one is another `O(n²)`; factoring is `O(n³)`. Paying the comparison to skip the
/// elimination is the trade, and it cannot be invalidated by a future change to what feeds the
/// build — a different matrix simply misses.
///
/// # Why more than one entry
///
/// The adaptive controller solves backward Euler *and* trapezoidal at the same `dt` to estimate
/// the local error, and those build genuinely different matrices (`a + k/dt` against
/// `a/2 + k/dt`). A single slot would miss on every call and pay the comparison for nothing.
#[derive(Default)]
pub struct FactorCache {
    entries: Vec<(Matrix<f64>, general_mna::Factored)>,
}

impl FactorCache {
    /// Enough for the two schemes the adaptive path alternates between.
    const CAPACITY: usize = 2;

    /// The factorisation of `a`, reusing a held one when `a` is the matrix it came from.
    pub fn factor(&mut self, a: &Matrix<f64>) -> Result<&general_mna::Factored, FactorFailure> {
        if let Some(hit) = self.entries.iter().position(|(held, _)| held == a) {
            // Most-recently-used last, so the eviction below drops the colder of the two.
            let entry = self.entries.remove(hit);
            self.entries.push(entry);
            return Ok(&self.entries.last().expect("just pushed").1);
        }
        let factored = factor_once(a)?;
        if self.entries.len() == Self::CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push((a.clone(), factored));
        Ok(&self.entries.last().expect("just pushed").1)
    }

    /// How many factorisations are held.
    ///
    /// Test-only, and `#[cfg(test)]` rather than `#[allow(dead_code)]` so it says so: reuse is
    /// invisible from the outside otherwise -- the answers are identical either way -- and this
    /// is the only handle a test has on whether the elimination was skipped.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is held yet. Test-only, as above.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// How many factorisations this thread has computed, dense and sparse, for a test that a
/// factorisation is computed once per matrix and dropped with its system (#198).
#[cfg(test)]
pub(crate) mod factorisations {
    use std::cell::Cell;
    thread_local!(static COUNT: Cell<usize> = const { Cell::new(0) });
    pub(crate) fn add() {
        COUNT.with(|c| c.set(c.get() + 1));
    }
    pub(crate) fn take() -> usize {
        COUNT.with(|c| c.replace(0))
    }
}

/// The sparse counterpart of [`FactorCache`] (general-mna#83): factorisations of the step
/// matrix on a system of [`general_mna::SPARSE_CROSSOVER_ORDER`] unknowns or more, keyed on the
/// matrix's values.
///
/// The key is the value array alone because every matrix this sees is on one pattern: the
/// caches are rebuilt with the system, and the pattern is a function of the system. The values
/// are what [`FactorCache`] compares too, without the `n^2 - nnz` zeros around them.
#[derive(Default)]
pub struct SparseFactorCache {
    entries: Vec<(Vec<f64>, general_mna::StepFactor)>,
}

impl SparseFactorCache {
    /// The factorisation of `a`, reusing a held one when `a` holds the values it came from.
    pub fn factor(
        &mut self,
        a: &general_mna::SparseMatrix,
    ) -> Result<&general_mna::StepFactor, FactorFailure> {
        if let Some(hit) = self
            .entries
            .iter()
            .position(|(held, _)| held.as_slice() == a.values())
        {
            let entry = self.entries.remove(hit);
            self.entries.push(entry);
            return Ok(&self.entries.last().expect("just pushed").1);
        }
        #[cfg(test)]
        factorisations::add();
        let factored = general_mna::factor_step(a, PIVOT_TOLERANCE).map_err(failure)?;
        if self.entries.len() == FactorCache::CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push((a.values().to_vec(), factored));
        Ok(&self.entries.last().expect("just pushed").1)
    }
}

/// What the sparse fold keeps for one system: see [`SystemCaches::sparse`].
#[derive(Default)]
pub struct SparseCaches {
    /// Where `A` and `K` stamp, built on the first sparse fold against this system.
    pub pattern: Option<std::sync::Arc<general_mna::SparsePattern>>,
    /// Factorisations of the step matrix on that pattern.
    pub factors: SparseFactorCache,
    /// Keeps this system on the dense fold whatever its order: set by a `probe_phases` build
    /// under `GSIM_PROBE_FORCE_DENSE`, so one binary can time both folds on one deck, and by
    /// the test that holds the two folds to one answer. Never set otherwise.
    pub force_dense: bool,
}

/// The caches that live exactly as long as one built `MnaSystem`.
///
/// Every field holds work derived from one built system — its symbolic matrices, its unknown
/// order or its input order — and every one of them must be dropped when that system is
/// rebuilt, which is why they travel together rather than as one parameter each.
///
/// # Why rebuilding the system must reset this
///
/// `build_with_ideal_switches` produces a *different* system for different gate states: a closed
/// switch stamps its on-conductance, an open one stamps the diode symbol that stands in for it.
/// So `A`'s entries, and the set of symbols they read, both change at a gate edge.
///
/// [`general_mna::EvaluationCache`] validates against the symbols it was told to watch. Given a
/// system whose `A` now reads a symbol outside that list, it would compare the old symbols, find
/// them unchanged — component values do not move — and hand back the **previous** system's
/// conductances. The run would then report plausible numbers for the circuit as it was before
/// the switch moved. Nothing would error.
///
/// [`FactorCache`] is content-keyed and cannot go stale that way, but after a gate edge its
/// entries are factorisations of a matrix that no longer arises, so there is nothing to keep.
///
/// [`crate::topology::DeviceTable`] is positions *into* `system.unknowns` and `system.inputs`,
/// and an index that is merely stale still indexes: it would read some other unknown's voltage
/// as a device's own terminal and report numbers for a device nobody drew. Rather than trust
/// this struct's own rule, it validates against the orders it was derived from and rebuilds on
/// a mismatch — which is what keeps [`crate::simulate_closed_loop_run`], the one caller that holds
/// its caches across a rebuilt system, correct rather than lucky.
pub struct SystemCaches {
    /// Factorisations of `a_eff`, keyed on the matrix itself. Below
    /// [`general_mna::SPARSE_CROSSOVER_ORDER`] unknowns.
    pub factors: FactorCache,
    /// From [`general_mna::SPARSE_CROSSOVER_ORDER`] unknowns on: the step matrix's pattern,
    /// built once for this system, and its factorisations (general-mna#83).
    pub sparse: SparseCaches,
    /// Each piecewise-linear device's input column and terminal unknowns — the integers the
    /// fold used to re-derive from strings on every step. Built on the first fold against this
    /// system; see [`crate::topology::DeviceTable`] for why it is lazy and why it belongs here
    /// rather than beside the step's own state.
    pub devices: crate::topology::DeviceTable,
    /// The evaluated `A` and `K`, validated against the symbols they read.
    pub evaluations: general_mna::EvaluationCache,
    /// The `z` of the previous step's complementarity solution, offered to the next step as an
    /// active set to try before pivoting for a new one.
    ///
    /// Belongs here rather than beside the step's other history because it is sized by the
    /// device count and meaningless against a different system: a gate edge rebuilds the
    /// system, and is also exactly when the active set genuinely changes, so starting the next
    /// step cold there costs nothing and keeps this from outliving what it describes.
    pub previous_z: Option<Vec<f64>>,
    /// The trapezoidal step's source vector at `t - dt`, written in place by
    /// `evaluate_u_cached_into` so that it is allocated once rather than per step (#223).
    ///
    /// The step's own evaluated system is no longer held here: since general-mna#117 the fold
    /// borrows it from `evaluations` instead of having it copied into a buffer of its own.
    pub u_prev: Vec<f64>,
}

impl SystemCaches {
    /// Caches for `system`, holding nothing yet.
    ///
    /// Call this again — do not keep the old value — whenever the system is rebuilt.
    pub fn for_system(system: &general_mna::MnaSystem) -> Self {
        Self {
            factors: FactorCache::default(),
            sparse: SparseCaches {
                #[cfg(feature = "probe_phases")]
                force_dense: crate::probe::force_dense(),
                ..SparseCaches::default()
            },
            devices: crate::topology::DeviceTable::default(),
            evaluations: general_mna::EvaluationCache::new(system),
            previous_z: None,
            u_prev: Vec::new(),
        }
    }
}

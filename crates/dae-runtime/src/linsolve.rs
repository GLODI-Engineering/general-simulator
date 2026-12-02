//! A small dense linear solve (Gauss-Jordan, partial pivoting), used to fold a generic
//! circuit's linear part into an LCP. Deliberately hand-rolled rather than pulling in `faer`
//! yet: at this milestone every circuit is small and dense, and a solver this size is easy to
//! read and trust outright. `docs/architecture.md` already commits to `faer` for the
//! sparse/dense numeric layer once circuit size or sparsity actually make it worth the
//! dependency — revisit then, not before.

use general_mna::Matrix;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SingularMatrix {
    pub pivot_column: usize,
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
pub fn factor_once(a: &Matrix<f64>) -> Result<general_mna::Factored, SingularMatrix> {
    general_mna::factor(a, PIVOT_TOLERANCE).map_err(|e| match e {
        general_mna::FactorError::Singular { column } => SingularMatrix {
            pivot_column: column,
        },
        // `fold_and_solve` builds `a_eff` square by construction, so this cannot arise there;
        // reported as column 0 rather than panicking, because a target that grows a new caller
        // should get an error it can handle rather than an abort.
        general_mna::FactorError::NotSquare { .. } => SingularMatrix { pivot_column: 0 },
    })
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
        assert!(factor_once(&a).is_err());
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

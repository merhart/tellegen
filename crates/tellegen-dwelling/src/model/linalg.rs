//! Dense linear algebra for the small matrices of a dwelling model: products,
//! an LU solve and the matrix exponential.
//!
//! OCHRE calls NumPy and SciPy for these. The matrices here have at most a
//! few dozen rows, so plain loops serve and the crate needs no linear algebra
//! dependency.

use std::cmp::Ordering;
use std::ops::{Index, IndexMut};

use crate::error::DwellingError;

/// True only for a number above zero; false for zero, a negative number and
/// NaN, so a check written with it fails on NaN instead of passing it.
pub(crate) fn is_positive(value: f64) -> bool {
    value.partial_cmp(&0.0) == Some(Ordering::Greater)
}

/// The sum of `values` in the order NumPy's `sum` adds them: eight running
/// sums over blocks of up to 128 values, halves above that. OCHRE's totals
/// are NumPy sums, and where a small difference of large totals matters, the
/// order of addition does.
pub(crate) fn pairwise_sum(values: &[f64]) -> f64 {
    let n = values.len();
    if n < 8 {
        return values.iter().fold(0.0, |sum, v| sum + v);
    }
    if n <= 128 {
        let mut r = [0.0; 8];
        r.copy_from_slice(&values[..8]);
        let blocks = n - n % 8;
        for chunk in values[8..blocks].chunks_exact(8) {
            for (sum, v) in r.iter_mut().zip(chunk) {
                *sum += v;
            }
        }
        let sum = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        return values[blocks..].iter().fold(sum, |sum, v| sum + v);
    }
    let half = n / 2;
    let half = half - half % 8;
    pairwise_sum(&values[..half]) + pairwise_sum(&values[half..])
}

/// A dense matrix in row-major order.
#[derive(Clone, Debug, PartialEq)]
pub struct Matrix {
    rows: usize,
    cols: usize,
    data: Vec<f64>,
}

impl Matrix {
    pub fn zeros(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            data: vec![0.0; rows * cols],
        }
    }

    pub fn identity(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m[(i, i)] = 1.0;
        }
        m
    }

    /// A matrix from its rows, which must have equal length.
    pub fn from_rows(rows: &[Vec<f64>]) -> Result<Self, DwellingError> {
        let cols = rows.first().map_or(0, Vec::len);
        if rows.iter().any(|row| row.len() != cols) {
            return Err(DwellingError::Numerical(
                "matrix rows differ in length".to_owned(),
            ));
        }
        Ok(Self {
            rows: rows.len(),
            cols,
            data: rows.iter().flatten().copied().collect(),
        })
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn row(&self, i: usize) -> &[f64] {
        &self.data[i * self.cols..(i + 1) * self.cols]
    }

    /// The matrix product `self * other`.
    pub fn mul(&self, other: &Matrix) -> Matrix {
        assert_eq!(self.cols, other.rows, "matrix shapes do not chain");
        let mut out = Matrix::zeros(self.rows, other.cols);
        if other.cols == 0 {
            return out;
        }
        // Row by row: a row of the product is the sum, in order, of the
        // rows of `other` scaled by the entries of the row of `self`.
        for (row, out_row) in self
            .data
            .chunks_exact(self.cols.max(1))
            .zip(out.data.chunks_exact_mut(other.cols))
        {
            for (a, other_row) in row.iter().zip(other.data.chunks_exact(other.cols)) {
                if *a == 0.0 {
                    continue;
                }
                for (sum, b) in out_row.iter_mut().zip(other_row) {
                    *sum += a * b;
                }
            }
        }
        out
    }

    /// The product `self * v`.
    pub fn mul_vec(&self, v: &[f64]) -> Vec<f64> {
        assert_eq!(self.cols, v.len(), "matrix and vector shapes do not chain");
        (0..self.rows)
            .map(|i| self.row(i).iter().zip(v).map(|(a, b)| a * b).sum())
            .collect()
    }

    pub fn scaled(&self, factor: f64) -> Matrix {
        Matrix {
            rows: self.rows,
            cols: self.cols,
            data: self.data.iter().map(|v| v * factor).collect(),
        }
    }

    /// `self + factor * other`.
    fn plus_scaled(&self, other: &Matrix, factor: f64) -> Matrix {
        assert_eq!((self.rows, self.cols), (other.rows, other.cols));
        Matrix {
            rows: self.rows,
            cols: self.cols,
            data: self
                .data
                .iter()
                .zip(&other.data)
                .map(|(a, b)| a + factor * b)
                .collect(),
        }
    }

    /// The largest absolute column sum.
    pub fn norm1(&self) -> f64 {
        (0..self.cols)
            .map(|j| (0..self.rows).map(|i| self[(i, j)].abs()).sum())
            .fold(0.0, f64::max)
    }

    /// The columns `from..to`.
    pub fn columns(&self, from: usize, to: usize) -> Matrix {
        let mut out = Matrix::zeros(self.rows, to - from);
        for i in 0..self.rows {
            for j in from..to {
                out[(i, j - from)] = self[(i, j)];
            }
        }
        out
    }

    /// The inverse, or `None` when elimination meets a pivot of exactly
    /// zero, the condition under which SciPy's `inv` raises `LinAlgError`.
    pub fn inverse(&self) -> Option<Matrix> {
        Lu::new(self).map(|lu| lu.solve(&Matrix::identity(self.rows)))
    }
}

impl Index<(usize, usize)> for Matrix {
    type Output = f64;

    fn index(&self, (i, j): (usize, usize)) -> &f64 {
        &self.data[i * self.cols + j]
    }
}

impl IndexMut<(usize, usize)> for Matrix {
    fn index_mut(&mut self, (i, j): (usize, usize)) -> &mut f64 {
        &mut self.data[i * self.cols + j]
    }
}

/// An LU factorization with partial pivoting.
struct Lu {
    lu: Matrix,
    /// Row `i` of the factors is row `perm[i]` of the matrix.
    perm: Vec<usize>,
}

impl Lu {
    fn new(a: &Matrix) -> Option<Self> {
        assert_eq!(
            a.rows, a.cols,
            "only a square matrix has an LU factorization"
        );
        let n = a.rows;
        let mut lu = a.clone();
        let mut perm: Vec<usize> = (0..n).collect();
        for k in 0..n {
            let pivot = (k..n).fold(k, |best, i| {
                if lu[(i, k)].abs() > lu[(best, k)].abs() {
                    i
                } else {
                    best
                }
            });
            if !is_positive(lu[(pivot, k)].abs()) {
                return None;
            }
            if pivot != k {
                perm.swap(pivot, k);
                for j in 0..n {
                    let held = lu[(k, j)];
                    lu[(k, j)] = lu[(pivot, j)];
                    lu[(pivot, j)] = held;
                }
            }
            let (upper, lower) = lu.data.split_at_mut((k + 1) * n);
            let pivot_row = &upper[k * n..];
            for row in lower.chunks_exact_mut(n) {
                let factor = row[k] / pivot_row[k];
                row[k] = factor;
                if factor != 0.0 {
                    for (entry, pivot) in row[k + 1..].iter_mut().zip(&pivot_row[k + 1..]) {
                        *entry -= factor * pivot;
                    }
                }
            }
        }
        Some(Self { lu, perm })
    }

    /// The solution `X` of `A X = B`.
    fn solve(&self, b: &Matrix) -> Matrix {
        let n = self.lu.rows;
        assert_eq!(b.rows, n);
        let m = b.cols;
        let mut x = Matrix::zeros(n, m);
        if m == 0 {
            return x;
        }
        // All right-hand sides at once, row by row: every entry still takes
        // its terms in the order a single column would.
        for i in 0..n {
            let (above, rest) = x.data.split_at_mut(i * m);
            let row = &mut rest[..m];
            row.copy_from_slice(b.row(self.perm[i]));
            for (j, solved) in above.chunks_exact(m).enumerate() {
                let l = self.lu[(i, j)];
                for (value, x_j) in row.iter_mut().zip(solved) {
                    *value -= l * x_j;
                }
            }
        }
        for i in (0..n).rev() {
            let (head, below) = x.data.split_at_mut((i + 1) * m);
            let row = &mut head[i * m..];
            for (j, solved) in below.chunks_exact(m).enumerate() {
                let u = self.lu[(i, i + 1 + j)];
                for (value, x_j) in row.iter_mut().zip(solved) {
                    *value -= u * x_j;
                }
            }
            let pivot = self.lu[(i, i)];
            for value in row.iter_mut() {
                *value /= pivot;
            }
        }
        x
    }
}

/// Largest 1-norm for which the Padé approximant of each degree is accurate
/// to double precision (Higham 2005, table 2.3).
const THETA: [(usize, f64); 4] = [
    (3, 1.495_585_217_958_292e-2),
    (5, 2.539_398_330_063_23e-1),
    (7, 9.504_178_996_162_932e-1),
    (9, 2.097_847_961_257_068),
];
const THETA_13: f64 = 5.371_920_351_148_152;

const PADE_3: [f64; 4] = [120.0, 60.0, 12.0, 1.0];
const PADE_5: [f64; 6] = [30240.0, 15120.0, 3360.0, 420.0, 30.0, 1.0];
const PADE_7: [f64; 8] = [
    17_297_280.0,
    8_648_640.0,
    1_995_840.0,
    277_200.0,
    25_200.0,
    1512.0,
    56.0,
    1.0,
];
const PADE_9: [f64; 10] = [
    17_643_225_600.0,
    8_821_612_800.0,
    2_075_673_600.0,
    302_702_400.0,
    30_270_240.0,
    2_162_160.0,
    110_880.0,
    3960.0,
    90.0,
    1.0,
];
const PADE_13: [f64; 14] = [
    64_764_752_532_480_000.0,
    32_382_376_266_240_000.0,
    7_771_770_303_897_600.0,
    1_187_353_796_428_800.0,
    129_060_195_264_000.0,
    10_559_470_521_600.0,
    670_442_572_800.0,
    33_522_128_640.0,
    1_323_241_920.0,
    40_840_800.0,
    960_960.0,
    16_380.0,
    182.0,
    1.0,
];

/// The matrix exponential by scaling and squaring with a Padé approximant:
/// N. J. Higham, "The scaling and squaring method for the matrix exponential
/// revisited", SIAM J. Matrix Anal. Appl. 26(4), 2005, algorithm 2.3.
///
/// OCHRE calls `scipy.linalg.expm`, which implements the 2009 refinement of
/// the same method. Both are accurate to rounding, and the tests compare the
/// discrete matrices this gives with OCHRE's.
pub fn expm(a: &Matrix) -> Result<Matrix, DwellingError> {
    assert_eq!(a.rows, a.cols, "only a square matrix has an exponential");
    let n = a.rows;
    let norm = a.norm1();
    if !norm.is_finite() {
        return Err(DwellingError::Numerical(
            "the matrix exponential of a matrix with a non-finite entry".to_owned(),
        ));
    }
    let identity = Matrix::identity(n);
    let a2 = a.mul(a);

    for (degree, theta) in THETA {
        if norm <= theta {
            let coefficients: &[f64] = match degree {
                3 => &PADE_3,
                5 => &PADE_5,
                7 => &PADE_7,
                _ => &PADE_9,
            };
            // U = A * sum(b[2k+1] A^2k), V = sum(b[2k] A^2k).
            let mut power = identity.clone();
            let mut odd = Matrix::zeros(n, n);
            let mut even = Matrix::zeros(n, n);
            for pair in coefficients.chunks(2) {
                even = even.plus_scaled(&power, pair[0]);
                odd = odd.plus_scaled(&power, pair[1]);
                power = power.mul(&a2);
            }
            return pade_quotient(&a.mul(&odd), &even);
        }
    }

    let squarings = if norm > THETA_13 {
        // The exponent of a finite ratio above 1 is a small whole number.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let s = (norm / THETA_13).log2().ceil() as u32;
        s
    } else {
        0
    };
    let scaled = a.scaled(0.5_f64.powi(i32::try_from(squarings).unwrap_or(i32::MAX)));
    let b = &PADE_13;
    let a2 = scaled.mul(&scaled);
    let a4 = a2.mul(&a2);
    let a6 = a4.mul(&a2);
    let combine =
        |c6: f64, c4: f64, c2: f64| a6.scaled(c6).plus_scaled(&a4, c4).plus_scaled(&a2, c2);
    let u_inner = a6
        .mul(&combine(b[13], b[11], b[9]))
        .plus_scaled(&combine(b[7], b[5], b[3]), 1.0)
        .plus_scaled(&identity, b[1]);
    let u = scaled.mul(&u_inner);
    let v = a6
        .mul(&combine(b[12], b[10], b[8]))
        .plus_scaled(&combine(b[6], b[4], b[2]), 1.0)
        .plus_scaled(&identity, b[0]);
    let mut result = pade_quotient(&u, &v)?;
    for _ in 0..squarings {
        result = result.mul(&result);
    }
    Ok(result)
}

/// `(V - U)^-1 (V + U)`.
fn pade_quotient(u: &Matrix, v: &Matrix) -> Result<Matrix, DwellingError> {
    let lu = Lu::new(&v.plus_scaled(u, -1.0)).ok_or_else(|| {
        DwellingError::Numerical(
            "the Padé denominator of a matrix exponential is singular".to_owned(),
        )
    })?;
    Ok(lu.solve(&v.plus_scaled(u, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &Matrix, b: &Matrix, tolerance: f64) {
        assert_eq!((a.rows, a.cols), (b.rows, b.cols));
        for (x, y) in a.data.iter().zip(&b.data) {
            assert!((x - y).abs() <= tolerance * y.abs().max(1.0), "{x} vs {y}");
        }
    }

    #[test]
    fn pairwise_sum_adds_every_value_once() {
        for n in 0..300_u32 {
            let values: Vec<f64> = (1..=n).map(f64::from).collect();
            assert_eq!(
                pairwise_sum(&values),
                f64::from(n * (n + 1) / 2),
                "{n} values"
            );
        }
    }

    #[test]
    fn pairwise_sum_adds_in_numpy_order() {
        // Added one after another, each 1 is lost against 1e16.
        let mut values = vec![1.0; 9];
        values[0] = 1e16;
        assert_eq!(values.iter().sum::<f64>(), 1e16);
        assert_eq!(pairwise_sum(&values), 1.0000000000000008e16);
    }

    #[test]
    fn exponential_of_a_diagonal_matrix_is_elementwise() {
        for scale in [1e-3, 0.1, 0.5, 1.5, 4.0, 40.0, 900.0] {
            let mut a = Matrix::zeros(2, 2);
            a[(0, 0)] = -scale;
            a[(1, 1)] = -0.25 * scale;
            let mut expected = Matrix::zeros(2, 2);
            expected[(0, 0)] = (-scale).exp();
            expected[(1, 1)] = (-0.25 * scale).exp();
            close(&expm(&a).expect("finite"), &expected, 1e-14);
        }
    }

    #[test]
    fn exponential_of_a_rotation_generator_is_the_rotation() {
        for angle in [0.01_f64, 0.3, 1.0, 3.0, 25.0] {
            let a = Matrix::from_rows(&[vec![0.0, -angle], vec![angle, 0.0]]).expect("square");
            let expected = Matrix::from_rows(&[
                vec![angle.cos(), -angle.sin()],
                vec![angle.sin(), angle.cos()],
            ])
            .expect("square");
            close(&expm(&a).expect("finite"), &expected, 1e-13);
        }
    }

    #[test]
    fn inverse_times_matrix_is_identity_and_a_zero_column_has_none() {
        let a = Matrix::from_rows(&[
            vec![2.0, -1.0, 0.0],
            vec![-1.0, 2.0, -1.0],
            vec![0.0, -1.0, 2.0],
        ])
        .expect("square");
        close(
            &a.inverse().expect("regular").mul(&a),
            &Matrix::identity(3),
            1e-15,
        );
        let singular = Matrix::from_rows(&[vec![1.0, 0.0], vec![3.0, 0.0]]).expect("square");
        assert!(singular.inverse().is_none());
    }
}

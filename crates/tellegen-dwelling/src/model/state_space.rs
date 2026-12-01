//! A discrete-time state-space model `x' = A x + B u`.
//!
//! Translated from `StateSpaceModel` of OCHRE 0.9.2
//! (`ochre/Models/StateSpaceModel.py`). Every state is an output, as in each
//! OCHRE model translated so far, so the `C` and `D` matrices are not carried.
//! Balanced-truncation model reduction is not translated.

use crate::error::DwellingError;
use crate::model::linalg::{expm, is_positive, Matrix};

/// `StateSpaceModel.to_discrete`: the matrices of `x' = A x + B u` over a
/// step of `step_s` seconds, from those of `dx/dt = A_c x + B_c u`.
///
/// With a regular `A_c`, `A = exp(A_c h)` and `B = A_c^-1 (A - I) B_c`. With a
/// singular one, as when a state only accumulates, both come from the
/// exponential of the block matrix `[[A_c, B_c], [0, 0]]`.
pub fn discretize(
    a_c: &Matrix,
    b_c: &Matrix,
    step_s: f64,
) -> Result<(Matrix, Matrix), DwellingError> {
    let n = a_c.rows();
    let m = b_c.cols();
    if a_c.cols() != n || b_c.rows() != n {
        return Err(DwellingError::Numerical(format!(
            "state matrix is {}x{} and input matrix {}x{m}",
            n,
            a_c.cols(),
            b_c.rows()
        )));
    }
    if !is_positive(step_s) {
        return Err(DwellingError::Numerical(format!("time step is {step_s} s")));
    }
    if let Some(inverse) = a_c.inverse() {
        let a = expm(&a_c.scaled(step_s))?;
        let mut growth = a.clone();
        for i in 0..n {
            growth[(i, i)] -= 1.0;
        }
        let b = inverse.mul(&growth).mul(b_c);
        return Ok((a, b));
    }
    let mut block = Matrix::zeros(n + m, n + m);
    for i in 0..n {
        for j in 0..n {
            block[(i, j)] = a_c[(i, j)] * step_s;
        }
        for j in 0..m {
            block[(i, n + j)] = b_c[(i, j)] * step_s;
        }
    }
    let exponential = expm(&block)?;
    let mut a = Matrix::zeros(n, n);
    let mut b = Matrix::zeros(n, m);
    for i in 0..n {
        for j in 0..n {
            a[(i, j)] = exponential[(i, j)];
        }
        for j in 0..m {
            b[(i, j)] = exponential[(i, n + j)];
        }
    }
    Ok((a, b))
}

/// A matrix column by column.
fn column_major(matrix: &Matrix) -> Vec<f64> {
    let (rows, cols) = (matrix.rows(), matrix.cols());
    let mut columns = Vec::with_capacity(rows * cols);
    for j in 0..cols {
        columns.extend((0..rows).map(|i| matrix[(i, j)]));
    }
    columns
}

/// `out = M v` for a matrix given column by column. Each entry is summed in
/// the order of the columns from -0.0, where a float sum in Rust starts, so
/// it equals the row times the vector summed in order.
fn accumulate(columns: &[f64], v: &[f64], out: &mut [f64]) {
    out.fill(-0.0);
    let n = out.len();
    if n == 0 {
        return;
    }
    // Four columns in one pass over the sums: each sum is read and written
    // once for the four, and still takes its terms one after another.
    let mut blocks = columns.chunks_exact(4 * n);
    let mut factors = v.chunks_exact(4);
    for (block, x) in blocks.by_ref().zip(factors.by_ref()) {
        let (first, rest) = block.split_at(n);
        let (second, rest) = rest.split_at(n);
        let (third, fourth) = rest.split_at(n);
        for ((((sum, a), b), c), d) in out.iter_mut().zip(first).zip(second).zip(third).zip(fourth)
        {
            *sum = (((*sum + a * x[0]) + b * x[1]) + c * x[2]) + d * x[3];
        }
    }
    for (column, x) in blocks.remainder().chunks_exact(n).zip(factors.remainder()) {
        for (sum, a) in out.iter_mut().zip(column) {
            *sum += a * x;
        }
    }
}

/// A state-space model with named states and inputs.
#[derive(Clone, Debug)]
pub struct StateSpaceModel {
    state_names: Vec<String>,
    input_names: Vec<String>,
    a_c: Matrix,
    b_c: Matrix,
    a: Matrix,
    b: Matrix,
    /// The discrete matrices again, column by column, for `advance`.
    a_columns: Vec<f64>,
    b_columns: Vec<f64>,
    /// What the states contribute to the next states, kept between steps
    /// to save the allocation.
    from_states: Vec<f64>,
    states: Vec<f64>,
    next_states: Vec<f64>,
    /// OCHRE's `inputs_init`: the inputs set for the time step, which keep
    /// their values until set again.
    inputs_init: Vec<f64>,
    /// The inputs the last `update_model` used.
    inputs: Vec<f64>,
}

impl StateSpaceModel {
    /// A model from continuous-time matrices. States and inputs start at zero.
    pub fn new(
        state_names: Vec<String>,
        input_names: Vec<String>,
        a_c: Matrix,
        b_c: Matrix,
        step_s: f64,
    ) -> Result<Self, DwellingError> {
        if a_c.rows() != state_names.len() || b_c.cols() != input_names.len() {
            return Err(DwellingError::Numerical(format!(
                "{} states and {} inputs for a {}x{} state matrix and a {}x{} input matrix",
                state_names.len(),
                input_names.len(),
                a_c.rows(),
                a_c.cols(),
                b_c.rows(),
                b_c.cols()
            )));
        }
        let (a, b) = discretize(&a_c, &b_c, step_s)?;
        let nx = state_names.len();
        let nu = input_names.len();
        Ok(Self {
            state_names,
            input_names,
            a_c,
            b_c,
            a_columns: column_major(&a),
            b_columns: column_major(&b),
            from_states: vec![0.0; nx],
            a,
            b,
            states: vec![0.0; nx],
            next_states: vec![0.0; nx],
            inputs_init: vec![0.0; nu],
            inputs: vec![0.0; nu],
        })
    }

    pub fn state_names(&self) -> &[String] {
        &self.state_names
    }

    pub fn input_names(&self) -> &[String] {
        &self.input_names
    }

    pub fn state_index(&self, name: &str) -> Option<usize> {
        self.state_names.iter().position(|n| n == name)
    }

    pub fn input_index(&self, name: &str) -> Option<usize> {
        self.input_names.iter().position(|n| n == name)
    }

    /// The continuous-time state matrix.
    pub fn a_continuous(&self) -> &Matrix {
        &self.a_c
    }

    /// The continuous-time input matrix.
    pub fn b_continuous(&self) -> &Matrix {
        &self.b_c
    }

    /// The discrete-time state matrix.
    pub fn a(&self) -> &Matrix {
        &self.a
    }

    /// The discrete-time input matrix.
    pub fn b(&self) -> &Matrix {
        &self.b
    }

    /// The states at the start of the time step in progress.
    pub fn states(&self) -> &[f64] {
        &self.states
    }

    /// Set the states, as OCHRE's models do when they initialize.
    pub fn set_states(&mut self, states: &[f64]) {
        assert_eq!(states.len(), self.states.len());
        self.states.copy_from_slice(states);
        self.next_states.copy_from_slice(states);
    }

    /// The states the last `update_model` computed for the end of the step.
    pub fn next_states(&self) -> &[f64] {
        &self.next_states
    }

    pub fn next_states_mut(&mut self) -> &mut [f64] {
        &mut self.next_states
    }

    /// The inputs set for the time step.
    pub fn inputs_init(&self) -> &[f64] {
        &self.inputs_init
    }

    /// Set the inputs for the time step: what `update_inputs` does from the
    /// schedule. An input not set keeps its value from the step before.
    pub fn inputs_init_mut(&mut self) -> &mut [f64] {
        &mut self.inputs_init
    }

    /// The inputs the last `update_model` used.
    pub fn inputs(&self) -> &[f64] {
        &self.inputs
    }

    /// `StateSpaceModel.update_model` with a dictionary control signal: start
    /// from the inputs set for the step, replace those listed by index, and
    /// compute the next states. The current states stay as they are, so it
    /// can run again with other inputs.
    pub fn update_model(&mut self, replaced: &[(usize, f64)]) {
        self.inputs.copy_from_slice(&self.inputs_init);
        for (index, value) in replaced {
            self.inputs[*index] = *value;
        }
        self.advance();
    }

    /// The states, and the inputs set for the step to change in place.
    pub(crate) fn states_and_inputs_init_mut(&mut self) -> (&[f64], &mut [f64]) {
        (&self.states, &mut self.inputs_init)
    }

    /// `StateSpaceModel.update_model` with the inputs set for the step plus
    /// `extra` as the control signal.
    pub(crate) fn update_model_plus(&mut self, extra: &[f64]) {
        assert_eq!(extra.len(), self.inputs.len());
        for ((input, init), extra) in self.inputs.iter_mut().zip(&self.inputs_init).zip(extra) {
            *input = init + extra;
        }
        self.advance();
    }

    /// `StateSpaceModel.update_model` with the inputs set for the step, and
    /// `extra` added to those from index `from` on, as the control signal.
    pub(crate) fn update_model_plus_from(&mut self, from: usize, extra: &[f64]) {
        assert_eq!(from + extra.len(), self.inputs.len());
        self.inputs.copy_from_slice(&self.inputs_init);
        for (input, extra) in self.inputs[from..].iter_mut().zip(extra) {
            *input += extra;
        }
        self.advance();
    }

    /// `StateSpaceModel.update_model` with a full input vector as the control
    /// signal.
    pub fn update_model_with(&mut self, inputs: &[f64]) {
        assert_eq!(inputs.len(), self.inputs.len());
        self.inputs.copy_from_slice(inputs);
        self.advance();
    }

    /// Set one entry of the discrete state matrix.
    pub(crate) fn set_a(&mut self, row: usize, col: usize, value: f64) {
        self.a[(row, col)] = value;
        self.a_columns[col * self.a.rows() + row] = value;
    }

    /// The next states, `A x + B u`. Each is the sum of its row's products
    /// in order, as a row times the vector gives it, but the work goes
    /// column by column: every row then has its own running sum, the sums
    /// do not wait for each other, and the result is the same to the bit.
    fn advance(&mut self) {
        accumulate(&self.a_columns, &self.states, &mut self.from_states);
        accumulate(&self.b_columns, &self.inputs, &mut self.next_states);
        for (next, from_states) in self.next_states.iter_mut().zip(&self.from_states) {
            *next += from_states;
        }
    }

    /// `StateSpaceModel.update_results`: the next states become the states.
    pub fn update_results(&mut self) {
        self.states.copy_from_slice(&self.next_states);
    }
}

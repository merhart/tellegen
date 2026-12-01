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

/// A state-space model with named states and inputs.
#[derive(Clone, Debug)]
pub struct StateSpaceModel {
    state_names: Vec<String>,
    input_names: Vec<String>,
    a_c: Matrix,
    b_c: Matrix,
    pub(crate) a: Matrix,
    pub(crate) b: Matrix,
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

    /// `StateSpaceModel.update_model` with a full input vector as the control
    /// signal.
    pub fn update_model_with(&mut self, inputs: &[f64]) {
        assert_eq!(inputs.len(), self.inputs.len());
        self.inputs.copy_from_slice(inputs);
        self.advance();
    }

    fn advance(&mut self) {
        let from_states = self.a.mul_vec(&self.states);
        let from_inputs = self.b.mul_vec(&self.inputs);
        for ((next, x), u) in self
            .next_states
            .iter_mut()
            .zip(from_states)
            .zip(from_inputs)
        {
            *next = x + u;
        }
    }

    /// `StateSpaceModel.update_results`: the next states become the states.
    pub fn update_results(&mut self) {
        self.states.copy_from_slice(&self.next_states);
    }
}

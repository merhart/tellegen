//! A thermal network of resistors and capacitors as a state-space model.
//!
//! Translated from `RCModel` and `transform_floating_node` of OCHRE 0.9.2
//! (`ochre/Models/RCModel.py`). Each node with a capacitance is a temperature
//! state `T_<node>`; each external node is a temperature input `T_<node>`;
//! each internal node takes a heat input `H_<node>`. OCHRE recommends K/W,
//! J/K, degrees C and W.
//!
//! The multiple-input solver (`setup_multi_input_solver`) is not translated;
//! it arrives with the envelope that uses it.

use crate::error::DwellingError;
use crate::model::linalg::{is_positive, Matrix};
use crate::model::state_space::StateSpaceModel;

/// Joules in a kilowatt-hour, as OCHRE divides: by 1000, then by 3600.
const KWH_PER_JOULE: f64 = 1.0 / 1000.0 / 3600.0;

/// The description of an RC network.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RcParameters {
    /// Capacitance of each internal node, in state order.
    pub capacitances: Vec<(String, f64)>,
    /// Resistance between two nodes; the order of the two does not matter. A
    /// node that is neither internal nor external floats and is removed with
    /// the star-mesh transform.
    pub resistances: Vec<(String, String, f64)>,
    /// Nodes whose temperature is an input, in input order.
    pub external_nodes: Vec<String>,
    /// Resistors, as (from, to), whose energy flow per time step becomes a
    /// state `H_<from>_<to>` in kWh.
    pub energy_flow_states: Vec<(String, String)>,
    /// Input names to leave out of the model.
    pub unused_inputs: Vec<String>,
}

type Resistors = Vec<((String, String), f64)>;

/// `RCModel.par`: resistors in parallel; zero when any is zero.
fn parallel(values: impl IntoIterator<Item = f64> + Clone) -> f64 {
    if values.clone().into_iter().any(|v| v == 0.0) {
        0.0
    } else {
        1.0 / values.into_iter().map(|v| 1.0 / v).sum::<f64>()
    }
}

fn position(resistors: &Resistors, a: &str, b: &str) -> Option<usize> {
    resistors
        .iter()
        .position(|((n1, n2), _)| n1 == a && n2 == b)
        .or_else(|| {
            resistors
                .iter()
                .position(|((n1, n2), _)| n1 == b && n2 == a)
        })
}

/// Put `value` in parallel with the resistor between `a` and `b`, or add it.
fn connect(resistors: &mut Resistors, a: &str, b: &str, value: f64) {
    match position(resistors, a, b) {
        Some(i) => resistors[i].1 = parallel([resistors[i].1, value]),
        None => resistors.push(((a.to_owned(), b.to_owned()), value)),
    }
}

/// `transform_floating_node`: remove a node without capacitance. With a zero
/// resistor the node merges into its neighbor; otherwise the star of
/// resistors around it becomes a mesh between its neighbors.
fn transform_floating_node(float: &str, all: &Resistors) -> Result<Resistors, DwellingError> {
    let mut adjacent: Vec<(String, f64)> = Vec::new();
    let mut remaining = Resistors::new();
    for ((n1, n2), value) in all {
        if n1 != float && n2 != float {
            remaining.push(((n1.clone(), n2.clone()), *value));
            continue;
        }
        for node in [n1, n2] {
            if node != float {
                match adjacent.iter_mut().find(|(n, _)| n == node) {
                    Some(entry) => entry.1 = *value,
                    None => adjacent.push((node.clone(), *value)),
                }
            }
        }
    }
    let zeros: Vec<&String> = adjacent
        .iter()
        .filter(|(_, r)| *r == 0.0)
        .map(|(n, _)| n)
        .collect();
    if let Some(merged) = zeros.first() {
        if zeros.len() != 1 {
            return Err(DwellingError::Numerical(format!(
                "floating node `{float}` has more than one zero resistor"
            )));
        }
        for (node, value) in &adjacent {
            if node != *merged {
                connect(&mut remaining, merged, node, *value);
            }
        }
    } else {
        let star = parallel(adjacent.iter().map(|(_, r)| *r));
        for (i, (node1, r1)) in adjacent.iter().enumerate() {
            for (node2, r2) in &adjacent[i + 1..] {
                connect(&mut remaining, node1, node2, r1 * r2 / star);
            }
        }
    }
    Ok(remaining)
}

/// An RC network as a discrete-time state-space model.
#[derive(Clone, Debug)]
pub struct RcModel {
    model: StateSpaceModel,
    capacitances: Vec<f64>,
    n_energy_flow_states: usize,
}

impl RcModel {
    /// Build the model for a time step of `step_s` seconds.
    pub fn new(parameters: &RcParameters, step_s: f64) -> Result<Self, DwellingError> {
        let internal: Vec<&str> = parameters
            .capacitances
            .iter()
            .map(|(n, _)| n.as_str())
            .collect();
        let external: Vec<&str> = parameters
            .external_nodes
            .iter()
            .map(String::as_str)
            .collect();
        let is_known = |node: &str| internal.contains(&node) || external.contains(&node);

        let mut resistors: Resistors = parameters
            .resistances
            .iter()
            .map(|(a, b, r)| ((a.clone(), b.clone()), *r))
            .collect();
        // OCHRE removes floating nodes in the order of a Python set, which
        // changes from run to run; here it is the order they first appear.
        let mut floating: Vec<String> = Vec::new();
        for ((a, b), _) in &resistors {
            for node in [a, b] {
                if !is_known(node) && !floating.contains(node) {
                    floating.push(node.clone());
                }
            }
        }
        for node in &floating {
            resistors = transform_floating_node(node, &resistors)?;
        }

        let bad: Vec<String> = parameters
            .capacitances
            .iter()
            .filter(|(_, c)| !is_positive(*c))
            .map(|(n, _)| format!("C_{n}"))
            .chain(
                resistors
                    .iter()
                    .filter(|(_, r)| !is_positive(*r))
                    .map(|((a, b), _)| format!("R_{a}_{b}")),
            )
            .collect();
        if !bad.is_empty() {
            return Err(DwellingError::Numerical(format!(
                "RC parameters must be positive: {}",
                bad.join(", ")
            )));
        }

        let n = internal.len();
        let m = external.len();
        let n_flow = parameters.energy_flow_states.len();
        let capacitance = |i: usize| parameters.capacitances[i].1;
        let index = |nodes: &[&str], node: &str| nodes.iter().position(|n| *n == node);

        // `create_rc_matrices`, with room for the energy flow states.
        let mut a_c = Matrix::zeros(n + n_flow, n + n_flow);
        let mut b_c = Matrix::zeros(n + n_flow, m + n);
        for i in 0..n {
            b_c[(i, m + i)] = 1.0 / capacitance(i);
        }
        for ((node1, node2), r) in &resistors {
            match (index(&internal, node1), index(&internal, node2)) {
                (Some(i1), Some(i2)) => {
                    a_c[(i1, i1)] -= 1.0 / capacitance(i1) / r;
                    a_c[(i2, i2)] -= 1.0 / capacitance(i2) / r;
                    a_c[(i1, i2)] += 1.0 / capacitance(i1) / r;
                    a_c[(i2, i1)] += 1.0 / capacitance(i2) / r;
                }
                (Some(i_int), None) | (None, Some(i_int)) => {
                    let outside = if index(&internal, node1).is_some() {
                        node2
                    } else {
                        node1
                    };
                    let i_ext =
                        index(&external, outside).expect("a known node that is not internal");
                    a_c[(i_int, i_int)] -= 1.0 / capacitance(i_int) / r;
                    b_c[(i_int, i_ext)] += 1.0 / capacitance(i_int) / r;
                }
                (None, None) => {
                    return Err(DwellingError::Numerical(format!(
                        "cannot place resistor R_{node1}_{node2}: neither node is internal"
                    )));
                }
            }
        }

        // `add_energy_flow_states`: x = energy through the resistor in kWh.
        for (offset, (from, to)) in parameters.energy_flow_states.iter().enumerate() {
            let row = n + offset;
            let unknown = || {
                DwellingError::Numerical(format!("no resistor for energy flow state H_{from}_{to}"))
            };
            let r = position(&resistors, from, to)
                .map(|i| resistors[i].1)
                .ok_or_else(unknown)?;
            if let Some(i1) = index(&internal, from) {
                a_c[(row, i1)] = 1.0 / r;
            } else {
                let i1 = index(&external, from).ok_or_else(unknown)?;
                b_c[(row, i1)] = 1.0 / r;
            }
            let i2 = index(&internal, to).ok_or_else(unknown)?;
            a_c[(row, i2)] = -1.0 / r;
            for j in 0..n + n_flow {
                a_c[(row, j)] *= KWH_PER_JOULE;
            }
            for j in 0..m + n {
                b_c[(row, j)] *= KWH_PER_JOULE;
            }
        }

        let mut state_names: Vec<String> = internal.iter().map(|n| format!("T_{n}")).collect();
        state_names.extend(
            parameters
                .energy_flow_states
                .iter()
                .map(|(from, to)| format!("H_{from}_{to}")),
        );
        let all_inputs = external
            .iter()
            .map(|n| format!("T_{n}"))
            .chain(internal.iter().map(|n| format!("H_{n}")));
        let mut input_names = Vec::new();
        let mut kept = Vec::new();
        for (j, name) in all_inputs.enumerate() {
            if !parameters.unused_inputs.contains(&name) {
                input_names.push(name);
                kept.push(j);
            }
        }
        let mut b_kept = Matrix::zeros(n + n_flow, kept.len());
        for i in 0..n + n_flow {
            for (j, source) in kept.iter().enumerate() {
                b_kept[(i, j)] = b_c[(i, *source)];
            }
        }

        let mut model = StateSpaceModel::new(state_names, input_names, a_c, b_kept, step_s)?;
        // An energy flow state holds the energy of one time step, not a
        // running sum, so the discrete model must not carry it over.
        for i in n..n + n_flow {
            if (model.a()[(i, i)] - 1.0).abs() > 1e-12 {
                return Err(DwellingError::Numerical(format!(
                    "energy flow state {i} carries {} of itself to the next step, not 1",
                    model.a()[(i, i)]
                )));
            }
            model.set_a(i, i, 0.0);
        }
        Ok(Self {
            model,
            capacitances: parameters.capacitances.iter().map(|(_, c)| *c).collect(),
            n_energy_flow_states: n_flow,
        })
    }

    /// `OneNodeRCModel`: one internal node `INT` behind one resistor to `EXT`.
    pub fn one_node(resistance: f64, capacitance: f64, step_s: f64) -> Result<Self, DwellingError> {
        Self::new(
            &RcParameters {
                capacitances: vec![("INT".to_owned(), capacitance)],
                resistances: vec![("INT".to_owned(), "EXT".to_owned(), resistance)],
                external_nodes: vec!["EXT".to_owned()],
                ..RcParameters::default()
            },
            step_s,
        )
    }

    pub fn state_space(&self) -> &StateSpaceModel {
        &self.model
    }

    pub fn state_space_mut(&mut self) -> &mut StateSpaceModel {
        &mut self.model
    }

    /// Capacitance of each internal node, in state order.
    pub fn capacitances(&self) -> &[f64] {
        &self.capacitances
    }

    pub fn n_energy_flow_states(&self) -> usize {
        self.n_energy_flow_states
    }

    /// `RCModel.solve_for_inputs` for a state: the size of an input change
    /// that brings state `state` to `desired` at the end of the step, when
    /// the change is spread over the inputs `inputs` in the proportions
    /// `ratios` (equal shares when `None`). The inputs set for the step stay
    /// as they are.
    pub fn solve_for_inputs(
        &self,
        state: usize,
        inputs: &[usize],
        desired: f64,
        ratios: Option<&[f64]>,
    ) -> f64 {
        let model = &self.model;
        #[allow(clippy::cast_precision_loss)]
        let equal_share = 1.0 / inputs.len() as f64;
        let factor: f64 = inputs
            .iter()
            .enumerate()
            .map(|(k, u)| model.b()[(state, *u)] * ratios.map_or(equal_share, |r| r[k]))
            .sum();
        let dot = |row: &[f64], v: &[f64]| row.iter().zip(v).map(|(a, b)| a * b).sum::<f64>();
        let from_states = dot(model.a().row(state), model.states());
        let from_inputs = dot(model.b().row(state), model.inputs_init());
        1.0 / factor * (desired - from_states - from_inputs)
    }

    /// `RCModel.solve_for_inputs` as OCHRE computes it for an output: the
    /// size of an input change that brings state `state` to `desired` at the
    /// end of the step, spread over the inputs `inputs` in the proportions
    /// `ratios`. It differs from [`RcModel::solve_for_inputs`] only in the
    /// order of its sums.
    pub fn solve_for_inputs_as_output(
        &self,
        state: usize,
        inputs: &[usize],
        desired: f64,
        ratios: &[f64],
    ) -> f64 {
        self.solve_for_shares_as_output(
            state,
            inputs.iter().copied().zip(ratios.iter().copied()),
            desired,
        )
    }

    /// The same for inputs given with their proportions, one pair each.
    pub fn solve_for_shares_as_output(
        &self,
        state: usize,
        shares: impl Iterator<Item = (usize, f64)>,
        desired: f64,
    ) -> f64 {
        let model = &self.model;
        let factor = shares.fold(0.0, |sum, (u, ratio)| sum + model.b()[(state, u)] * ratio);
        let dot = |row: &[f64], v: &[f64]| row.iter().zip(v).map(|(a, b)| a * b).sum::<f64>();
        let current = dot(model.a().row(state), model.states())
            + dot(model.b().row(state), model.inputs_init());
        1.0 / factor * (desired - current)
    }

    /// `RCModel.solve_for_input` for an output: one input.
    pub fn solve_for_input_as_output(&self, state: usize, input: usize, desired: f64) -> f64 {
        self.solve_for_inputs_as_output(state, &[input], desired, &[1.0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_resistors() {
        assert_eq!(parallel([2.0, 2.0]), 1.0);
        assert_eq!(parallel([2.0, 0.0]), 0.0);
    }

    #[test]
    fn a_star_of_equal_resistors_becomes_a_mesh_of_three_times_each() {
        let star: Resistors = ["A", "B", "C"]
            .iter()
            .map(|n| (((*n).to_owned(), "F".to_owned()), 1.0))
            .collect();
        let mesh = transform_floating_node("F", &star).expect("a mesh");
        assert_eq!(mesh.len(), 3);
        for (_, r) in mesh {
            assert!((r - 3.0).abs() < 1e-15);
        }
    }

    #[test]
    fn non_positive_parameters_are_refused() {
        let error = RcModel::one_node(0.0, 1.0, 60.0).expect_err("zero resistance");
        assert_eq!(error.code(), "numerical");
    }
}

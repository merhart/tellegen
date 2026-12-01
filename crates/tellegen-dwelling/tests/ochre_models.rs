//! The state-space and RC models compared with OCHRE's `RCModel`: the
//! continuous and discrete matrices, sixty time steps of each network and
//! `solve_for_inputs` at every step.

mod common;

use common::{numbers, parse, Deviation};
use serde_json::Value;
use tellegen_dwelling::model::{Matrix, RcModel, RcParameters};

/// Agreement required of the continuous matrices, which are sums of a few
/// quotients, relative to the largest entry.
const CONTINUOUS: f64 = 1e-14;
/// Agreement required of the discrete matrices, relative to the largest
/// entry; the largest difference in the reference networks is 7e-13. SciPy
/// and this crate compute the matrix exponential with different variants of
/// scaling and squaring, and `discrete_matrices_are_as_close_to_exact_as_ochres`
/// shows that OCHRE's own matrices are up to 3e-13 from exact.
const DISCRETE: f64 = 1e-11;
/// Distance from the exact discrete matrices that needs no comparison with
/// OCHRE's: a few rounding steps.
const EXACT: f64 = 1e-15;
/// Agreement required of the states along a run; the largest difference is
/// 2.4e-11, in the stiffest network at a one-hour step.
const TRAJECTORY: f64 = 1e-9;
/// Agreement required of a solved input. The solve divides a temperature
/// residual by an input gain of the order of the time step over a
/// capacitance, about 1e-6 K/W at a one-second step, so a difference of one
/// rounding step in the discrete matrices grows by that factor. The largest
/// difference is 2.6e-11.
const SOLVED: f64 = 1e-9;

fn text(value: &Value) -> String {
    value.as_str().expect("a string").to_owned()
}

fn index(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("an index")).expect("usize")
}

fn parameters(model: &Value) -> RcParameters {
    let list = |key: &str| model[key].as_array().expect("a list");
    RcParameters {
        capacitances: list("capacitances")
            .iter()
            .map(|c| (text(&c[0]), c[1].as_f64().expect("a capacitance")))
            .collect(),
        resistances: list("resistances")
            .iter()
            .map(|r| {
                (
                    text(&r[0]),
                    text(&r[1]),
                    r[2].as_f64().expect("a resistance"),
                )
            })
            .collect(),
        external_nodes: list("external_nodes").iter().map(text).collect(),
        energy_flow_states: list("energy_flow_states")
            .iter()
            .map(|p| (text(&p[0]), text(&p[1])))
            .collect(),
        unused_inputs: list("unused_inputs").iter().map(text).collect(),
    }
}

fn compare_matrix(actual: &Matrix, expected: &Value, deviation: &mut Deviation, what: &str) {
    let rows: Vec<Vec<f64>> = expected
        .as_array()
        .expect("rows")
        .iter()
        .map(numbers)
        .collect();
    assert_eq!(actual.rows(), rows.len(), "{what} rows");
    let scale = rows
        .iter()
        .flatten()
        .fold(0.0_f64, |max, v| max.max(v.abs()));
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(actual.cols(), row.len(), "{what} columns");
        for (j, value) in row.iter().enumerate() {
            deviation.check_scaled(actual[(i, j)], *value, scale, what, i * row.len() + j);
        }
    }
}

/// Largest distance of a matrix from the exact one, relative to the exact
/// matrix's largest entry.
fn error_against_exact(entry: impl Fn(usize, usize) -> f64, exact: &Value) -> f64 {
    let rows: Vec<Vec<f64>> = exact
        .as_array()
        .expect("rows")
        .iter()
        .map(numbers)
        .collect();
    let scale = rows
        .iter()
        .flatten()
        .fold(0.0_f64, |max, v| max.max(v.abs()));
    let mut error: f64 = 0.0;
    for (i, row) in rows.iter().enumerate() {
        for (j, value) in row.iter().enumerate() {
            error = error.max((entry(i, j) - value).abs() / scale);
        }
    }
    error
}

/// The discrete matrices measured against exact ones, computed at 60 digits
/// from OCHRE's continuous matrices. Where this crate and OCHRE differ, this
/// says how far each is from the truth: OCHRE's formula
/// `B = A_c^-1 (A - I) B_c` loses digits when `A` is close to the identity,
/// and both sides inherit that.
#[test]
fn discrete_matrices_are_as_close_to_exact_as_ochres() {
    let reference = parse(include_str!("data/ochre/rc_models.json"));
    for model in reference["models"].as_array().expect("models") {
        let name = model["name"].as_str().expect("name");
        let step_s = model["step_s"].as_f64().expect("step_s");
        let rc = RcModel::new(&parameters(model), step_s).expect("the network builds");
        let space = rc.state_space();
        for (key, here) in [("A", space.a()), ("B", space.b())] {
            let exact = &model[format!("{key}_exact").as_str()];
            let ochre_rows: Vec<Vec<f64>> = model[key]
                .as_array()
                .expect("rows")
                .iter()
                .map(numbers)
                .collect();
            let ours = error_against_exact(|i, j| here[(i, j)], exact);
            let ochres = error_against_exact(|i, j| ochre_rows[i][j], exact);
            println!("{name} {key}: {ours:e} here, {ochres:e} in OCHRE");
            assert!(
                ours <= EXACT.max(4.0 * ochres),
                "{name} {key}: {ours:e} from exact here, {ochres:e} in OCHRE"
            );
        }
    }
}

#[test]
fn rc_networks_match_ochre_in_matrices_steps_and_solved_inputs() {
    let reference = parse(include_str!("data/ochre/rc_models.json"));
    for model in reference["models"].as_array().expect("models") {
        let name = model["name"].as_str().expect("name");
        let step_s = model["step_s"].as_f64().expect("step_s");
        let mut rc = RcModel::new(&parameters(model), step_s).expect("the network builds");

        let names = |key: &str| -> Vec<String> {
            model[key]
                .as_array()
                .expect("names")
                .iter()
                .map(text)
                .collect()
        };
        assert_eq!(
            rc.state_space().state_names(),
            names("state_names"),
            "{name}"
        );
        assert_eq!(
            rc.state_space().input_names(),
            names("input_names"),
            "{name}"
        );

        let mut continuous = Deviation::within(CONTINUOUS);
        let mut discrete = Deviation::within(DISCRETE);
        let space = rc.state_space();
        compare_matrix(space.a_continuous(), &model["A_c"], &mut continuous, "A_c");
        compare_matrix(space.b_continuous(), &model["B_c"], &mut continuous, "B_c");
        compare_matrix(space.a(), &model["A"], &mut discrete, "A");
        compare_matrix(space.b(), &model["B"], &mut discrete, "B");

        let solve = &model["solve"];
        let solve_state = index(&solve["state"]);
        let solve_inputs: Vec<usize> = solve["inputs"]
            .as_array()
            .expect("inputs")
            .iter()
            .map(index)
            .collect();
        let solve_ratios = (!solve["ratios"].is_null()).then(|| numbers(&solve["ratios"]));
        let solved = solve["steps"].as_array().expect("steps");

        let mut trajectory = Deviation::within(TRAJECTORY);
        let mut solved_input = Deviation::within(SOLVED);
        rc.state_space_mut()
            .set_states(&numbers(&model["initial_states"]));
        let inputs = model["inputs"].as_array().expect("inputs");
        for (step, values) in inputs.iter().enumerate() {
            rc.state_space_mut()
                .inputs_init_mut()
                .copy_from_slice(&numbers(values));

            let desired = solved[step]["desired"].as_f64().expect("desired");
            let change =
                rc.solve_for_inputs(solve_state, &solve_inputs, desired, solve_ratios.as_deref());
            solved_input.check(
                change,
                solved[step]["input_change"].as_f64().expect("change"),
                "solved input",
                step,
            );

            let control = &model["control"][step];
            let space = rc.state_space_mut();
            if let Some(all) = control.get("all") {
                space.update_model_with(&numbers(all));
            } else {
                let replaced: Vec<(usize, f64)> = control
                    .get("replace")
                    .and_then(Value::as_array)
                    .map(|pairs| {
                        pairs
                            .iter()
                            .map(|p| (index(&p[0]), p[1].as_f64().expect("a value")))
                            .collect()
                    })
                    .unwrap_or_default();
                space.update_model(&replaced);
            }
            let expected = numbers(&model["next_states"][step]);
            for (i, value) in expected.iter().enumerate() {
                trajectory.check(space.next_states()[i], *value, "state", step);
            }
            space.update_results();
        }
        println!(
            "{name}: continuous {:e}, discrete {:e}, trajectory {:e}, solved input {:e}",
            continuous.max(),
            discrete.max(),
            trajectory.max(),
            solved_input.max()
        );
    }
}

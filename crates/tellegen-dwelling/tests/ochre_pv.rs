//! PV systems compared with OCHRE at every time step: active and reactive
//! power behind the inverter's rating, under curtailment, reactive power
//! control and each inverter priority. The power series is given to both.

mod common;

use common::{control, numbers, parse, strings, Deviation};
use serde_json::Value;
use tellegen_dwelling::{InverterPriority, ModelOptions, Pv, PvSpec, ScheduleTable, TimeGrid};

/// Agreement required of power and setpoints, relative to the larger of 1
/// and the reference.
const TOLERANCE: f64 = 1e-12;

fn spec(run: &Value) -> PvSpec {
    let mut spec = PvSpec::default();
    for (key, value) in run["arguments"].as_object().expect("arguments") {
        match key.as_str() {
            "capacity" => spec.capacity_kw = value.as_f64(),
            "inverter_capacity" => spec.inverter_capacity_kva = value.as_f64(),
            "inverter_min_pf" => spec.inverter_min_pf = value.as_f64(),
            "inverter_priority" => {
                spec.inverter_priority = match value.as_str().expect("a priority") {
                    "Watt" => InverterPriority::Watt,
                    "Var" => InverterPriority::Var,
                    "CPF" => InverterPriority::Cpf,
                    other => panic!("unknown priority {other}"),
                }
            }
            "PV Minimum On Time" => spec.min_on_s = value.as_u64().expect("minutes") * 60,
            "PV Minimum Off Time" => spec.min_off_s = value.as_u64().expect("minutes") * 60,
            other => panic!("unknown PV argument {other}"),
        }
    }
    spec
}

#[test]
fn pv_systems_match_ochre_at_every_step() {
    let reference = parse(include_str!("data/ochre/pv.json"));
    for run in reference["runs"].as_array().expect("runs") {
        let name = run["name"].as_str().expect("name");
        let out = &run["outputs"];
        let column = |key: &str| numbers(&out[key]);
        let electric = column("electric_kw");
        let reactive = column("reactive_kvar");
        let mode = strings(&out["mode"]);
        let time_in_mode = column("time_in_mode_s");
        let p_set_point = column("p_set_point");
        let q_set_point = column("q_set_point");
        let steps = electric.len();

        let time = TimeGrid::new(
            u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32"),
            steps,
        );
        let mut schedule = ScheduleTable::new();
        schedule.insert("PV (kW)", numbers(&run["power"]));
        let mut pv = Pv::new(&spec(run), &time, &schedule, &ModelOptions::default())
            .expect("the system builds");
        let mut deviation = Deviation::within(TOLERANCE);
        deviation.check(
            pv.capacity_kw(),
            run["capacity"].as_f64().expect("capacity"),
            "capacity",
            0,
        );
        deviation.check(
            pv.inverter_capacity_kva(),
            run["inverter_capacity"].as_f64().expect("rating"),
            "inverter rating",
            0,
        );
        let mut warnings = pv.take_warnings().len();
        assert_eq!(
            warnings as u64,
            run["warnings_when_built"].as_u64().expect("warnings"),
            "{name}: warnings when built"
        );

        let dead_grid: Vec<u64> = run["dead_grid_steps"]
            .as_array()
            .map(|steps| steps.iter().map(|s| s.as_u64().expect("a step")).collect())
            .unwrap_or_default();
        let controls = run["control"].as_array();
        for step in 0..steps {
            let signal = controls.and_then(|c| control(&c[step]));
            let voltage = if dead_grid.contains(&(step as u64)) {
                0.0
            } else {
                1.0
            };
            pv.update_inputs().expect("a schedule row");
            pv.update_model(voltage, signal.as_ref())
                .expect("the model runs");
            warnings += pv.take_warnings().len();

            let result = pv.result();
            deviation.check(result.electric_kw, electric[step], "active power", step);
            deviation.check(result.reactive_kvar, reactive[step], "reactive power", step);
            assert_eq!(result.mode, mode[step], "{name}: mode at step {step}");
            #[allow(clippy::cast_precision_loss)]
            let seconds = pv.time_in_mode_s() as f64;
            assert_eq!(
                seconds, time_in_mode[step],
                "{name}: time in mode at step {step}"
            );
            deviation.check(
                pv.p_setpoint_kw(),
                p_set_point[step],
                "active setpoint",
                step,
            );
            deviation.check(
                pv.q_setpoint_kvar(),
                q_set_point[step],
                "reactive setpoint",
                step,
            );
            assert!(result.storage.is_none());
        }
        assert_eq!(
            warnings as u64,
            run["warnings"].as_u64().expect("warnings"),
            "{name}"
        );
        println!(
            "{name} ({}): largest relative deviation {:e}",
            run["drive"].as_str().expect("drive"),
            deviation.max()
        );
    }
}

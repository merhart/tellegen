//! Event-based appliances compared with OCHRE at every time step. Both sides
//! read the runs from the same power schedule.

mod common;

use common::{control, numbers, parse, strings, zip_choice, Deviation};
use serde_json::Value;
use tellegen_dwelling::{
    EventLoad, EventLoadSpec, ModelOptions, ScheduleTable, TimeGrid, ZipModel,
};

/// Agreement required of power, relative to the larger of 1 and the
/// reference. A run's power is a mean, which pandas and this crate both sum
/// with compensation.
const TOLERANCE: f64 = 1e-13;

#[test]
fn event_based_appliances_match_ochre_at_every_step() {
    let reference = parse(include_str!("data/ochre/event_loads.json"));
    for run in reference["runs"].as_array().expect("runs") {
        let name = run["name"].as_str().expect("name");
        let equipment = run["equipment"].as_str().expect("equipment");
        let out = &run["outputs"];
        let column = |key: &str| numbers(&out[key]);
        let electric = column("electric_kw");
        let reactive = column("reactive_kvar");
        let gas = column("gas_therms_per_hour");
        let mode = strings(&out["mode"]);
        let time_in_mode = column("time_in_mode_s");
        let p_setpoint = column("p_setpoint");
        let steps = electric.len();

        // The reference passed the appliance its ZIP table row, as an OCHRE
        // dwelling does; the default choice here must find the same row.
        let row = (!run["zip"].is_null()).then(|| common::zip_model(&run["zip"]));
        assert_eq!(ZipModel::for_equipment(equipment), row, "{name}");
        let arguments = &run["arguments"];
        let minutes = |key: &str| arguments.get(key).and_then(Value::as_u64).unwrap_or(0) * 60;
        let spec = EventLoadSpec {
            zip: zip_choice(&run["zip"]),
            min_on_s: minutes("Other Minimum On Time"),
            min_off_s: minutes("Other Minimum Off Time"),
            ..EventLoadSpec::new(equipment)
        };
        let time = TimeGrid::new(
            u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32"),
            steps,
        );
        let mut schedule = ScheduleTable::new();
        for (key, values) in run["schedule"].as_object().expect("schedule") {
            schedule.insert(key.clone(), numbers(values));
        }
        let mut load = EventLoad::new(&spec, &time, &schedule, &ModelOptions::default())
            .expect("the appliance builds");

        let dead_grid: Vec<u64> = run["dead_grid_steps"]
            .as_array()
            .map(|steps| steps.iter().map(|s| s.as_u64().expect("a step")).collect())
            .unwrap_or_default();
        let mut deviation = Deviation::within(TOLERANCE);
        let mut warnings = 0;
        for step in 0..steps {
            let signal = control(&run["control"][step]);
            let voltage = if dead_grid.contains(&(step as u64)) {
                0.0
            } else {
                1.0
            };
            load.update_inputs().expect("a time step");
            load.update_model(voltage, signal.as_ref())
                .expect("the model runs");
            warnings += load.take_warnings().len();

            let result = load.result();
            deviation.check(result.electric_kw, electric[step], "electric power", step);
            deviation.check(result.reactive_kvar, reactive[step], "reactive power", step);
            deviation.check(result.gas_therms_per_hour, gas[step], "gas power", step);
            assert_eq!(result.mode, mode[step], "{name}: mode at step {step}");
            #[allow(clippy::cast_precision_loss)]
            let seconds = load.time_in_mode_s() as f64;
            assert_eq!(
                seconds, time_in_mode[step],
                "{name}: time in mode at step {step}"
            );
            assert_eq!(
                load.in_event(),
                out["in_event"][step].as_bool().expect("a flag"),
                "{name}: in a run at step {step}"
            );
            // The setpoint is the run's mean power, or what a signal set.
            let here = load
                .pending_event()
                .filter(|_| load.in_event())
                .map_or(0.0, |e| e.2);
            deviation.check(here, p_setpoint[step], "power setpoint", step);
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

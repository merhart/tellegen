//! Batteries compared with OCHRE at every time step: power, setpoint,
//! efficiency, state of charge, capacity, degradation states and
//! temperature, under schedules, self-consumption and external control.

mod common;

use common::{control, numbers, parse, strings, Deviation};
use serde_json::Value;
use tellegen_dwelling::{
    Battery, BatteryEfficiency, BatterySpec, ModelOptions, ScheduleTable, TimeGrid,
};

/// Agreement required of every compared quantity, relative to the larger of
/// 1 and the reference.
const TOLERANCE: f64 = 1e-10;

fn spec(run: &Value) -> BatterySpec {
    let arguments = run["arguments"].as_object().expect("arguments");
    let mut spec = BatterySpec::default();
    for (key, value) in arguments {
        let number = || value.as_f64().expect("a number");
        let flag = || value.as_bool().expect("a flag");
        let seconds = || value.as_u64().expect("minutes") * 60;
        match key.as_str() {
            "capacity_kwh" => spec.capacity_kwh = number(),
            "capacity" => spec.capacity_kw = number(),
            "soc_init" => spec.soc_init = number(),
            "import_limit" => spec.import_limit_kw = number(),
            "export_limit" => spec.export_limit_kw = number(),
            "discharge_pct" => spec.discharge_pct_per_day = number(),
            "efficiency" => spec.efficiency = number(),
            "efficiency_charge" => spec.efficiency_charge = number(),
            "self_consumption_mode" => spec.self_consumption_mode = flag(),
            "charge_solar_only" => spec.charge_solar_only = flag(),
            "enable_degradation" => spec.enable_degradation = flag(),
            "efficiency_type" => {
                assert_eq!(value, "constant");
                spec.efficiency_type = BatteryEfficiency::Constant;
            }
            // OCHRE enables the thermal model when the battery has a zone.
            "zone_name" => {}
            "Initial Battery Temperature (C)" => {
                assert!(arguments.contains_key("zone_name"));
                spec.thermal_model_initial_temperature_c = Some(number());
            }
            "Battery Minimum On Time" => spec.min_on_s = seconds(),
            "Battery Minimum Off Time" => spec.min_off_s = seconds(),
            other => panic!("unknown battery argument {other}"),
        }
    }
    spec
}

#[test]
fn batteries_match_ochre_at_every_step() {
    let reference = parse(include_str!("data/ochre/batteries.json"));
    for run in reference["runs"].as_array().expect("runs") {
        let name = run["name"].as_str().expect("name");
        let out = &run["outputs"];
        let column = |key: &str| numbers(&out[key]);
        let electric = column("electric_kw");
        let reactive = column("reactive_kvar");
        let mode = strings(&out["mode"]);
        let time_in_mode = column("time_in_mode_s");
        let setpoint = column("power_setpoint");
        let power_input = column("power_input");
        let efficiency = column("efficiency");
        let soc = column("soc");
        let capacity = column("capacity_kwh");
        let nominal = column("capacity_kwh_nominal");
        let sensible = column("sensible_gain");
        let steps = electric.len();

        let time = TimeGrid::new(
            u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32"),
            steps,
        );
        let mut schedule = ScheduleTable::new();
        if let Some(columns) = run["schedule"].as_object() {
            for (key, values) in columns {
                schedule.insert(key.clone(), numbers(values));
            }
        }
        let mut battery = Battery::new(&spec(run), &time, &schedule, &ModelOptions::default())
            .expect("the battery builds");

        let series = |key: &str| (!run[key].is_null()).then(|| numbers(&run[key]));
        let net_power = series("net_power");
        let pv_power = series("pv_power");
        let dead_grid: Vec<u64> = run["dead_grid_steps"]
            .as_array()
            .map(|steps| steps.iter().map(|s| s.as_u64().expect("a step")).collect())
            .unwrap_or_default();
        let controls = run["control"].as_array();
        let mut deviation = Deviation::within(TOLERANCE);
        let mut warnings = 0;
        for step in 0..steps {
            let signal = controls.and_then(|c| control(&c[step]));
            let voltage = if dead_grid.contains(&(step as u64)) {
                0.0
            } else {
                1.0
            };
            battery
                .update_inputs(
                    net_power.as_ref().map(|v| v[step]),
                    pv_power.as_ref().map(|v| v[step]),
                )
                .expect("a schedule row");
            battery
                .update_model(voltage, signal.as_ref())
                .expect("the model runs");
            // OCHRE writes the equivalent battery model before the state of
            // charge advances.
            common::check_storage(
                &mut deviation,
                &battery.equivalent_battery(),
                &out["ebm"][step],
                step,
            );
            battery.update_results();
            warnings += battery.take_warnings().len();

            let result = battery.result();
            deviation.check(result.electric_kw, electric[step], "electric power", step);
            deviation.check(result.reactive_kvar, reactive[step], "reactive power", step);
            assert_eq!(result.mode, mode[step], "{name}: mode at step {step}");
            #[allow(clippy::cast_precision_loss)]
            let seconds = battery.time_in_mode_s() as f64;
            assert_eq!(
                seconds, time_in_mode[step],
                "{name}: time in mode at step {step}"
            );
            deviation.check(
                battery.power_setpoint_kw(),
                setpoint[step],
                "setpoint",
                step,
            );
            deviation.check(
                battery.power_input_kw(),
                power_input[step],
                "power input",
                step,
            );
            deviation.check(battery.efficiency(), efficiency[step], "efficiency", step);
            deviation.check(battery.soc(), soc[step], "state of charge", step);
            deviation.check(battery.capacity_kwh(), capacity[step], "capacity", step);
            deviation.check(
                battery.capacity_nominal_kwh(),
                nominal[step],
                "nominal capacity",
                step,
            );
            deviation.check_scaled(
                battery.sensible_gain_w(),
                sensible[step],
                1000.0,
                "losses",
                step,
            );
            match (
                battery.degradation_states(),
                &out["degradation_states"][step],
            ) {
                (None, Value::Null) => {}
                (Some(here), states) => {
                    for (q, expected) in here.iter().zip(numbers(states)) {
                        deviation.check(*q, expected, "degradation state", step);
                    }
                }
                (None, states) => panic!("{name}: OCHRE has degradation states {states}"),
            }
            match (battery.temperature_c(), out["temperature"][step].as_f64()) {
                (None, None) => {}
                (Some(here), Some(expected)) => {
                    deviation.check(here, expected, "temperature", step)
                }
                other => panic!("{name}: thermal model mismatch {other:?}"),
            }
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

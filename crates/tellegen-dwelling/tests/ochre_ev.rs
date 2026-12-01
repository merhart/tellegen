//! Electric vehicles compared with OCHRE at every time step. The parking
//! events are given to both sides, so neither draws random numbers.

mod common;

use common::{control, numbers, parse, strings, Deviation};
use serde_json::Value;
use tellegen_dwelling::{
    ChargingLevel, ElectricVehicle, ElectricVehicleSpec, ModelOptions, ParkingEvent, TimeGrid,
    VehicleType, ZipChoice,
};

/// Agreement required of power, state of charge and unmet load, relative to
/// the larger of 1 and the reference.
const TOLERANCE: f64 = 1e-12;

fn spec(run: &Value) -> ElectricVehicleSpec {
    let arguments = run["arguments"].as_object().expect("arguments");
    let number = |key: &str| arguments.get(key).and_then(Value::as_f64);
    let minutes = |key: &str| arguments.get(key).and_then(Value::as_u64).unwrap_or(0) * 60;
    let known = [
        "vehicle_type",
        "charging_level",
        "capacity",
        "range",
        "max_power",
        "EV Minimum On Time",
        "EV Minimum Off Time",
    ];
    for key in arguments.keys() {
        assert!(
            known.contains(&key.as_str()),
            "unknown vehicle argument {key}"
        );
    }
    ElectricVehicleSpec {
        name: "EV".to_owned(),
        vehicle_type: match arguments["vehicle_type"].as_str().expect("type") {
            "BEV" => VehicleType::Bev,
            "PHEV" => VehicleType::Phev,
            other => panic!("unknown vehicle type {other}"),
        },
        // OCHRE takes the level with or without a space.
        charging_level: match arguments["charging_level"]
            .as_str()
            .expect("level")
            .replace(' ', "")
            .as_str()
        {
            "Level1" => ChargingLevel::Level1,
            "Level2" => ChargingLevel::Level2,
            other => panic!("unknown charging level {other}"),
        },
        capacity_kwh: number("capacity"),
        range_miles: number("range"),
        max_power_kw: number("max_power"),
        events: run["events"]
            .as_array()
            .expect("events")
            .iter()
            .map(|event| ParkingEvent {
                start_s: event[0].as_i64().expect("start"),
                end_s: event[1].as_i64().expect("end"),
                start_soc: event[2].as_f64().expect("soc"),
            })
            .collect(),
        zip: ZipChoice::Table,
        min_on_s: minutes("EV Minimum On Time"),
        min_off_s: minutes("EV Minimum Off Time"),
    }
}

#[test]
fn electric_vehicles_match_ochre_at_every_step() {
    let reference = parse(include_str!("data/ochre/electric_vehicles.json"));
    for run in reference["runs"].as_array().expect("runs") {
        let name = run["name"].as_str().expect("name");
        let out = &run["outputs"];
        let column = |key: &str| numbers(&out[key]);
        let electric = column("electric_kw");
        let reactive = column("reactive_kvar");
        let mode = strings(&out["mode"]);
        let time_in_mode = column("time_in_mode_s");
        let soc = column("soc");
        let unmet = column("unmet_load");
        let limit = column("max_power_ctrl");
        let losses = column("sensible_gain");
        let parked: Vec<bool> = out["parked"]
            .as_array()
            .expect("parked")
            .iter()
            .map(|p| p.as_bool().expect("a flag"))
            .collect();
        let steps = electric.len();

        let time = TimeGrid::new(
            u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32"),
            steps,
        );
        let mut vehicle = ElectricVehicle::new(&spec(run), &time, &ModelOptions::default())
            .expect("the vehicle builds");
        let mut deviation = Deviation::within(TOLERANCE);
        deviation.check(
            vehicle.capacity_kwh(),
            run["capacity"].as_f64().expect("capacity"),
            "capacity",
            0,
        );

        let dead_grid: Vec<u64> = run["dead_grid_steps"]
            .as_array()
            .map(|steps| steps.iter().map(|s| s.as_u64().expect("a step")).collect())
            .unwrap_or_default();
        let mut warnings = 0;
        for step in 0..steps {
            let signal = control(&run["control"][step]);
            let voltage = if dead_grid.contains(&(step as u64)) {
                0.0
            } else {
                1.0
            };
            vehicle.update_inputs().expect("a time step");
            vehicle
                .update_model(voltage, signal.as_ref())
                .expect("the model runs");
            // OCHRE writes the equivalent battery model before the state of
            // charge advances.
            common::check_storage(
                &mut deviation,
                &vehicle.equivalent_battery(),
                &out["ebm"][step],
                step,
            );
            vehicle.update_results();
            warnings += vehicle.take_warnings().len();

            let result = vehicle.result();
            deviation.check(result.electric_kw, electric[step], "electric power", step);
            deviation.check(result.reactive_kvar, reactive[step], "reactive power", step);
            assert_eq!(result.mode, mode[step], "{name}: mode at step {step}");
            #[allow(clippy::cast_precision_loss)]
            let seconds = vehicle.time_in_mode_s() as f64;
            assert_eq!(
                seconds, time_in_mode[step],
                "{name}: time in mode at step {step}"
            );
            assert_eq!(
                vehicle.parked(),
                parked[step],
                "{name}: parked at step {step}"
            );
            deviation.check(vehicle.soc(), soc[step], "state of charge", step);
            deviation.check(vehicle.unmet_load_kwh(), unmet[step], "unmet load", step);
            deviation.check(
                vehicle.charging_power_limit_kw(),
                limit[step],
                "power limit",
                step,
            );
            deviation.check(vehicle.losses_kw(), losses[step], "losses", step);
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

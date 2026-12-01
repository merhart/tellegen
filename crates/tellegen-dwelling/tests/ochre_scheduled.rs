//! Scheduled loads compared with OCHRE at every time step.
//!
//! The reference files are written by `validation/dwelling/make_reference.py`
//! from OCHRE runs; each names how OCHRE was driven.

mod common;

use common::{control, numbers, parse, strings, zip_choice, zip_model, Deviation};
use serde_json::Value;
use tellegen_dwelling::{
    EndUse, ModelOptions, ScheduleTable, ScheduledLoad, ScheduledLoadSpec, TimeGrid, ZipModel,
};

fn time(reference: &Value) -> TimeGrid {
    TimeGrid {
        step_s: u32::try_from(reference["time"]["step_s"].as_u64().expect("step_s")).expect("u32"),
        steps: usize::try_from(reference["time"]["steps"].as_u64().expect("steps")).expect("usize"),
        start_second_of_day: 0,
    }
}

fn schedule(reference: &Value) -> ScheduleTable {
    let mut table = ScheduleTable::new();
    for (name, values) in reference["schedule"].as_object().expect("schedule") {
        table.insert(name.clone(), numbers(values));
    }
    table
}

/// The load a reference run built, with the ZIP data that run passed.
fn load(reference: &Value) -> ScheduledLoad {
    let equipment = &reference["equipment"];
    let end_use = match equipment["class"].as_str().expect("class") {
        "ScheduledLoad" => EndUse::Other,
        "LightingLoad" => EndUse::Lighting,
        "ScheduledEV" => EndUse::Ev,
        other => panic!("unknown class {other}"),
    };
    let minutes = |key: &str| equipment.get(key).and_then(Value::as_u64).unwrap_or(0) * 60;
    let spec = ScheduledLoadSpec {
        zip: zip_choice(&equipment["zip"]),
        min_on_s: minutes("min_on_minutes"),
        min_off_s: minutes("min_off_minutes"),
        ..ScheduledLoadSpec::new(equipment["name"].as_str().expect("name"), end_use)
    };
    ScheduledLoad::new(
        &spec,
        &time(reference),
        &schedule(reference),
        &ModelOptions::default(),
    )
    .expect("the load builds")
}

/// Step `load` as the reference run stepped OCHRE and compare every output.
/// `voltage` is what the device reads from its own schedule.
fn compare(reference: &Value, device_voltage: impl Fn(usize) -> f64) {
    let case = reference["meta"]["case"].as_str().expect("case");
    let outputs = &reference["outputs"];
    let electric = numbers(&outputs["electric_kw"]);
    let reactive = numbers(&outputs["reactive_kvar"]);
    let gas = numbers(&outputs["gas_therms_per_hour"]);
    let mode = strings(&outputs["mode"]);
    let time_in_mode = numbers(&outputs["time_in_mode_s"]);
    let controls = reference.get("control").and_then(Value::as_array);

    let mut load = load(reference);
    let mut deviation = Deviation::default();
    for step in 0..time(reference).steps {
        let signal = controls.and_then(|c| control(&c[step]));
        load.update_inputs().expect("a schedule row");
        load.update_model(device_voltage(step), signal.as_ref())
            .expect("the model runs");
        let result = load.result();
        deviation.check(result.electric_kw, electric[step], "electric power", step);
        deviation.check(result.reactive_kvar, reactive[step], "reactive power", step);
        deviation.check(result.gas_therms_per_hour, gas[step], "gas power", step);
        assert_eq!(result.mode, mode[step], "mode at step {step}");
        #[allow(clippy::cast_precision_loss)]
        let seconds = load.time_in_mode_s() as f64;
        assert_eq!(seconds, time_in_mode[step], "time in mode at step {step}");
    }
    for name in ["On", "Off"] {
        assert_eq!(
            u64::from(load.mode_cycles(name).expect("a mode")),
            outputs["mode_cycles"][name].as_u64().expect("cycles"),
            "{name} cycles"
        );
    }
    assert!(load.update_inputs().is_err(), "the schedule has ended");
    deviation.report(case);
}

#[test]
fn zip_table_is_ochres() {
    let reference = parse(include_str!("data/ochre/zip_table.json"));
    let rows = reference["rows"].as_array().expect("rows");
    let table: Vec<_> = ZipModel::table().collect();
    assert_eq!(table.len(), rows.len());
    for ((name, model), row) in table.iter().zip(rows) {
        assert_eq!(*name, row["name"].as_str().expect("name"));
        assert_eq!(*model, zip_model(&row["zip"]), "{name}");
    }
}

#[test]
fn a_schedule_sets_power_and_the_table_power_factor_sets_reactive_power() {
    let reference = parse(include_str!("data/ochre/scheduled_mels.json"));
    let name = reference["equipment"]["name"].as_str().expect("name");
    assert_eq!(
        ZipModel::for_equipment(name),
        Some(zip_model(&reference["equipment"]["zip"]))
    );
    compare(&reference, |_| 1.0);
}

#[test]
fn the_public_voltage_input_does_not_reach_the_device() {
    let reference = parse(include_str!("data/ochre/scheduled_public_voltage.json"));
    assert_eq!(reference["meta"]["drive"], "public");
    assert!(numbers(&reference["voltage"]).iter().any(|v| *v != 1.0));
    // OCHRE was given the voltage and ignored it, so the device read 1.
    compare(&reference, |_| 1.0);
}

#[test]
fn zip_equations_match_at_voltages_away_from_nominal_and_at_zero() {
    let reference = parse(include_str!("data/ochre/scheduled_injected_voltage.json"));
    assert_eq!(reference["meta"]["drive"], "injected_voltage");
    let voltage = numbers(&reference["voltage"]);
    assert!(voltage.contains(&0.0) && voltage.contains(&1.0));
    compare(&reference, |step| voltage[step]);
}

#[test]
fn minimum_on_and_off_times_hold_the_mode() {
    let reference = parse(include_str!("data/ochre/lighting_min_times.json"));
    compare(&reference, |_| 1.0);
}

#[test]
fn external_control_scales_and_replaces_electric_and_gas_power() {
    let reference = parse(include_str!("data/ochre/scheduled_control.json"));
    compare(&reference, |_| 1.0);
}

#[test]
fn the_corrected_zip_assignment_leaves_ochre() {
    use tellegen_dwelling::ZipAssignment;

    let reference = parse(include_str!("data/ochre/scheduled_injected_voltage.json"));
    let voltage = numbers(&reference["voltage"]);
    let electric = numbers(&reference["outputs"]["electric_kw"]);
    let equipment = &reference["equipment"];
    let spec = ScheduledLoadSpec {
        zip: zip_choice(&equipment["zip"]),
        ..ScheduledLoadSpec::new(equipment["name"].as_str().expect("name"), EndUse::Other)
    };
    let options = ModelOptions {
        zip_assignment: ZipAssignment::Corrected,
        ..ModelOptions::default()
    };
    assert!(!options.is_ochre());
    let mut load = ScheduledLoad::new(&spec, &time(&reference), &schedule(&reference), &options)
        .expect("the load builds");
    let mut largest: f64 = 0.0;
    for step in 0..time(&reference).steps {
        load.update_inputs().expect("a schedule row");
        load.update_model(voltage[step], None)
            .expect("the model runs");
        let difference = (load.result().electric_kw - electric[step]).abs();
        if voltage[step] == 1.0 || voltage[step] == 0.0 {
            // At nominal voltage and on a dead grid the assignment plays no part.
            assert!(difference <= common::TOLERANCE, "step {step}");
        }
        largest = largest.max(difference);
    }
    assert!(
        largest > 0.05,
        "the assignments differ by {largest} kW at most"
    );
}

#[test]
fn a_scheduled_electric_vehicle_follows_its_charging_profile() {
    let reference = parse(include_str!("data/ochre/scheduled_ev.json"));
    assert_eq!(load(&reference).end_use().name(), "EV");
    compare(&reference, |_| 1.0);
}

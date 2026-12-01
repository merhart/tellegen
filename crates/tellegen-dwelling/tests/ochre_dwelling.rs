//! A dwelling of scheduled loads compared with OCHRE's `Dwelling` update
//! methods at every time step: totals, end-use sums and every device, with a
//! varying voltage, a dead grid and control by end use and by device.
//!
//! The reference drives the unmodified `Dwelling.update` on a Dwelling built
//! without an envelope (`validation/dwelling/make_reference.py`,
//! `case_dwelling_harness`). A complete OCHRE Dwelling replaces it once the
//! envelope is translated.

mod common;

use common::{control, numbers, parse, strings, zip_model, Deviation};
use serde_json::Value;
use tellegen_dwelling::{
    Device, Dwelling, DwellingSpec, EndUse, EquipmentSpec, ModelOptions, ScheduleTable,
    ScheduledLoadSpec, StepInputs, TimeGrid, ZipModel,
};

fn dwelling(reference: &Value) -> Dwelling {
    let equipment = reference["equipment"]
        .as_array()
        .expect("equipment")
        .iter()
        .map(|e| {
            let name = e["name"].as_str().expect("name");
            // The reference passed each device its ZIP table row, as an OCHRE
            // dwelling does; the default choice here must find the same row.
            let row = (!e["zip"].is_null()).then(|| zip_model(&e["zip"]));
            assert_eq!(ZipModel::for_equipment(name), row, "{name}");
            let end_use = match e["class"].as_str().expect("class") {
                "ScheduledLoad" => EndUse::Other,
                "LightingLoad" => EndUse::Lighting,
                other => panic!("unknown class {other}"),
            };
            EquipmentSpec::Scheduled(ScheduledLoadSpec::new(name, end_use))
        })
        .collect();
    let spec = DwellingSpec {
        name: "harness".to_owned(),
        time: TimeGrid {
            step_s: 60,
            steps: usize::try_from(reference["time"]["steps"].as_u64().expect("steps"))
                .expect("usize"),
        },
        equipment,
        options: ModelOptions::default(),
    };
    assert_eq!(reference["time"]["step_s"], 60);
    let mut schedule = ScheduleTable::new();
    for (name, values) in reference["schedule"].as_object().expect("schedule") {
        schedule.insert(name.clone(), numbers(values));
    }
    Dwelling::new(&spec, &schedule).expect("the dwelling builds")
}

fn inputs(reference: &Value, step: usize) -> StepInputs {
    let mut inputs = StepInputs {
        voltage_pu: reference["voltage"][step].as_f64(),
        ..StepInputs::default()
    };
    if let Some(signals) = reference["control"][step].as_object() {
        for (key, signal) in signals {
            // An empty dictionary under a device's name still shields the
            // device from its end use's signal, so it is passed on as it is.
            inputs
                .control
                .insert(key.clone(), control(signal).expect("a dictionary"));
        }
    }
    inputs
}

#[test]
fn dwelling_totals_end_uses_and_devices_match_ochre() {
    let reference = parse(include_str!("data/ochre/dwelling_harness.json"));
    assert_eq!(reference["meta"]["drive"], "dwelling_harness");
    let out = &reference["outputs"]["dwelling"];
    let column = |name: &str| numbers(&out[name]);
    let total_p = column("Total Electric Power (kW)");
    let total_q = column("Total Reactive Power (kVAR)");
    let total_gas = column("Total Gas Power (therms/hour)");
    let grid_voltage = column("Grid Voltage (-)");
    let end_uses = [EndUse::Other, EndUse::Lighting];
    let end_use_p = end_uses.map(|e| column(&format!("{} Electric Power (kW)", e.name())));
    let end_use_q = end_uses.map(|e| column(&format!("{} Reactive Power (kVAR)", e.name())));
    let other_gas = column("Other Gas Power (therms/hour)");

    let mut dwelling = dwelling(&reference);
    let steps = dwelling.time().steps;
    let devices: Vec<String> = dwelling
        .equipment()
        .iter()
        .map(|d| d.name().to_owned())
        .collect();
    let rows: Vec<&Value> = devices
        .iter()
        .map(|name| &reference["outputs"]["equipment"][name.as_str()])
        .collect();
    let device_p: Vec<_> = rows.iter().map(|r| numbers(&r["electric_kw"])).collect();
    let device_q: Vec<_> = rows.iter().map(|r| numbers(&r["reactive_kvar"])).collect();
    let device_gas: Vec<_> = rows
        .iter()
        .map(|r| numbers(&r["gas_therms_per_hour"]))
        .collect();
    let device_mode: Vec<_> = rows.iter().map(|r| strings(&r["mode"])).collect();
    let device_time: Vec<_> = rows.iter().map(|r| numbers(&r["time_in_mode_s"])).collect();

    let mut dead_grid_steps = 0;
    let mut deviation = Deviation::default();
    for step in 0..steps {
        let result = dwelling.step(&inputs(&reference, step)).expect("a step");
        assert_eq!(result.step, step);
        assert_eq!(
            result.voltage_pu, grid_voltage[step],
            "voltage at step {step}"
        );
        deviation.check(
            result.electric_kw,
            total_p[step],
            "total electric power",
            step,
        );
        deviation.check(
            result.reactive_kvar,
            total_q[step],
            "total reactive power",
            step,
        );
        deviation.check(
            result.gas_therms_per_hour,
            total_gas[step],
            "total gas power",
            step,
        );
        for (i, end_use) in end_uses.into_iter().enumerate() {
            let what = end_use.name();
            deviation.check(
                result.end_use_electric_kw(end_use),
                end_use_p[i][step],
                what,
                step,
            );
            deviation.check(
                result.end_use_reactive_kvar(end_use),
                end_use_q[i][step],
                what,
                step,
            );
        }
        deviation.check(
            result.end_use_gas_therms_per_hour(EndUse::Other),
            other_gas[step],
            "Other gas power",
            step,
        );
        for (i, device) in result.equipment.iter().enumerate() {
            let what = device.name.as_str();
            deviation.check(device.electric_kw, device_p[i][step], what, step);
            deviation.check(device.reactive_kvar, device_q[i][step], what, step);
            deviation.check(device.gas_therms_per_hour, device_gas[i][step], what, step);
            assert_eq!(
                device.mode, device_mode[i][step],
                "{what} mode at step {step}"
            );
            let Device::Scheduled(load) = &dwelling.equipment()[i];
            #[allow(clippy::cast_precision_loss)]
            let seconds = load.time_in_mode_s() as f64;
            assert_eq!(
                seconds, device_time[i][step],
                "{what} time in mode at step {step}"
            );
        }
        assert!(result.warnings.is_empty());
        if result.voltage_pu == 0.0 {
            dead_grid_steps += 1;
            assert_eq!(result.electric_kw, 0.0);
        }
    }
    // The reference holds dead-grid steps with load to shed and without.
    assert_eq!(dead_grid_steps, 14);
    assert!(dwelling.step(&StepInputs::default()).is_err());
    deviation.report("dwelling_harness");
}

#[test]
fn voltage_to_equipment_leaves_ochre() {
    use tellegen_dwelling::VoltageInput;

    let reference = parse(include_str!("data/ochre/scheduled_public_voltage.json"));
    let voltage = numbers(&reference["voltage"]);
    let electric = numbers(&reference["outputs"]["electric_kw"]);
    let name = reference["equipment"]["name"].as_str().expect("name");
    let mut schedule = ScheduleTable::new();
    for (column, values) in reference["schedule"].as_object().expect("schedule") {
        schedule.insert(column.clone(), numbers(values));
    }
    let run = |voltage_input| {
        let spec = DwellingSpec {
            name: "one load".to_owned(),
            time: TimeGrid {
                step_s: 60,
                steps: voltage.len(),
            },
            equipment: vec![EquipmentSpec::Scheduled(ScheduledLoadSpec::new(
                name,
                EndUse::Other,
            ))],
            options: ModelOptions {
                voltage_input,
                ..ModelOptions::default()
            },
        };
        let mut dwelling = Dwelling::new(&spec, &schedule).expect("the dwelling builds");
        voltage
            .iter()
            .map(|v| {
                let inputs = StepInputs {
                    voltage_pu: Some(*v),
                    ..StepInputs::default()
                };
                dwelling.step(&inputs).expect("a step").electric_kw
            })
            .collect::<Vec<_>>()
    };
    // As OCHRE: the voltage changes nothing.
    assert_eq!(run(VoltageInput::DwellingOnly), electric);
    // With the voltage passed on, power follows it.
    let largest = run(VoltageInput::Equipment)
        .iter()
        .zip(&electric)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    assert!(largest > 0.05, "power moved by {largest} kW at most");
}

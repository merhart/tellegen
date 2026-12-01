//! Whole dwellings compared with OCHRE's: `Dwelling` objects OCHRE builds
//! from the HPXML and schedule files of its two sample buildings, with
//! envelope, heat pump, water heater, appliances and lighting, stepped in
//! Denver weather, through a grid outage and with control signals.

mod common;

use std::collections::BTreeMap;

use common::{
    check_row, control, envelope_spec, heat_pump_water_heater_spec, hvac_spec, parse,
    schedule_table, strings, water_heater_spec, Deviation,
};
use serde_json::Value;
use tellegen_dwelling::{
    Device, Dwelling, DwellingSpec, EndUse, EquipmentSpec, EventLoadSpec, ModelOptions,
    ScheduledLoadSpec, StepInputs, TimeGrid,
};

/// Agreement required, relative to the larger of 1 and the reference. A run
/// is up to 240 steps of a dozen devices and the envelope, each step
/// feeding the next.
const TOLERANCE: f64 = 1e-10;
/// Heat gains in W are compared relative to 1 kW.
const HEAT_SCALE_W: f64 = 1000.0;

fn equipment_spec(entry: &Value) -> EquipmentSpec {
    let name = entry["name"].as_str().expect("a name");
    let gain = |key: &str| entry[key].as_f64().expect("a fraction");
    // OCHRE puts every device of these dwellings in the living space.
    assert_eq!(entry["zone"], "Indoor", "{name}");
    match entry["class"].as_str().expect("a class") {
        class @ ("ScheduledLoad" | "LightingLoad") => {
            let end_use = match entry["end_use"].as_str().expect("an end use") {
                "Lighting" => EndUse::Lighting,
                "Other" => EndUse::Other,
                other => panic!("{name}: end use {other}"),
            };
            assert_eq!(
                class == "LightingLoad",
                end_use == EndUse::Lighting,
                "{name}"
            );
            let mut spec = ScheduledLoadSpec::new(name, end_use);
            spec.sensible_gain_fraction = gain("sensible_gain_fraction");
            spec.latent_gain_fraction = gain("latent_gain_fraction");
            EquipmentSpec::Scheduled(spec)
        }
        "EventBasedLoad" => {
            let mut spec = EventLoadSpec::new(name);
            spec.sensible_gain_fraction = gain("sensible_gain_fraction");
            spec.latent_gain_fraction = gain("latent_gain_fraction");
            EquipmentSpec::EventBased(spec)
        }
        "ElectricResistanceWaterHeater" => {
            let mut spec = water_heater_spec(&entry["properties"]);
            name.clone_into(&mut spec.name);
            EquipmentSpec::ElectricResistanceWaterHeater(spec)
        }
        "HeatPumpWaterHeater" => {
            let mut spec = heat_pump_water_heater_spec(&entry["properties"]);
            name.clone_into(&mut spec.name);
            EquipmentSpec::HeatPumpWaterHeater(spec)
        }
        _ => EquipmentSpec::Hvac(hvac_spec(&entry["hvac"])),
    }
}

fn compare_run(run: &Value) {
    let name = run["name"].as_str().expect("a name");
    let steps = usize::try_from(run["steps"].as_u64().expect("steps")).expect("usize");
    let step_s = u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32");
    let entries = run["equipment"].as_array().expect("equipment");
    let spec = DwellingSpec {
        name: "house".to_owned(),
        time: TimeGrid::new(step_s, steps),
        equipment: entries.iter().map(equipment_spec).collect(),
        envelope: Some(envelope_spec(run)),
        options: ModelOptions::default(),
    };
    let mut dwelling =
        Dwelling::new(&spec, &schedule_table(run)).unwrap_or_else(|e| panic!("{name}: {e}"));
    // OCHRE updates in this order; its envelope comes last.
    let order: Vec<&str> = dwelling.equipment().iter().map(Device::name).collect();
    let expected = strings(&run["update_order"]);
    assert_eq!(
        order,
        expected[..expected.len() - 1],
        "{name}: update order"
    );
    // The reference lists devices in the order of the description.
    let names: Vec<&str> = entries
        .iter()
        .map(|e| e["name"].as_str().expect("a name"))
        .collect();

    let rows = &run["rows"];
    let mut deviation = Deviation::within(TOLERANCE);
    let mut heat = Deviation::within(TOLERANCE);
    for step in 0..steps {
        let mut signals = BTreeMap::new();
        if let Some(signal) = run["control"][step].as_object() {
            for (key, value) in signal {
                signals.insert(key.clone(), control(value).expect("a signal"));
            }
        }
        let inputs = StepInputs {
            voltage_pu: run["voltage"][step].as_f64(),
            control: signals,
            ..StepInputs::default()
        };
        let result = dwelling
            .step(&inputs)
            .unwrap_or_else(|e| panic!("{name} at {step}: {e}"));
        let value = |key: &str| rows[key][step].as_f64().expect("a number");
        deviation.check(result.electric_kw, value("total_p"), "total power", step);
        deviation.check(
            result.reactive_kvar,
            value("total_q"),
            "total reactive power",
            step,
        );
        deviation.check(
            result.gas_therms_per_hour,
            value("total_gas"),
            "total gas",
            step,
        );
        let modes = strings(&rows["mode"][step]);
        for (k, device) in names.iter().enumerate() {
            let here = result
                .equipment
                .iter()
                .find(|e| e.name == *device)
                .expect("the device");
            assert_eq!(here.mode, modes[k], "{name}: mode of {device} at {step}");
            let of = |key: &str| rows[key][step][k].as_f64().expect("a number");
            deviation.check(here.electric_kw, of("electric_kw"), device, step);
            deviation.check(here.reactive_kvar, of("reactive_kvar"), device, step);
            deviation.check(
                here.gas_therms_per_hour,
                of("gas_therms_per_hour"),
                device,
                step,
            );
        }
        let envelope = dwelling.envelope().expect("an envelope");
        let temperatures: Vec<f64> = envelope
            .zones()
            .iter()
            .map(|zone| zone.temperature)
            .collect();
        check_row(
            &mut deviation,
            &temperatures,
            &rows["zone_temperature"][step],
            None,
            "zone temperature",
            step,
        );
        deviation.check(
            result.indoor_temperature_c.expect("an indoor temperature"),
            rows["zone_temperature"][step][0]
                .as_f64()
                .expect("a temperature"),
            "indoor temperature",
            step,
        );
        check_row(
            &mut heat,
            &envelope.net_sensible_gains_w(),
            &rows["net_sensible_gain"][step],
            Some(HEAT_SCALE_W),
            "net sensible gain",
            step,
        );
        let humidity = envelope.zones()[0].humidity.as_ref().expect("humidity");
        deviation.check(
            humidity.humidity_ratio(),
            value("humidity_ratio"),
            "humidity ratio",
            step,
        );
        let tank = dwelling
            .equipment()
            .iter()
            .find_map(|device| match device {
                Device::WaterHeater(heater) => Some(heater.tank().temperatures().to_vec()),
                _ => None,
            })
            .expect("a water heater");
        check_row(
            &mut deviation,
            &tank,
            &rows["tank_temperature"][step],
            None,
            "tank temperature",
            step,
        );
    }
    deviation.report(&format!("{name}, power and temperatures"));
    heat.report(&format!("{name}, heat gains in kW"));
}

#[test]
fn whole_dwellings_match_ochre() {
    let reference = parse(include_str!("data/ochre/dwelling.json"));
    for run in reference["runs"].as_array().expect("runs") {
        compare_run(run);
    }
}

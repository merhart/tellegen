//! Heating and cooling equipment compared with OCHRE's: each device alone
//! with the envelope of a sample building in Denver weather, as OCHRE runs
//! a device that holds an envelope. Furnaces, boilers, baseboards, air
//! conditioners and heat pumps, behind a thermostat and with ideal
//! capacity, with one, two and four speeds, and with control signals.

mod common;

use common::{
    check_row, control, envelope_spec, numbers, parse, schedule_table, strings, Deviation,
};
use serde_json::Value;
use tellegen_dwelling::envelope::{Envelope, ZoneName};
use tellegen_dwelling::{
    BackupSpec, Control, Hvac, HvacKind, HvacSpec, ModelOptions, TimeGrid, TwoSpeedControl,
};

/// Agreement required, relative to the larger of 1 and the reference. A run
/// is up to 240 steps of envelope and device, each step feeding the next.
const TOLERANCE: f64 = 1e-10;
/// Capacities and heat gains in W are compared relative to 1 kW.
const HEAT_SCALE_W: f64 = 1000.0;

fn kind(name: &str) -> HvacKind {
    match name {
        "Generic Heater" => HvacKind::GenericHeater,
        "Generic Cooler" => HvacKind::GenericCooler,
        "Electric Furnace" => HvacKind::ElectricFurnace,
        "Electric Boiler" => HvacKind::ElectricBoiler,
        "Electric Baseboard" => HvacKind::ElectricBaseboard,
        "Gas Furnace" => HvacKind::GasFurnace,
        "Gas Boiler" => HvacKind::GasBoiler,
        "Air Conditioner" => HvacKind::AirConditioner,
        "Room AC" => HvacKind::RoomAc,
        "ASHP Cooler" => HvacKind::AshpCooler,
        "MSHP Cooler" => HvacKind::MshpCooler,
        "Heat Pump Heater" => HvacKind::HeatPumpHeater,
        "ASHP Heater" => HvacKind::AshpHeater,
        "MSHP Heater" => HvacKind::MshpHeater,
        other => panic!("unknown equipment {other}"),
    }
}

fn hvac_spec(hvac: &Value) -> HvacSpec {
    let number = |key: &str| hvac[key].as_f64().unwrap_or_else(|| panic!("no {key}"));
    let name = hvac["kind"].as_str().expect("a name");
    let backup = hvac["backup"].as_object().map(|backup| {
        let value = |key: &str| backup.get(key).and_then(Value::as_f64);
        BackupSpec {
            capacity_w: value("Backup Capacity (W)").expect("a capacity"),
            eir: value("Backup EIR (-)").unwrap_or(1.0),
            heat_pump_lockout_temperature_c: Some(
                value("Heat Pump Lockout Temperature (C)").unwrap_or(-17.78),
            ),
            lockout_temperature_c: value("Backup Lockout Temperature (C)").unwrap_or(4.44),
            setpoint_offset_c: value("Backup Setpoint Offset (C)"),
            lockout_time_min: value("Backup Lockout Time (minutes)").unwrap_or(0.0),
            soft_lockout_time_min: value("Backup Soft Lockout Time (minutes)"),
            minimum_on_time_min: value("Minimum Backup On Time (minutes)").unwrap_or(0.0),
        }
    });
    HvacSpec {
        kind: kind(name),
        capacity_w: numbers(&hvac["capacity_w"]),
        eir: numbers(&hvac["eir"]),
        shr: (!hvac["shr"].is_null()).then(|| numbers(&hvac["shr"])),
        rated_auxiliary_power_w: number("rated_auxiliary_power_w"),
        minimum_capacity_w: number("minimum_capacity_w"),
        conditioned_space_fraction: number("conditioned_space_fraction"),
        duct_dse: number("duct_dse"),
        duct_zone: hvac["duct_zone"].as_str().map(|zone| match zone {
            "Indoor" => ZoneName::Indoor,
            "Foundation" => ZoneName::Foundation,
            "Garage" => ZoneName::Garage,
            "Attic" => ZoneName::Attic,
            other => panic!("unknown zone {other}"),
        }),
        basement_airflow_ratio: number("basement_airflow_ratio"),
        deadband_k: number("deadband_k"),
        deadband_offset: number("deadband_offset"),
        use_ideal_capacity: Some(hvac["use_ideal_capacity"].as_bool().expect("a flag")),
        minimum_on_time_min: number("minimum_on_time_min"),
        minimum_off_time_min: number("minimum_off_time_min"),
        two_speed_control: match hvac["two_speed_control"].as_str() {
            None | Some("Time") => TwoSpeedControl::Time,
            Some("Time2") => TwoSpeedControl::Time2,
            Some("Setpoint") => TwoSpeedControl::Setpoint,
            Some(other) => panic!("unknown control type {other}"),
        },
        minimum_low_time_min: number("minimum_low_time_min"),
        minimum_high_time_min: number("minimum_high_time_min"),
        startup_capacity_degradation: number("startup_capacity_degradation"),
        disable_biquadratics: hvac["disable_biquadratics"].as_bool().expect("a flag"),
        disable_part_load_factor: hvac["disable_part_load_factor"].as_bool().expect("a flag"),
        backup,
        // The row of OCHRE's ZIP table for the device, as OCHRE's dwelling takes it.
        zip: tellegen_dwelling::ZipChoice::Table,
    }
}

fn compare_run(run: &Value) {
    let name = run["name"].as_str().expect("a name");
    let steps = usize::try_from(run["steps"].as_u64().expect("steps")).expect("usize");
    let step_s = u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32");
    let time = TimeGrid::new(step_s, steps);
    let schedule = schedule_table(run);
    let mut envelope = Envelope::new(&envelope_spec(run), &time, &schedule)
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    let spec = hvac_spec(&run["hvac"]);
    let mut hvac = Hvac::new(&spec, &time, &schedule, &envelope, &ModelOptions::default())
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        hvac.use_ideal_capacity(),
        run["hvac"]["use_ideal_capacity"].as_bool().expect("a flag"),
        "{name}"
    );

    let rows = &run["rows"];
    let modes = strings(&rows["mode"]);
    let mut deviation = Deviation::within(TOLERANCE);
    let mut heat = Deviation::within(TOLERANCE);
    let mut running = 0;
    for step in 0..steps {
        let signal = control(&run["control"][step]).unwrap_or_default();
        let fail = |e| panic!("{name} at {step}: {e}");
        envelope.update_inputs().unwrap_or_else(fail);
        hvac.update_inputs(1.0).unwrap_or_else(fail);
        hvac.update_model(&mut envelope, &signal)
            .unwrap_or_else(fail);
        envelope.update_model();
        envelope.update_results().unwrap_or_else(fail);
        // A device that holds its envelope sees the new temperature here.
        hvac.update_results(&envelope);

        let result = hvac.result();
        assert_eq!(result.mode, modes[step], "{name}: mode at {step}");
        assert_eq!(
            hvac.time_in_mode_s(),
            rows["time_in_mode_s"][step].as_u64().expect("seconds"),
            "{name}: time in mode at {step}"
        );
        running += usize::from(result.mode != "Off");
        let value = |key: &str| {
            rows[key][step]
                .as_f64()
                .unwrap_or_else(|| panic!("no {key}"))
        };
        let mut check = |here: f64, key: &str| deviation.check(here, value(key), key, step);
        check(result.electric_kw, "electric_kw");
        check(result.reactive_kvar, "reactive_kvar");
        check(result.gas_therms_per_hour, "gas_therms_per_hour");
        check(hvac.eir(), "eir");
        check(hvac.shr(), "shr");
        check(hvac.speed(), "speed");
        check(hvac.setpoint_c(), "setpoint");
        check(hvac.deadband_k(), "deadband");
        check(envelope.unmet_hvac_load_c(), "unmet_hvac_load");
        let indoor = envelope.zone(ZoneName::Indoor).expect("a living space");
        let humidity = indoor.humidity.as_ref().expect("humidity");
        check(humidity.humidity_ratio(), "humidity_ratio");
        let mut check =
            |here: f64, key: &str| heat.check_scaled(here, value(key), HEAT_SCALE_W, key, step);
        check(hvac.capacity_w(), "capacity");
        check(hvac.ideal_capacity_w(), "capacity_ideal");
        check(hvac.max_capacity_w(), "capacity_max");
        check(hvac.fan_power_w(), "fan_power");
        check(hvac.delivered_w(), "delivered");
        check(hvac.sensible_gain_w(), "sensible_gain");
        check(hvac.latent_gain_w(), "latent_gain");
        check(hvac.backup_capacity_w(), "er_capacity");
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
    }
    let cycles: Vec<u64> = strings(&run["modes"])
        .iter()
        .map(|mode| run["mode_cycles"][*mode].as_u64().expect("a count"))
        .collect();
    let here: Vec<u64> = hvac
        .mode_cycles()
        .iter()
        .map(|count| u64::from(*count))
        .collect();
    assert_eq!(here, cycles, "{name}: mode cycles");
    // The comparison is of little worth if the device never runs.
    assert!(
        running > steps / 10,
        "{name}: the device runs in {running} of {steps} steps"
    );
    deviation.report(&format!("{name}, power, efficiency and temperatures"));
    heat.report(&format!("{name}, capacity and heat in kW"));
}

#[test]
fn heating_and_cooling_equipment_matches_ochre() {
    let reference = parse(include_str!("data/ochre/hvac.json"));
    for run in reference["runs"].as_array().expect("runs") {
        compare_run(run);
    }
    // An empty signal is no signal.
    assert!(Control::default().is_empty());
}

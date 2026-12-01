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
        envelope: None,
        name: "harness".to_owned(),
        time: TimeGrid {
            step_s: 60,
            steps: usize::try_from(reference["time"]["steps"].as_u64().expect("steps"))
                .expect("usize"),
            start_second_of_day: 0,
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
            let Device::Scheduled(load) = &dwelling.equipment()[i] else {
                panic!("{what} is a scheduled load");
            };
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
            envelope: None,
            name: "one load".to_owned(),
            time: TimeGrid {
                step_s: 60,
                steps: voltage.len(),
                start_second_of_day: 0,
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

/// A dwelling with a water heater between two scheduled loads. The reference
/// gives the indoor temperature at every step, as OCHRE's envelope would.
#[test]
fn a_dwelling_with_a_water_heater_matches_ochre() {
    use tellegen_dwelling::{ElectricResistanceWaterHeaterSpec, WaterTankSpec};

    let reference = parse(include_str!(
        "data/ochre/dwelling_harness_water_heater.json"
    ));
    assert_eq!(reference["meta"]["drive"], "dwelling_harness");
    let steps =
        usize::try_from(reference["time"]["steps"].as_u64().expect("steps")).expect("usize");
    let properties = &reference["water_heater_properties"];
    let property = |key: &str| properties[key].as_f64().expect("a property");
    let heater = ElectricResistanceWaterHeaterSpec::new(
        WaterTankSpec {
            volume_l: property("Tank Volume (L)"),
            height_m: property("Tank Height (m)"),
            ua_w_per_k: Some(property("UA (W/K)")),
            heat_transfer_coefficient_w_per_m2_k: None,
            nodes: None,
            initial_temperature_c: None,
            mixed_delivery_temperature_c: None,
        },
        property("Setpoint Temperature (C)"),
    );
    let equipment: Vec<EquipmentSpec> = strings(&reference["equipment_order"])
        .into_iter()
        .map(|name| match name {
            "MELs" => EquipmentSpec::Scheduled(ScheduledLoadSpec::new(name, EndUse::Other)),
            "Indoor Lighting" => {
                EquipmentSpec::Scheduled(ScheduledLoadSpec::new(name, EndUse::Lighting))
            }
            "Electric Resistance Water Heater" => {
                EquipmentSpec::ElectricResistanceWaterHeater(heater.clone())
            }
            other => panic!("unknown equipment {other}"),
        })
        .collect();
    let spec = DwellingSpec {
        envelope: None,
        name: "harness".to_owned(),
        time: TimeGrid::new(60, steps),
        equipment,
        options: ModelOptions::default(),
    };
    let mut schedule = ScheduleTable::new();
    for (name, values) in reference["schedule"].as_object().expect("schedule") {
        schedule.insert(name.clone(), numbers(values));
    }
    let mut dwelling = Dwelling::new(&spec, &schedule).expect("the dwelling builds");

    let out = &reference["outputs"]["dwelling"];
    let column = |name: &str| numbers(&out[name]);
    let total_p = column("Total Electric Power (kW)");
    let total_q = column("Total Reactive Power (kVAR)");
    let water_heating_p = column("Water Heating Electric Power (kW)");
    let other_p = column("Other Electric Power (kW)");
    let lighting_p = column("Lighting Electric Power (kW)");
    let grid_voltage = column("Grid Voltage (-)");
    let average = column("Hot Water Average Temperature (C)");
    let heater_out = &reference["outputs"]["water_heater"];
    let heater_column = |name: &str| numbers(&heater_out[name]);
    let heater_p = heater_column("electric_kw");
    let heater_mode = strings(&heater_out["mode"]);
    let heater_time = heater_column("time_in_mode_s");
    let setpoint = heater_column("setpoint_temp");
    let deadband = heater_column("deadband_temp");
    let delivered = heater_column("delivered_heat");
    let indoor = numbers(&reference["indoor_temperature"]);

    let mut deviation = Deviation::within(1e-10);
    let mut shed = 0;
    for step in 0..steps {
        // OCHRE writes the tank's average temperature before it advances the
        // tank, so the value it reports is the one at the start of the step.
        for device in dwelling.equipment() {
            if let Device::WaterHeater(heater) = device {
                let at_start = heater.tank().average_temperature_c();
                deviation.check(at_start, average[step], "average tank temperature", step);
            }
        }
        let mut step_inputs = inputs(&reference, step);
        step_inputs.indoor_temperature_c = Some(indoor[step]);
        let result = dwelling.step(&step_inputs).expect("a step");
        assert!(result.warnings.is_empty());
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
            result.end_use_electric_kw(EndUse::WaterHeating),
            water_heating_p[step],
            "water heating",
            step,
        );
        deviation.check(
            result.end_use_electric_kw(EndUse::Other),
            other_p[step],
            "other",
            step,
        );
        deviation.check(
            result.end_use_electric_kw(EndUse::Lighting),
            lighting_p[step],
            "lighting",
            step,
        );
        for (device, row) in dwelling.equipment().iter().zip(&result.equipment) {
            match device {
                Device::WaterHeater(heater) => {
                    deviation.check(row.electric_kw, heater_p[step], "heater power", step);
                    assert_eq!(row.mode, heater_mode[step], "heater mode at step {step}");
                    #[allow(clippy::cast_precision_loss)]
                    let seconds = heater.time_in_mode_s() as f64;
                    assert_eq!(
                        seconds, heater_time[step],
                        "heater time in mode at step {step}"
                    );
                    deviation.check(heater.setpoint_c(), setpoint[step], "setpoint", step);
                    deviation.check(heater.deadband_k(), deadband[step], "deadband", step);
                    deviation.check(
                        heater.delivered_heat_w(),
                        delivered[step],
                        "delivered",
                        step,
                    );
                    let tank = heater.tank();
                    for (i, t) in numbers(&heater_out["tank_states"][step]).iter().enumerate() {
                        deviation.check(tank.temperatures()[i], *t, "tank temperature", step);
                    }
                }
                Device::Battery(_)
                | Device::ElectricVehicle(_)
                | Device::Pv(_)
                | Device::EventBased(_)
                | Device::Hvac(_)
                | Device::Generator(_) => unreachable!("this dwelling has none of these"),
                Device::Scheduled(load) => {
                    let rows = &reference["outputs"]["loads"][load.name()];
                    let expected = rows["electric_kw"][step].as_f64().expect("power");
                    deviation.check(row.electric_kw, expected, load.name(), step);
                    assert_eq!(row.mode, rows["mode"][step].as_str().expect("mode"));
                }
            }
        }
        if result.voltage_pu == 0.0 {
            assert_eq!(result.electric_kw, 0.0);
            shed += 1;
        }
    }
    assert_eq!(shed, 17);
    assert_eq!(reference["warnings"], 0);
    deviation.report("dwelling_harness_water_heater");
}

/// A dwelling whose battery follows its net power: through grid outages it
/// carries the house while it can, and when it runs out the dwelling sheds
/// its electric load.
#[test]
fn a_dwelling_with_a_battery_matches_ochre_through_outages() {
    use tellegen_dwelling::{BatterySpec, ElectricResistanceWaterHeaterSpec, WaterTankSpec};

    let reference = parse(include_str!("data/ochre/dwelling_harness_battery.json"));
    assert_eq!(reference["meta"]["drive"], "dwelling_harness");
    let steps =
        usize::try_from(reference["time"]["steps"].as_u64().expect("steps")).expect("usize");
    let step_s = u32::try_from(reference["time"]["step_s"].as_u64().expect("step_s")).expect("u32");
    let properties = &reference["water_heater_properties"];
    let property = |key: &str| properties[key].as_f64().expect("a property");
    let mut heater = ElectricResistanceWaterHeaterSpec::new(
        WaterTankSpec {
            volume_l: property("Tank Volume (L)"),
            height_m: property("Tank Height (m)"),
            ua_w_per_k: Some(property("UA (W/K)")),
            heat_transfer_coefficient_w_per_m2_k: None,
            nodes: None,
            initial_temperature_c: None,
            mixed_delivery_temperature_c: None,
        },
        property("Setpoint Temperature (C)"),
    );
    heater.capacity_w = property("Capacity (W)");
    let arguments = &reference["battery_arguments"];
    let battery = BatterySpec {
        self_consumption_mode: arguments["self_consumption_mode"]
            .as_bool()
            .expect("a flag"),
        capacity_kwh: arguments["capacity_kwh"].as_f64().expect("capacity"),
        soc_init: arguments["soc_init"].as_f64().expect("soc"),
        ..BatterySpec::default()
    };
    // The battery is listed first here; the dwelling must still update it last.
    let mut equipment = vec![EquipmentSpec::Battery(battery)];
    for name in strings(&reference["equipment_order"]) {
        match name {
            "MELs" => equipment.push(EquipmentSpec::Scheduled(ScheduledLoadSpec::new(
                name,
                EndUse::Other,
            ))),
            "Indoor Lighting" => equipment.push(EquipmentSpec::Scheduled(ScheduledLoadSpec::new(
                name,
                EndUse::Lighting,
            ))),
            "Electric Resistance Water Heater" => {
                equipment.push(EquipmentSpec::ElectricResistanceWaterHeater(heater.clone()));
            }
            "Battery" => {}
            other => panic!("unknown equipment {other}"),
        }
    }
    let spec = DwellingSpec {
        envelope: None,
        name: "harness".to_owned(),
        time: TimeGrid::new(step_s, steps),
        equipment,
        options: ModelOptions::default(),
    };
    let mut schedule = ScheduleTable::new();
    for (name, values) in reference["schedule"].as_object().expect("schedule") {
        schedule.insert(name.clone(), numbers(values));
    }
    let mut dwelling = Dwelling::new(&spec, &schedule).expect("the dwelling builds");
    let order: Vec<&str> = dwelling.equipment().iter().map(Device::name).collect();
    assert_eq!(order, strings(&reference["equipment_order"]));

    let out = &reference["outputs"]["dwelling"];
    let column = |name: &str| numbers(&out[name]);
    let total_p = column("Total Electric Power (kW)");
    let total_q = column("Total Reactive Power (kVAR)");
    let end_use_p = [
        (EndUse::Battery, column("Battery Electric Power (kW)")),
        (
            EndUse::WaterHeating,
            column("Water Heating Electric Power (kW)"),
        ),
        (EndUse::Other, column("Other Electric Power (kW)")),
        (EndUse::Lighting, column("Lighting Electric Power (kW)")),
    ];
    let battery_out = &reference["outputs"]["battery"];
    let battery_column = |name: &str| numbers(&battery_out[name]);
    let battery_mode = strings(&battery_out["mode"]);
    let battery_time = battery_column("time_in_mode_s");
    let setpoint = battery_column("power_setpoint");
    let power_input = battery_column("power_input");
    let efficiency = battery_column("efficiency");
    let soc = battery_column("soc");
    let capacity = battery_column("capacity_kwh");
    let indoor = numbers(&reference["indoor_temperature"]);

    let mut deviation = Deviation::within(1e-10);
    let (mut carried, mut shed) = (0, 0);
    for step in 0..steps {
        let mut step_inputs = inputs(&reference, step);
        step_inputs.indoor_temperature_c = Some(indoor[step]);
        let result = dwelling.step(&step_inputs).expect("a step");
        assert!(result.warnings.is_empty());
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
        for (end_use, expected) in &end_use_p {
            let what = end_use.name();
            deviation.check(
                result.end_use_electric_kw(*end_use),
                expected[step],
                what,
                step,
            );
        }
        let Some(Device::Battery(battery)) = dwelling.equipment().last() else {
            panic!("the battery is last");
        };
        let row = result.equipment.last().expect("a battery row");
        assert_eq!(row.mode, battery_mode[step], "battery mode at step {step}");
        // The storage view of the step, as the dwelling's results carry it.
        let ebm = &reference["outputs"]["ebm"];
        let stores: Vec<&str> = result.storage().map(|(name, _)| name).collect();
        assert_eq!(stores, ["Electric Resistance Water Heater", "Battery"]);
        for (name, storage) in result.storage() {
            let key = if name == "Battery" {
                "battery"
            } else {
                "water_heater"
            };
            common::check_storage(&mut deviation, storage, &ebm[key][step], step);
        }
        let fixed = result.end_use_electric_kw(EndUse::Other)
            + result.end_use_electric_kw(EndUse::Lighting);
        deviation.check(
            result.inflexible_electric_kw(),
            fixed,
            "inflexible power",
            step,
        );
        #[allow(clippy::cast_precision_loss)]
        let seconds = battery.time_in_mode_s() as f64;
        assert_eq!(
            seconds, battery_time[step],
            "battery time in mode at step {step}"
        );
        deviation.check(
            battery.power_setpoint_kw(),
            setpoint[step],
            "battery setpoint",
            step,
        );
        deviation.check(
            battery.power_input_kw(),
            power_input[step],
            "battery input",
            step,
        );
        deviation.check(
            battery.efficiency(),
            efficiency[step],
            "battery efficiency",
            step,
        );
        deviation.check(battery.soc(), soc[step], "state of charge", step);
        deviation.check(
            battery.capacity_kwh(),
            capacity[step],
            "battery capacity",
            step,
        );
        for (q, expected) in battery
            .degradation_states()
            .expect("degradation is on")
            .iter()
            .zip(numbers(&battery_out["degradation_states"][step]))
        {
            deviation.check(*q, expected, "degradation state", step);
        }
        if result.voltage_pu == 0.0 {
            // Islanded: the battery covers the house exactly, or all is off.
            assert!(result.electric_kw.abs() < 0.001);
            if row.electric_kw == 0.0 {
                shed += 1;
            } else {
                carried += 1;
            }
        }
    }
    assert_eq!((carried, shed), (45, 61));
    deviation.report("dwelling_harness_battery");
}

/// A dwelling with a PV system under control and a battery that follows the
/// net power and charges from PV only. The battery must be told the PV power
/// as OCHRE's dwelling tells it.
#[test]
fn a_dwelling_with_pv_and_a_battery_matches_ochre() {
    use tellegen_dwelling::{BatterySpec, PvSpec};

    let reference = parse(include_str!("data/ochre/dwelling_harness_pv_battery.json"));
    let steps =
        usize::try_from(reference["time"]["steps"].as_u64().expect("steps")).expect("usize");
    let step_s = u32::try_from(reference["time"]["step_s"].as_u64().expect("step_s")).expect("u32");
    let number = |object: &str, key: &str| reference[object][key].as_f64().expect("an argument");
    let flag = |key: &str| {
        reference["battery_arguments"][key]
            .as_bool()
            .expect("a flag")
    };
    let pv = PvSpec {
        capacity_kw: Some(number("pv_arguments", "capacity")),
        inverter_capacity_kva: Some(number("pv_arguments", "inverter_capacity")),
        ..PvSpec::default()
    };
    let battery = BatterySpec {
        self_consumption_mode: flag("self_consumption_mode"),
        charge_solar_only: flag("charge_solar_only"),
        capacity_kwh: number("battery_arguments", "capacity_kwh"),
        soc_init: number("battery_arguments", "soc_init"),
        export_limit_kw: number("battery_arguments", "export_limit"),
        ..BatterySpec::default()
    };
    let equipment = strings(&reference["equipment_order"])
        .into_iter()
        .map(|name| match name {
            "MELs" => EquipmentSpec::Scheduled(ScheduledLoadSpec::new(name, EndUse::Other)),
            "Indoor Lighting" => {
                EquipmentSpec::Scheduled(ScheduledLoadSpec::new(name, EndUse::Lighting))
            }
            "PV" => EquipmentSpec::Pv(pv.clone()),
            "Battery" => EquipmentSpec::Battery(battery.clone()),
            other => panic!("unknown equipment {other}"),
        })
        .collect();
    let spec = DwellingSpec {
        envelope: None,
        name: "harness".to_owned(),
        time: TimeGrid::new(step_s, steps),
        equipment,
        options: ModelOptions::default(),
    };
    let mut schedule = ScheduleTable::new();
    for (name, values) in reference["schedule"].as_object().expect("schedule") {
        schedule.insert(name.clone(), numbers(values));
    }
    let mut dwelling = Dwelling::new(&spec, &schedule).expect("the dwelling builds");

    let out = &reference["outputs"];
    let column = |name: &str| numbers(&out["dwelling"][name]);
    let total_p = column("Total Electric Power (kW)");
    let total_q = column("Total Reactive Power (kVAR)");
    let pv_p = column("PV Electric Power (kW)");
    let pv_q = column("PV Reactive Power (kVAR)");
    let battery_p = column("Battery Electric Power (kW)");
    let battery_setpoint = numbers(&out["battery"]["power_setpoint"]);
    let soc = numbers(&out["battery"]["soc"]);
    let battery_mode = strings(&out["battery"]["mode"]);
    let pv_mode = strings(&out["pv"]["mode"]);

    let mut deviation = Deviation::within(1e-10);
    let mut warnings = 0;
    let (mut charged, mut carried) = (0, 0);
    for step in 0..steps {
        let result = dwelling.step(&inputs(&reference, step)).expect("a step");
        warnings += result.warnings.len();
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
            result.end_use_electric_kw(EndUse::Pv),
            pv_p[step],
            "PV power",
            step,
        );
        deviation.check(
            result.end_use_reactive_kvar(EndUse::Pv),
            pv_q[step],
            "PV reactive",
            step,
        );
        deviation.check(
            result.end_use_electric_kw(EndUse::Battery),
            battery_p[step],
            "battery",
            step,
        );
        for (device, row) in dwelling.equipment().iter().zip(&result.equipment) {
            match device {
                Device::Pv(_) => assert_eq!(row.mode, pv_mode[step], "PV mode at step {step}"),
                Device::Battery(battery) => {
                    assert_eq!(row.mode, battery_mode[step], "battery mode at step {step}");
                    deviation.check(
                        battery.power_setpoint_kw(),
                        battery_setpoint[step],
                        "setpoint",
                        step,
                    );
                    deviation.check(battery.soc(), soc[step], "state of charge", step);
                    let storage = row.storage.as_ref().expect("a storage view");
                    common::check_storage(
                        &mut deviation,
                        storage,
                        &out["battery"]["ebm"][step],
                        step,
                    );
                    charged += usize::from(row.electric_kw > 0.0);
                    carried += usize::from(result.voltage_pu == 0.0 && row.electric_kw != 0.0);
                }
                _ => {}
            }
        }
    }
    assert!(
        charged > 50,
        "the battery charged from PV in {charged} steps"
    );
    assert!(
        carried > 10,
        "the battery carried the house in {carried} dead-grid steps"
    );
    assert_eq!(
        warnings as u64,
        reference["warnings"].as_u64().expect("warnings")
    );
    deviation.report("dwelling_harness_pv_battery");
}

/// A gas water heater with a standing pilot needs no electricity: OCHRE
/// marks it as not electric, and a dwelling that loses its grid leaves it
/// running while everything electric goes off. One with an energy factor
/// from 0.7 goes off with the rest.
#[test]
fn a_gas_water_heater_with_a_pilot_burns_on_through_an_outage() {
    let steps = 120;
    let gas_burned_without_grid = |energy_factor: f64| -> (f64, f64) {
        let spec = serde_json::json!({
            "time": { "step_s": 60, "steps": steps },
            "equipment": [
                { "kind": "scheduled", "name": "MELs", "zip": "none" },
                {
                    "kind": "gas_water_heater", "energy_factor": energy_factor,
                    "setpoint_c": 51.67, "capacity_w": 9000.0, "efficiency": 0.78,
                    "tank": { "volume_l": 151.4, "height_m": 1.3, "ua_w_per_k": 4.3 }
                }
            ]
        });
        let spec = DwellingSpec::from_json(&spec.to_string()).expect("a description");
        let mut schedule = ScheduleTable::new();
        schedule.insert("MELs (kW)", vec![0.5; steps]);
        schedule.insert("Water Heating (L/min)", vec![8.0; steps]);
        schedule.insert("Mains Temperature (C)", vec![10.0; steps]);
        schedule.insert("Zone Temperature (C)", vec![20.0; steps]);
        let mut dwelling = Dwelling::new(&spec, &schedule).expect("a dwelling");
        let (mut gas, mut electric) = (0.0, 0.0);
        for _ in 0..steps {
            let inputs = StepInputs {
                voltage_pu: Some(0.0),
                ..StepInputs::default()
            };
            let result = dwelling.step(&inputs).expect("a step");
            gas += result.gas_therms_per_hour;
            electric += result.electric_kw;
        }
        (gas, electric)
    };
    let (gas, electric) = gas_burned_without_grid(0.62);
    assert!(gas > 0.0, "the pilot heater burned {gas}");
    assert_eq!(electric, 0.0);
    let (gas, electric) = gas_burned_without_grid(0.75);
    assert_eq!(gas, 0.0);
    assert_eq!(electric, 0.0);
}

#[test]
fn a_dwelling_with_a_gas_generator_matches_ochre_through_outages() {
    let reference = parse(include_str!("data/ochre/dwelling_harness_generator.json"));
    let steps =
        usize::try_from(reference["time"]["steps"].as_u64().expect("steps")).expect("usize");
    let spec = DwellingSpec {
        envelope: None,
        name: "harness".to_owned(),
        time: TimeGrid::new(60, steps),
        equipment: vec![
            EquipmentSpec::Scheduled(ScheduledLoadSpec::new("MELs", EndUse::Other)),
            EquipmentSpec::Scheduled(ScheduledLoadSpec::new("Indoor Lighting", EndUse::Lighting)),
            EquipmentSpec::GasGenerator(common::generator_spec(&reference["generator"])),
        ],
        options: ModelOptions::default(),
    };
    let mut schedule = ScheduleTable::new();
    for (column, values) in reference["schedule"].as_object().expect("a schedule") {
        schedule.insert(column.clone(), numbers(values));
    }
    let mut dwelling = Dwelling::new(&spec, &schedule).expect("a dwelling");
    let order: Vec<&str> = dwelling.equipment().iter().map(Device::name).collect();
    assert_eq!(order, strings(&reference["equipment_order"]));

    let house = &reference["outputs"]["dwelling"];
    let generator = &reference["outputs"]["generator"];
    let column = |table: &Value, key: &str| numbers(&table[key]);
    let total_p = column(house, "Total Electric Power (kW)");
    let total_q = column(house, "Total Reactive Power (kVAR)");
    let total_gas = column(house, "Total Gas Power (therms/hour)");
    let generator_p = column(generator, "electric_kw");
    let generator_gas = column(generator, "gas_therms_per_hour");
    let generator_mode = strings(&generator["mode"]);
    let mut deviation = Deviation::default();
    let (mut carried, mut dark) = (0, 0);
    for step in 0..steps {
        let step_inputs = inputs(&reference, step);
        let result = dwelling.step(&step_inputs).expect("a step");
        deviation.check(result.electric_kw, total_p[step], "total power", step);
        deviation.check(
            result.reactive_kvar,
            total_q[step],
            "total reactive power",
            step,
        );
        deviation.check(
            result.gas_therms_per_hour,
            total_gas[step],
            "total gas",
            step,
        );
        let device = result.equipment.last().expect("the generator");
        assert_eq!(device.end_use, EndUse::GasGenerator);
        assert_eq!(
            device.mode, generator_mode[step],
            "generator mode at step {step}"
        );
        deviation.check(
            device.electric_kw,
            generator_p[step],
            "generator power",
            step,
        );
        deviation.check(
            device.gas_therms_per_hour,
            generator_gas[step],
            "generator gas",
            step,
        );
        if step_inputs.voltage_pu == Some(0.0) {
            if device.electric_kw < 0.0 {
                carried += 1;
            } else {
                dark += 1;
            }
        }
    }
    // Both ways through an outage are compared.
    assert!(
        carried > 20 && dark > 10,
        "{carried} steps carried, {dark} dark"
    );
    deviation.report("dwelling with a gas generator");
}

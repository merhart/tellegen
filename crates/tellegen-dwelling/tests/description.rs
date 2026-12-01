//! The dwelling description as a host writes it in JSON.

use tellegen_dwelling::{Dwelling, DwellingSpec, EndUse, ScheduleTable, StepInputs};

const DESCRIPTION: &str = r#"{
    "time": { "step_s": 60, "steps": 2 },
    "equipment": [
        { "kind": "scheduled", "name": "MELs" },
        { "kind": "scheduled", "name": "Indoor Lighting", "end_use": "lighting" },
        {
            "kind": "electric_resistance_water_heater",
            "tank": { "volume_l": 189.27, "height_m": 1.22, "ua_w_per_k": 2.1 },
            "setpoint_c": 51.67
        }
    ]
}"#;

fn schedule() -> ScheduleTable {
    ScheduleTable::from_json(
        r#"{
            "MELs (kW)": [0.2, 0.3],
            "Indoor Lighting (kW)": [0.0, 0.1],
            "Water Heating (L/min)": [0.0, 6.0],
            "Mains Temperature (C)": [10.0, 10.0],
            "Zone Temperature (C)": [20.0, 20.0]
        }"#,
    )
    .expect("a schedule table")
}

#[test]
fn a_described_dwelling_builds_and_steps() {
    let spec = DwellingSpec::from_json(DESCRIPTION).expect("a description");
    assert!(spec.options.is_ochre());
    let mut dwelling = Dwelling::new(&spec, &schedule()).expect("a dwelling");
    let first = dwelling.step(&StepInputs::default()).expect("a step");
    assert_eq!(first.equipment.len(), 3);
    // The tank starts just under its setpoint, so the heater is off.
    assert_eq!(first.end_use_electric_kw(EndUse::WaterHeating), 0.0);
    assert_eq!(first.power_w(), 200.0);
    let second = dwelling.step(&StepInputs::default()).expect("a step");
    assert!((second.power_w() - 400.0).abs() < 1e-9);
    assert_eq!(
        dwelling
            .step(&StepInputs::default())
            .expect_err("the end")
            .code(),
        "state"
    );
}

#[test]
fn a_description_round_trips_through_json() {
    let spec = DwellingSpec::from_json(DESCRIPTION).expect("a description");
    let text = serde_json::to_string(&spec).expect("JSON");
    assert_eq!(
        DwellingSpec::from_json(&text).expect("the same description"),
        spec
    );
}

#[test]
fn unknown_fields_and_missing_columns_are_refused() {
    let misspelled = DESCRIPTION.replace("setpoint_c", "setpoint");
    assert_eq!(
        DwellingSpec::from_json(&misspelled)
            .expect_err("a misspelled field")
            .code(),
        "invalid_request"
    );
    let spec = DwellingSpec::from_json(DESCRIPTION).expect("a description");
    let mut table = ScheduleTable::new();
    table.insert("MELs (kW)", vec![0.2, 0.3]);
    assert_eq!(
        Dwelling::new(&spec, &table)
            .expect_err("no lighting column")
            .code(),
        "schedule"
    );
    table.insert("Indoor Lighting (kW)", vec![0.0]);
    assert_eq!(
        Dwelling::new(&spec, &table)
            .expect_err("a short column")
            .code(),
        "schedule"
    );
}

#[test]
fn a_battery_in_self_consumption_brings_the_meter_to_zero() {
    let spec = DwellingSpec::from_json(
        r#"{
            "time": { "step_s": 300, "steps": 2 },
            "equipment": [
                { "kind": "battery", "self_consumption_mode": true, "capacity_kwh": 13.5 },
                { "kind": "scheduled", "name": "MELs" }
            ]
        }"#,
    )
    .expect("a description");
    let mut table = ScheduleTable::new();
    table.insert("MELs (kW)", vec![1.2, 0.4]);
    let mut dwelling = Dwelling::new(&spec, &table).expect("a dwelling");
    // Listed first, updated last: the battery sees the load before it acts.
    assert_eq!(dwelling.equipment()[1].name(), "Battery");
    for load_kw in [1.2, 0.4] {
        let step = dwelling.step(&StepInputs::default()).expect("a step");
        assert!(step.power_w().abs() < 1e-9);
        assert!((step.end_use_electric_kw(EndUse::Battery) + load_kw).abs() < 1e-12);
    }
}

#[test]
fn an_electric_vehicle_charges_between_its_arrival_and_departure() {
    let spec = DwellingSpec::from_json(
        r#"{
            "time": { "step_s": 900, "steps": 8 },
            "equipment": [{
                "kind": "electric_vehicle",
                "vehicle_type": "bev",
                "charging_level": "level2",
                "capacity_kwh": 60,
                "events": [{ "start_s": 1800, "end_s": 5400, "start_soc": 0.45 }]
            }]
        }"#,
    )
    .expect("a description");
    let mut dwelling = Dwelling::new(&spec, &ScheduleTable::new()).expect("a dwelling");
    let power: Vec<f64> = (0..8)
        .map(|_| {
            dwelling
                .step(&StepInputs::default())
                .expect("a step")
                .power_w()
        })
        .collect();
    // 60 kWh at 325 Wh per mile is 185 miles: an 11.5 kW charger.
    assert_eq!(
        power,
        [0.0, 0.0, 11500.0, 11500.0, 11500.0, 11500.0, 0.0, 0.0]
    );
}

#[test]
fn pv_offsets_the_load_and_the_inverter_clips_it() {
    let spec = DwellingSpec::from_json(
        r#"{
            "time": { "step_s": 900, "steps": 3 },
            "equipment": [
                { "kind": "scheduled", "name": "MELs", "zip": "none" },
                { "kind": "pv", "capacity_kw": 6.0, "inverter_capacity_kva": 5.0 }
            ]
        }"#,
    )
    .expect("a description");
    let mut table = ScheduleTable::new();
    table.insert("MELs (kW)", vec![1.0, 1.0, 1.0]);
    table.insert("PV (kW)", vec![0.0, -3.0, -5.8]);
    let mut dwelling = Dwelling::new(&spec, &table).expect("a dwelling");
    let power: Vec<f64> = (0..3)
        .map(|_| {
            dwelling
                .step(&StepInputs::default())
                .expect("a step")
                .power_w()
        })
        .collect();
    assert_eq!(power, [1000.0, -2000.0, -4000.0]);
}

#[test]
fn a_heat_pump_water_heater_takes_less_power_than_its_elements() {
    let spec = DwellingSpec::from_json(
        r#"{
            "time": { "step_s": 60, "steps": 30 },
            "equipment": [{
                "kind": "heat_pump_water_heater",
                "tank": { "volume_l": 189.27, "height_m": 1.22, "ua_w_per_k": 2.1,
                          "initial_temperature_c": 40.0 },
                "setpoint_c": 51.67,
                "cop": 3.3
            }]
        }"#,
    )
    .expect("a description");
    let mut table = ScheduleTable::new();
    table.insert("Mains Temperature (C)", vec![10.0; 30]);
    table.insert("Zone Temperature (C)", vec![20.0; 30]);
    table.insert("Zone Wet Bulb Temperature (C)", vec![14.0; 30]);
    let mut dwelling = Dwelling::new(&spec, &table).expect("a dwelling");
    let last = (0..30)
        .map(|_| dwelling.step(&StepInputs::default()).expect("a step"))
        .last()
        .expect("a step");
    // 11.7 K under the setpoint calls the heat pump, not the 4.5 kW elements.
    assert_eq!(last.equipment[0].mode, "Heat Pump On");
    assert!(
        last.power_w() > 300.0 && last.power_w() < 800.0,
        "{} W",
        last.power_w()
    );
}

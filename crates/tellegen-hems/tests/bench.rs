//! The bench on small scenarios whose numbers can be worked out by hand, and
//! on strategies simple enough to know what they must achieve.

use serde_json::Value;
use tellegen_hems::{compare, run, run_json, Action, NoControl, Observation, Scenario};

/// A day in quarter hours: a 1 kW load, a PV arc around noon, a battery on
/// an idle schedule, and a tariff that is cheap at night and dear in the
/// evening.
fn day() -> Scenario {
    let steps = 96;
    let hour = |step: usize| step as f64 / 4.0;
    let pv: Vec<f64> = (0..steps)
        .map(|s| -(4.0 * (std::f64::consts::PI * (hour(s) - 6.0) / 12.0).sin()).max(0.0))
        .collect();
    let price: Vec<f64> = (0..steps)
        .map(|s| match hour(s) {
            h if h < 6.0 => 0.15,
            h if (17.0..21.0).contains(&h) => 0.45,
            _ => 0.30,
        })
        .collect();
    let scenario = serde_json::json!({
        "name": "a day",
        "dwelling": {
            "time": { "step_s": 900, "steps": steps },
            "equipment": [
                { "kind": "scheduled", "name": "MELs", "zip": "none" },
                { "kind": "pv", "capacity_kw": 4.0 },
                { "kind": "battery", "enable_degradation": false }
            ]
        },
        "schedule": { "MELs (kW)": vec![1.0; steps], "PV (kW)": pv },
        "signals": {
            "import_price": price,
            "export_price": vec![0.08; steps],
            "price_horizon_steps": 8
        }
    });
    Scenario::from_json(&scenario.to_string()).expect("a scenario")
}

#[test]
fn metrics_of_a_constant_load_follow_by_hand() {
    let scenario = Scenario::from_json(
        r#"{
            "dwelling": {
                "time": { "step_s": 900, "steps": 4 },
                "equipment": [{ "kind": "scheduled", "name": "MELs", "zip": "none" }]
            },
            "schedule": { "MELs (kW)": [2.0, 2.0, 2.0, 2.0] },
            "signals": { "import_price": [0.2, 0.2, 0.4, 0.4] }
        }"#,
    )
    .expect("a scenario");
    let result = run(&scenario, &mut NoControl).expect("a run");
    let m = &result.metrics;
    // 2 kW for four quarter hours.
    assert!((m.import_kwh - 2.0).abs() < 1e-12);
    assert_eq!(m.export_kwh, 0.0);
    // 0.5 kWh per step at 0.2, 0.2, 0.4 and 0.4.
    assert!((m.cost - 0.6).abs() < 1e-12);
    assert_eq!(m.peak_import_kw, 2.0);
    assert_eq!(m.self_consumption, None);
    assert_eq!(m.self_sufficiency, Some(0.0));
    assert_eq!(result.meter_kw, [2.0; 4]);
}

#[test]
fn an_uncontrolled_day_exports_its_surplus() {
    let result = run(&day(), &mut NoControl).expect("a run");
    let m = &result.metrics;
    // The battery idles, so the meter is load plus PV.
    assert_eq!(m.battery_throughput_kwh, 0.0);
    // Energy balance: load = import + generation - export.
    assert!((m.import_kwh + m.pv_generation_kwh - m.export_kwh - 24.0).abs() < 1e-9);
    let used = m.pv_generation_kwh - m.export_kwh;
    assert!((m.self_consumption.expect("PV") - used / m.pv_generation_kwh).abs() < 1e-12);
    assert!((m.self_sufficiency.expect("load") - used / 24.0).abs() < 1e-12);
    assert!(m.peak_export_kw > 2.9 && m.peak_export_kw <= 3.0);
}

/// Charge from surplus PV, discharge in the dear hours: the kind of rule a
/// strategy under test might start from.
fn rule(observation: &Observation) -> Result<Action, String> {
    let battery = observation
        .devices
        .iter()
        .find(|d| d.name == "Battery")
        .ok_or("no battery")?;
    let storage = battery.storage.ok_or("the battery has a storage view")?;
    // The meter without the battery in the step before, as a guess for this one.
    let net_kw = observation.meter_kw - battery.electric_kw;
    let setpoint = if observation.import_price >= 0.45 {
        storage
            .max_discharge_power_kw
            .ok_or("a battery discharges")?
            .max(-net_kw.max(0.0))
    } else if net_kw < 0.0 {
        (-net_kw).min(storage.max_power_kw)
    } else {
        0.0
    };
    let mut action = Action::new();
    action.insert(
        "Battery".to_owned(),
        tellegen_dwelling::Control {
            p_setpoint_kw: Some(setpoint),
            ..tellegen_dwelling::Control::default()
        },
    );
    Ok(action)
}

#[test]
fn a_rule_that_shifts_pv_into_the_evening_beats_the_baseline() {
    let comparison = compare(&day(), &mut rule).expect("both runs");
    let (base, controlled) = (&comparison.baseline.metrics, &comparison.controlled.metrics);
    assert!(
        controlled.cost < base.cost - 0.5,
        "{} against {}",
        controlled.cost,
        base.cost
    );
    assert!(controlled.export_kwh < base.export_kwh);
    assert!(controlled.self_consumption > base.self_consumption);
    assert!(controlled.battery_throughput_kwh > 5.0);
    // The same PV in both runs.
    assert!((controlled.pv_generation_kwh - base.pv_generation_kwh).abs() < 1e-9);
}

#[test]
fn a_strategy_sees_the_step_before_and_the_prices_ahead() {
    let scenario = day();
    let mut seen: Vec<Observation> = Vec::new();
    let mut watcher = |observation: &Observation| -> Result<Action, String> {
        seen.push(observation.clone());
        Ok(Action::new())
    };
    let result = run(&scenario, &mut watcher).expect("a run");
    assert_eq!(seen.len(), 96);
    assert_eq!(seen[0].meter_kw, 0.0);
    for (step, observation) in seen.iter().enumerate() {
        assert_eq!(observation.step, step);
        assert_eq!(observation.second_of_day as usize, step * 900);
        if step > 0 {
            assert_eq!(observation.meter_kw, result.meter_kw[step - 1]);
        }
        assert_eq!(observation.import_price_ahead.len(), 8.min(95 - step));
    }
    // 05:45 sees the price rise at 06:00.
    assert_eq!(seen[23].import_price, 0.15);
    assert_eq!(seen[23].import_price_ahead[0], 0.30);
    let names: Vec<&str> = seen[0].devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["MELs", "PV", "Battery"]);
    assert!(seen[0].devices[0].storage.is_none());
    assert_eq!(
        seen[0].devices[2].storage.expect("a battery").energy_kwh,
        5.0
    );
}

#[test]
fn a_strategy_in_another_language_talks_json() {
    let scenario = serde_json::to_string(&day()).expect("JSON");
    let mut steps = 0;
    let mut decide = |observation: &str| -> Result<String, String> {
        let observation: Value = serde_json::from_str(observation).map_err(|e| e.to_string())?;
        steps += 1;
        // Charge at 1 kW through the cheap hours.
        let power = if observation["import_price"].as_f64() == Some(0.15) {
            1.0
        } else {
            0.0
        };
        Ok(format!(
            r#"{{ "Battery": {{ "p_setpoint_kw": {power} }} }}"#
        ))
    };
    let comparison: Value =
        serde_json::from_str(&run_json(&scenario, &mut decide).expect("both runs")).expect("JSON");
    assert_eq!(steps, 96);
    assert_eq!(comparison["scenario"], "a day");
    let throughput = comparison["controlled"]["metrics"]["battery_throughput_kwh"]
        .as_f64()
        .expect("a number");
    assert!(throughput > 4.0, "{throughput} kWh");
    assert_eq!(
        comparison["baseline"]["metrics"]["battery_throughput_kwh"],
        0.0
    );
    assert_eq!(
        comparison["controlled"]["meter_kw"]
            .as_array()
            .expect("a trace")
            .len(),
        96
    );
}

#[test]
fn what_a_strategy_gets_wrong_is_reported_with_the_step() {
    let scenario = day();
    let mut unknown = |_: &Observation| -> Result<Action, String> {
        let mut action = Action::new();
        action.insert(
            "Heat Pump".to_owned(),
            tellegen_dwelling::Control::default(),
        );
        Ok(action)
    };
    let error = run(&scenario, &mut unknown).expect_err("an unknown device");
    assert_eq!(error.code(), "controller");
    assert!(error.to_string().contains("step 0") && error.to_string().contains("Heat Pump"));

    let text = serde_json::to_string(&scenario).expect("JSON");
    let mut misspelled = |_: &str| Ok(r#"{ "Battery": { "p_setpoint": 1.0 } }"#.to_owned());
    assert_eq!(
        run_json(&text, &mut misspelled)
            .expect_err("a misspelled field")
            .code(),
        "controller"
    );
    let mut failing = |observation: &Observation| -> Result<Action, String> {
        if observation.step == 3 {
            Err("gave up".to_owned())
        } else {
            Ok(Action::new())
        }
    };
    assert!(run(&scenario, &mut failing)
        .expect_err("a failure")
        .to_string()
        .contains("step 3: gave up"));

    let mut short = scenario.clone();
    short.signals.import_price.pop();
    assert_eq!(
        run(&short, &mut NoControl)
            .expect_err("a short signal")
            .code(),
        "scenario"
    );
}

#[test]
fn a_dead_grid_is_counted_as_islanded_or_dark() {
    let mut scenario = day();
    scenario.signals.voltage_pu = vec![1.0; 96];
    // Two hours in the evening, after the PV has gone.
    for step in 80..88 {
        scenario.signals.voltage_pu[step] = 0.0;
    }
    // Idle battery: the house cannot carry itself and goes dark.
    let dark = run(&scenario, &mut NoControl).expect("a run").metrics;
    assert_eq!((dark.islanded_steps, dark.dark_steps), (0, 8));
    // A battery that follows the net power carries the house. Around noon
    // it could not: once it is full nothing takes up the PV surplus, which
    // the dwelling does not curtail on its own.
    let mut follow = |_: &Observation| -> Result<Action, String> {
        let mut action = Action::new();
        action.insert(
            "Battery".to_owned(),
            tellegen_dwelling::Control {
                self_consumption_mode: Some(true),
                ..tellegen_dwelling::Control::default()
            },
        );
        Ok(action)
    };
    let carried = run(&scenario, &mut follow).expect("a run").metrics;
    assert_eq!((carried.islanded_steps, carried.dark_steps), (8, 0));
}

/// A winter day in quarter hours for a small house: one room behind an
/// insulated wall, an electric furnace that holds 20 degrees C, and a tariff
/// that is dear in the evening.
fn winter_house() -> Scenario {
    let steps = 96;
    let price: Vec<f64> = (0..steps)
        .map(|s| if (68..84).contains(&s) { 0.45 } else { 0.25 })
        .collect();
    let scenario = serde_json::json!({
        "name": "a winter day",
        "dwelling": {
            "time": { "step_s": 900, "steps": steps },
            "envelope": {
                "zones": [{
                    "name": "indoor", "volume_m3": 300.0,
                    "infiltration_method": "ach", "air_changes_per_hour": 0.4
                }],
                "boundaries": [{
                    "name": "Exterior Wall", "label": "EW", "area_m2": [60.0, 60.0, 60.0, 60.0],
                    "azimuth_deg": [0.0, 90.0, 180.0, 270.0],
                    "exterior_zone_label": "EXT", "interior_zone_label": "LIV",
                    "resistances": [0.1065, 0.11, 1.786, 0.07923],
                    "capacitances": [1.768284196, 7.905278413, 22.7328606, 8.51861898]
                }],
                "initial_indoor_temperature_c": 20.0
            },
            "equipment": [
                { "kind": "scheduled", "name": "MELs", "zip": "none", "sensible_gain_fraction": 0.9 },
                {
                    "kind": "hvac", "device": "electric_furnace", "zip": "none",
                    "capacity_w": [12000.0], "eir": [1.0], "rated_auxiliary_power_w": 200.0
                }
            ]
        },
        "schedule": {
            "MELs (kW)": vec![0.4; steps],
            "Ambient Dry Bulb (C)": vec![-2.0; steps],
            "Ambient Humidity Ratio (-)": vec![0.002; steps],
            "HVAC Heating Setpoint (C)": vec![20.0; steps]
        },
        "signals": { "import_price": price, "price_horizon_steps": 8 }
    });
    Scenario::from_json(&scenario.to_string()).expect("a scenario")
}

#[test]
fn a_house_holds_its_setpoint_without_control() {
    let result = run(&winter_house(), &mut NoControl).expect("a run");
    let m = &result.metrics;
    // The furnace has ideal capacity: the room stays at the setpoint.
    assert!(m.cold_degree_hours < 1e-6, "{} K h", m.cold_degree_hours);
    assert_eq!(m.warm_degree_hours, 0.0);
    // Losing heat at 22 K below the room for a day takes tens of kWh.
    assert!(
        m.import_kwh > 20.0 && m.import_kwh < 200.0,
        "{} kWh",
        m.import_kwh
    );
}

/// Preheat before the dear hours, then let the room cool through them.
fn setback(observation: &Observation) -> Result<Action, String> {
    assert!(observation.indoor_temperature_c.is_some());
    let dear = observation.import_price > 0.4;
    let dear_ahead = observation
        .import_price_ahead
        .iter()
        .take(4)
        .any(|p| *p > 0.4);
    let setpoint = if dear {
        18.0
    } else if dear_ahead {
        21.5
    } else {
        return Ok(Action::new());
    };
    let mut action = Action::new();
    action.insert(
        "HVAC Heating".to_owned(),
        serde_json::from_value(serde_json::json!({ "setpoint_c": setpoint }))
            .map_err(|e| e.to_string())?,
    );
    Ok(action)
}

#[test]
fn a_setback_trades_comfort_for_cost_and_the_bench_shows_both() {
    let comparison = compare(&winter_house(), &mut setback).expect("a comparison");
    let (base, rule) = (&comparison.baseline.metrics, &comparison.controlled.metrics);
    println!(
        "setback: cost {:.2} against {:.2}, {:.1} against {:.1} kWh, {:.2} K h cold",
        rule.cost, base.cost, rule.import_kwh, base.import_kwh, rule.cold_degree_hours
    );
    assert!(rule.cost < base.cost, "{} against {}", rule.cost, base.cost);
    // Against the schedule's setpoint the room was cold for a while.
    assert!(
        rule.cold_degree_hours > 1.0,
        "{} K h",
        rule.cold_degree_hours
    );
    assert!(
        rule.cold_degree_hours < 10.0,
        "{} K h",
        rule.cold_degree_hours
    );
}

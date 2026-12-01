//! Heating and cooling equipment compared with OCHRE's: each device alone
//! with the envelope of a sample building in Denver weather, as OCHRE runs
//! a device that holds an envelope. Furnaces, boilers, baseboards, air
//! conditioners and heat pumps, behind a thermostat and with ideal
//! capacity, with one, two and four speeds, and with control signals.

mod common;

use common::{
    check_row, control, envelope_spec, hvac_spec, parse, schedule_table, strings, Deviation,
};
use serde_json::Value;
use tellegen_dwelling::envelope::{Envelope, ZoneName};
use tellegen_dwelling::{Control, Hvac, ModelOptions, TimeGrid};

/// Agreement required, relative to the larger of 1 and the reference. A run
/// is up to 240 steps of envelope and device, each step feeding the next.
const TOLERANCE: f64 = 1e-10;
/// Capacities and heat gains in W are compared relative to 1 kW.
const HEAT_SCALE_W: f64 = 1000.0;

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
        hvac.update_inputs().unwrap_or_else(fail);
        hvac.update_model(&mut envelope, 1.0, Some(&signal))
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

/// Every row of OCHRE's multi-speed table, looked up as `DynamicHVAC` does,
/// gives the capacity, EIR and SHR per speed of the device OCHRE builds.
#[test]
fn multispeed_ratings_match_the_devices_ochre_builds() {
    let reference = parse(include_str!("data/ochre/hvac_multispeed.json"));
    let rows = reference["rows"].as_array().expect("rows");
    let mut deviation = Deviation::within(1e-13);
    for (index, row) in rows.iter().enumerate() {
        let name = row["name"].as_str().expect("a name");
        let efficiency = row["rated_efficiency"].as_str().expect("an efficiency");
        let n_speeds = usize::try_from(row["n_speeds"].as_u64().expect("speeds")).expect("usize");
        let mut spec = common::hvac_spec(&serde_json::json!({
            "kind": name, "capacity_w": [1.0], "eir": [1.0], "shr": null,
            "rated_auxiliary_power_w": 0.0, "minimum_capacity_w": 0.0,
            "conditioned_space_fraction": 1.0, "duct_dse": 1.0, "duct_zone": null,
            "basement_airflow_ratio": 0.0, "deadband_k": 1.0, "deadband_offset": 0.2,
            "use_ideal_capacity": true, "minimum_on_time_min": 0.0, "minimum_off_time_min": 0.0,
            "two_speed_control": null, "minimum_low_time_min": 5.0, "minimum_high_time_min": 5.0,
            "startup_capacity_degradation": 0.0, "disable_biquadratics": false,
            "disable_part_load_factor": false, "backup": null
        }));
        spec.set_multispeed(
            row["rated_capacity_w"].as_f64().expect("a capacity"),
            efficiency,
            n_speeds,
        )
        .unwrap_or_else(|e| panic!("{name} {efficiency}: {e}"));
        let what = format!("{name} {efficiency}");
        let compare = |deviation: &mut Deviation, here: &[f64], key: &str| {
            let expected = common::numbers(&row[key]);
            assert_eq!(here.len(), expected.len(), "{what} {key}");
            for (here, expected) in here.iter().zip(&expected) {
                deviation.check(*here, *expected, key, index);
            }
        };
        compare(&mut deviation, &spec.capacity_w, "capacity_w");
        compare(&mut deviation, &spec.eir, "eir");
        compare(&mut deviation, spec.shr.as_deref().expect("SHRs"), "shr");
    }
    assert!(rows.len() > 30, "{} rows", rows.len());
    // A device the table does not hold is refused, as OCHRE refuses it.
    let missing = tellegen_dwelling::multispeed_ratings(
        tellegen_dwelling::HvacKind::AirConditioner,
        "17.0 SEER",
        2,
    );
    assert!(missing.is_err());
    deviation.report("multi-speed ratings");
}

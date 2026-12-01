//! Water tank models compared with OCHRE at every time step: node
//! temperatures, the water and heat delivered, unmet load and heat loss, with
//! scheduled draws and heat injected by node.

mod common;

use common::{numbers, parse, Deviation};
use serde_json::Value;
use tellegen_dwelling::model::water::{
    DEFAULT_DEADBAND_K, DEFAULT_SETPOINT_C, DEFAULT_TEMPERED_DRAW_C,
};
use tellegen_dwelling::model::{StratifiedWaterModel, TankLoss, WaterInputs, WaterTank};

/// Agreement required of the discrete matrices, relative to their largest
/// entry, as for the RC models in `ochre_models.rs`.
const DISCRETE: f64 = 1e-11;
/// Agreement required of temperatures, in relative terms.
const TEMPERATURE: f64 = 1e-10;
/// Agreement required of heat flows in W, relative to the larger of 1 W and
/// the reference. The heat loss is a small difference of large terms, the
/// tank's change in stored heat among them, so it carries the temperature
/// differences multiplied by the tank's heat capacity over the time step.
const HEAT: f64 = 1e-8;

fn tank(model: &Value) -> WaterTank {
    let properties = &model["properties"];
    let property = |key: &str| properties.get(key).and_then(Value::as_f64);
    let loss = match property("Heat Transfer Coefficient (W/m^2/K)") {
        Some(u) => TankLoss::Coefficient(u),
        None => TankLoss::Ua(property("UA (W/K)").expect("a loss property")),
    };
    WaterTank {
        volume_l: property("Tank Volume (L)").expect("volume"),
        height_m: property("Tank Height (m)").expect("height"),
        loss,
        volume_fractions: numbers(&model["volume_fractions"]),
        initial_temperature_c: model["initial_states"][0].as_f64().expect("initial"),
        tempered_draw_temperature_c: model["tempered_draw_temp"].as_f64().expect("tempered"),
    }
}

fn compare_matrix(actual: &tellegen_dwelling::model::Matrix, expected: &Value, what: &str) -> f64 {
    let rows: Vec<Vec<f64>> = expected
        .as_array()
        .expect("rows")
        .iter()
        .map(numbers)
        .collect();
    let scale = rows
        .iter()
        .flatten()
        .fold(0.0_f64, |max, v| max.max(v.abs()));
    let mut deviation = Deviation::within(DISCRETE);
    for (i, row) in rows.iter().enumerate() {
        for (j, value) in row.iter().enumerate() {
            deviation.check_scaled(actual[(i, j)], *value, scale, what, i * row.len() + j);
        }
    }
    deviation.max()
}

#[test]
fn ochres_default_temperatures() {
    let reference = parse(include_str!("data/ochre/water_tanks.json"));
    let models = reference["models"].as_array().expect("models");
    // The first tank was built without stating a temperature.
    let first = &models[0];
    assert_eq!(
        first["tempered_draw_temp"].as_f64(),
        Some(DEFAULT_TEMPERED_DRAW_C)
    );
    assert_eq!(
        first["initial_states"][0].as_f64(),
        Some(WaterTank::initial_temperature_below(
            DEFAULT_SETPOINT_C,
            DEFAULT_DEADBAND_K
        ))
    );
}

#[test]
fn water_tanks_match_ochre_at_every_step() {
    let reference = parse(include_str!("data/ochre/water_tanks.json"));
    for model in reference["models"].as_array().expect("models") {
        let name = model["name"].as_str().expect("name");
        let step_s = model["step_s"].as_f64().expect("step_s");
        let mut water = StratifiedWaterModel::new(&tank(model), step_s).expect("the tank builds");

        let fractions = numbers(&model["volume_fractions"]);
        assert_eq!(water.n_nodes(), fractions.len(), "{name}");
        let mut temperature = Deviation::within(TEMPERATURE);
        let mut heat = Deviation::within(HEAT);
        for (i, c) in numbers(&model["capacitances"]).iter().enumerate() {
            temperature.check(water.rc().capacitances()[i], *c, "capacitance", i);
        }
        let matrices = compare_matrix(water.rc().state_space().a(), &model["A"], "A").max(
            compare_matrix(water.rc().state_space().b(), &model["B"], "B"),
        );

        let schedule = |key: &str| numbers(&model["schedule"][key]);
        let tempered = schedule("Water Heating (L/min)");
        let washer = schedule("Clothes Washer (L/min)");
        let dishwasher = schedule("Dishwasher (L/min)");
        let mains = schedule("Mains Temperature (C)");
        let zone = schedule("Zone Temperature (C)");
        let output = |key: &str| numbers(&model["outputs"][key]);
        let draw_total = output("draw_total");
        let h_delivered = output("h_delivered");
        let h_injections = output("h_injections");
        let h_loss = output("h_loss");
        let h_unmet_load = output("h_unmet_load");
        let outlet_temp = output("outlet_temp");
        let average_temp = output("average_temp");

        for step in 0..tempered.len() {
            water.update_inputs(&WaterInputs {
                water_heating_l_per_min: tempered[step],
                clothes_washer_l_per_min: washer[step],
                dishwasher_l_per_min: dishwasher[step],
                mains_temperature_c: mains[step],
                zone_temperature_c: zone[step],
            });
            let injections = &model["heat_injections"][step];
            let injections = (!injections.is_null()).then(|| numbers(injections));
            water
                .update_model(injections.as_deref())
                .expect("the tank advances");

            let expected = numbers(&model["next_states"][step]);
            for (i, value) in expected.iter().enumerate() {
                temperature.check(
                    water.next_temperatures()[i],
                    *value,
                    "node temperature",
                    step,
                );
            }
            temperature.check(
                water.outlet_temperature_c(),
                outlet_temp[step],
                "outlet",
                step,
            );
            temperature.check(
                water.average_temperature_c(),
                average_temp[step],
                "average",
                step,
            );
            temperature.check(water.draw_total_l_per_min(), draw_total[step], "draw", step);
            heat.check(
                water.heat_delivered_w(),
                h_delivered[step],
                "heat delivered",
                step,
            );
            heat.check(
                water.heat_injected_w(),
                h_injections[step],
                "heat injected",
                step,
            );
            heat.check(water.heat_loss_w(), h_loss[step], "heat loss", step);
            heat.check(water.unmet_load_w(), h_unmet_load[step], "unmet load", step);
            assert_eq!(water.update_results().expect("temperatures in range"), None);
        }
        println!(
            "{name}: matrices {matrices:e}, temperatures {:e}, heat flows {:e}, {} steps mixed in OCHRE",
            temperature.max(),
            heat.max(),
            model["inversion_mixing_steps"]
        );
    }
}

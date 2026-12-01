//! The psychrometric functions and the zone humidity model compared with
//! PsychroLib and OCHRE's `HumidityModel`.

mod common;

use common::{numbers, parse, Deviation};
use tellegen_dwelling::model::{psychro, HumidityModel};

/// Agreement required of the direct formulas, relative to the larger of 1
/// and the reference.
const DIRECT: f64 = 1e-13;
/// Agreement required of the wet bulb temperature. Both sides find it by
/// bisection to 0.001 K from the same start, so they take the same steps.
const WET_BULB: f64 = 1e-12;

#[test]
fn psychrometric_functions_match_psychrolib() {
    let reference = parse(include_str!("data/ochre/humidity.json"));
    let mut direct = Deviation::within(DIRECT);
    let mut wet_bulb = Deviation::within(WET_BULB);
    for (i, point) in reference["points"]
        .as_array()
        .expect("points")
        .iter()
        .enumerate()
    {
        let value = |key: &str| point[key].as_f64().expect("a number");
        let (t, rh, pressure) = (value("t"), value("rh"), value("pressure"));
        direct.check_scaled(
            psychro::sat_vap_pres(t).expect("in range"),
            value("sat_vap_pres"),
            value("sat_vap_pres"),
            "saturation pressure",
            i,
        );
        let w = psychro::hum_ratio_from_rel_hum(t, rh, pressure).expect("in range");
        direct.check_scaled(
            w,
            value("hum_ratio"),
            value("hum_ratio"),
            "humidity ratio",
            i,
        );
        let w = value("hum_ratio");
        direct.check(
            psychro::rel_hum_from_hum_ratio(t, w, pressure).expect("in range"),
            value("rel_hum"),
            "relative humidity",
            i,
        );
        direct.check(
            psychro::moist_air_density(t, w, pressure).expect("in range"),
            value("density"),
            "density",
            i,
        );
        wet_bulb.check(
            psychro::t_wet_bulb_from_hum_ratio(t, w, pressure).expect("in range"),
            value("wet_bulb"),
            "wet bulb",
            i,
        );
    }
    println!(
        "points: direct {:e}, wet bulb {:e}",
        direct.max(),
        wet_bulb.max()
    );
    assert!(psychro::sat_vap_pres(250.0).is_err());
    assert!(psychro::rel_hum_from_hum_ratio(20.0, -0.001, 101_325.0).is_err());
}

#[test]
fn zone_humidity_matches_ochre_at_every_step() {
    let reference = parse(include_str!("data/ochre/humidity.json"));
    for model in reference["models"].as_array().expect("models") {
        let name = model["name"].as_str().expect("name");
        let value = |key: &str| model[key].as_f64().expect("a number");
        let mut humidity = HumidityModel::new(
            value("step_s"),
            value("volume"),
            value("humidity_ratio"),
            value("pressure_kpa"),
            value("t_zone"),
        )
        .expect("the zone builds");
        let mut deviation = Deviation::within(WET_BULB);
        deviation.check(
            humidity.max_latent_flow_m3_per_s(),
            value("max_latent_flow"),
            "flow",
            0,
        );
        let state = |h: &HumidityModel| {
            [
                h.humidity_ratio(),
                h.relative_humidity(),
                h.density(),
                h.wet_bulb_c().expect("a wet bulb"),
            ]
        };
        for (here, expected) in state(&humidity).iter().zip(numbers(&model["initial"])) {
            deviation.check(*here, expected, "initial state", 0);
        }
        let gains = numbers(&model["latent_gains"]);
        let temps = numbers(&model["t_indoor"]);
        let out = &model["outputs"];
        let columns = ["w", "rh", "density", "wet_bulb"].map(|key| numbers(&out[key]));
        for step in 0..gains.len() {
            humidity.latent_gains_w = gains[step];
            humidity.update(temps[step]).expect("in range");
            for (here, column) in state(&humidity).iter().zip(&columns) {
                deviation.check(*here, column[step], "state", step);
            }
        }
        println!("{name}: largest relative deviation {:e}", deviation.max());
    }
}

//! The cooling coil functions compared with OCHRE's, and the psychrometric
//! functions they add with PsychroLib's: enthalpy and dew point of 72 states
//! of air, the bypass and Ao factor of 45 coils at rated conditions, and the
//! sensible heat ratio at 402 operating points.

mod common;

use common::{numbers, parse, Deviation};
use serde_json::Value;
use tellegen_dwelling::model::{coil, psychro};
use tellegen_dwelling::DwellingError;

/// Agreement required, relative to the larger of 1 and the reference. The
/// functions iterate, with the same steps and stopping rules as OCHRE's.
const TOLERANCE: f64 = 1e-12;

/// Compare a result with OCHRE's, where a null stands for a refused state.
fn check(
    deviation: &mut Deviation,
    here: Result<f64, DwellingError>,
    expected: &Value,
    what: &str,
    row: usize,
) {
    match (here, expected.as_f64()) {
        (Ok(here), Some(expected)) => deviation.check(here, expected, what, row),
        (Err(_), None) => {}
        (here, expected) => panic!("{what} at {row}: {here:?} here, {expected:?} in OCHRE"),
    }
}

#[test]
fn psychrometric_functions_of_the_coil_match_psychrolib() {
    let reference = parse(include_str!("data/ochre/coil.json"));
    let mut deviation = Deviation::within(TOLERANCE);
    let states = reference["air_states"].as_array().expect("states");
    for (row, state) in states.iter().enumerate() {
        let value = |key: &str| state[key].as_f64().expect("a number");
        let (t, w, pressure) = (value("t"), value("w"), value("pressure"));
        let enthalpy = psychro::moist_air_enthalpy(t, w);
        check(
            &mut deviation,
            enthalpy.clone(),
            &state["enthalpy"],
            "enthalpy",
            row,
        );
        let enthalpy = enthalpy.expect("an enthalpy");
        check(
            &mut deviation,
            psychro::t_dew_point_from_hum_ratio(t, w, pressure),
            &state["dew_point"],
            "dew point",
            row,
        );
        deviation.check(
            psychro::hum_ratio_from_enthalpy_and_t_dry_bulb(enthalpy, t),
            value("w_from_enthalpy"),
            "humidity ratio from enthalpy",
            row,
        );
        check(
            &mut deviation,
            psychro::t_dry_bulb_from_enthalpy_and_hum_ratio(enthalpy, w),
            &state["t_from_enthalpy"],
            "temperature from enthalpy",
            row,
        );
        let below = [0.0, 2.5, 7.0, -1.0];
        for (below, expected) in below
            .iter()
            .zip(state["w_from_wet_bulb"].as_array().expect("a list"))
        {
            check(
                &mut deviation,
                psychro::hum_ratio_from_t_wet_bulb(t, t - below, pressure),
                expected,
                "humidity ratio from wet bulb",
                row,
            );
        }
    }
    deviation.report("coil psychrometrics");
}

#[test]
fn coil_factors_and_sensible_heat_ratio_match_ochre() {
    let reference = parse(include_str!("data/ochre/coil.json"));
    let mut deviation = Deviation::within(TOLERANCE);
    for (row, coil) in reference["rated"]
        .as_array()
        .expect("coils")
        .iter()
        .enumerate()
    {
        let [t, w, pressure, capacity, flow, shr]: [f64; 6] =
            numbers(&coil["args"]).try_into().expect("six arguments");
        check(
            &mut deviation,
            coil::mass_flow_rate(t, w, pressure, flow),
            &coil["mass_flow_rate"],
            "mass flow rate",
            row,
        );
        check(
            &mut deviation,
            coil::bypass_factor(t, w, pressure, capacity, flow, shr),
            &coil["bypass_factor"],
            "bypass factor",
            row,
        );
        check(
            &mut deviation,
            coil::ao_factor(t, w, pressure, capacity, flow, shr),
            &coil["ao_factor"],
            "Ao factor",
            row,
        );
    }
    let points = reference["shr"].as_array().expect("points");
    let mut latent = 0;
    for (row, point) in points.iter().enumerate() {
        let [t, w, pressure, capacity, flow, ao]: [f64; 6] =
            numbers(&point["args"]).try_into().expect("six arguments");
        let shr = coil::sensible_heat_ratio(t, w, pressure, capacity, flow, ao);
        latent += usize::from(matches!(shr, Ok(shr) if shr < 1.0));
        check(
            &mut deviation,
            shr,
            &point["shr"],
            "sensible heat ratio",
            row,
        );
    }
    // The comparison is of little worth if the coil never dries the air.
    assert!(
        latent > points.len() / 2,
        "{latent} of {} points dry the air",
        points.len()
    );
    deviation.report("coil factors and sensible heat ratio");
}

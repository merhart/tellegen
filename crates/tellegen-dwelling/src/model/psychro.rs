//! Properties of moist air: the few psychrometric functions the dwelling
//! models need, in SI units (degrees C, kg of water per kg of dry air, Pa).
//!
//! Translated from PsychroLib 2.5.0
//! (<https://github.com/psychrometrics/psychrolib>, MIT, Copyright (c)
//! 2018-2020 The PsychroLib Contributors; `licenses/PsychroLib-LICENSE`),
//! which OCHRE calls. The equations and coefficients are those of the 2017
//! ASHRAE Handbook of Fundamentals, chapter 1.

use std::sync::OnceLock;

use crate::error::DwellingError;
use crate::model::power::{cube, fourth};

/// Gas constant of dry air in J/kg-K.
const R_DA: f64 = 287.042;
/// The least humidity ratio the functions work with.
const MIN_HUM_RATIO: f64 = 1e-7;
const FREEZING_POINT_WATER_C: f64 = 0.0;
const TRIPLE_POINT_WATER_C: f64 = 0.01;
const KELVIN: f64 = 273.15;
/// How close the iterations for dew point and wet bulb come, in K.
const TOLERANCE_K: f64 = 0.001;
const MAX_ITERATIONS: usize = 100;
/// The dry bulb temperatures the saturation pressure is defined for.
const BOUNDS_C: (f64, f64) = (-100.0, 200.0);

fn out_of_range(message: impl Into<String>) -> DwellingError {
    DwellingError::Numerical(message.into())
}

/// `GetSatVapPres`: saturation vapor pressure in Pa over ice or water.
pub fn sat_vap_pres(t_dry_bulb: f64) -> Result<f64, DwellingError> {
    if !(BOUNDS_C.0..=BOUNDS_C.1).contains(&t_dry_bulb) {
        return Err(out_of_range(format!(
            "dry bulb temperature of {t_dry_bulb} C is outside -100 to 200 C"
        )));
    }
    let t = t_dry_bulb + KELVIN;
    let ln_pws = if t_dry_bulb <= TRIPLE_POINT_WATER_C {
        -5.6745359E+03 / t + 6.3925247 - 9.677843E-03 * t
            + 6.2215701E-07 * t.powf(2.0)
            + 2.0747825E-09 * cube(t)
            - 9.484024E-13 * fourth(t)
            + 4.1635019 * t.ln()
    } else {
        -5.8002206E+03 / t + 1.3914993 - 4.8640239E-02 * t + 4.1764768E-05 * t.powf(2.0)
            - 1.4452093E-08 * cube(t)
            + 6.5459673 * t.ln()
    };
    Ok(ln_pws.exp())
}

/// `dLnPws_`: derivative of the logarithm of the saturation pressure.
fn d_ln_pws(t_dry_bulb: f64) -> f64 {
    let t = t_dry_bulb + KELVIN;
    if t_dry_bulb <= TRIPLE_POINT_WATER_C {
        5.6745359E+03 / t.powf(2.0) - 9.677843E-03
            + 2.0 * 6.2215701E-07 * t
            + 3.0 * 2.0747825E-09 * t.powf(2.0)
            - 4.0 * 9.484024E-13 * cube(t)
            + 4.1635019 / t
    } else {
        5.8002206E+03 / t.powf(2.0) - 4.8640239E-02 + 2.0 * 4.1764768E-05 * t
            - 3.0 * 1.4452093E-08 * t.powf(2.0)
            + 6.5459673 / t
    }
}

fn vap_pres_from_hum_ratio(hum_ratio: f64, pressure: f64) -> f64 {
    let bounded = hum_ratio.max(MIN_HUM_RATIO);
    pressure * bounded / (0.621945 + bounded)
}

fn check_hum_ratio(hum_ratio: f64) -> Result<(), DwellingError> {
    if hum_ratio < 0.0 {
        Err(out_of_range(format!(
            "humidity ratio of {hum_ratio} is negative"
        )))
    } else {
        Ok(())
    }
}

/// `GetRelHumFromHumRatio`: relative humidity as a fraction.
pub fn rel_hum_from_hum_ratio(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure: f64,
) -> Result<f64, DwellingError> {
    check_hum_ratio(hum_ratio)?;
    Ok(vap_pres_from_hum_ratio(hum_ratio, pressure) / sat_vap_pres(t_dry_bulb)?)
}

/// `GetHumRatioFromRelHum`.
pub fn hum_ratio_from_rel_hum(
    t_dry_bulb: f64,
    rel_hum: f64,
    pressure: f64,
) -> Result<f64, DwellingError> {
    if !(0.0..=1.0).contains(&rel_hum) {
        return Err(out_of_range(format!(
            "relative humidity of {rel_hum} is outside 0 to 1"
        )));
    }
    let vap_pres = rel_hum * sat_vap_pres(t_dry_bulb)?;
    Ok((0.621945 * vap_pres / (pressure - vap_pres)).max(MIN_HUM_RATIO))
}

/// `GetMoistAirDensity` in kg/m^3.
pub fn moist_air_density(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure: f64,
) -> Result<f64, DwellingError> {
    check_hum_ratio(hum_ratio)?;
    let bounded = hum_ratio.max(MIN_HUM_RATIO);
    let volume = R_DA * (t_dry_bulb + KELVIN) * (1.0 + 1.607858 * bounded) / pressure;
    Ok((1.0 + bounded) / volume)
}

/// `GetSatHumRatio`.
fn sat_hum_ratio(t_dry_bulb: f64, pressure: f64) -> Result<f64, DwellingError> {
    let sat = sat_vap_pres(t_dry_bulb)?;
    Ok((0.621945 * sat / (pressure - sat)).max(MIN_HUM_RATIO))
}

/// `GetHumRatioFromTWetBulb`: humidity ratio of air at a dry and a wet bulb
/// temperature in degrees C and a pressure in Pa. PsychroLib refuses a wet
/// bulb above the dry bulb; so does the public `hum_ratio_from_t_wet_bulb`.
fn hum_ratio_from_t_wet_bulb_unchecked(
    t_dry_bulb: f64,
    t_wet_bulb: f64,
    pressure: f64,
) -> Result<f64, DwellingError> {
    let ws_star = sat_hum_ratio(t_wet_bulb, pressure)?;
    let hum_ratio = if t_wet_bulb >= FREEZING_POINT_WATER_C {
        ((2501. - 2.326 * t_wet_bulb) * ws_star - 1.006 * (t_dry_bulb - t_wet_bulb))
            / (2501. + 1.86 * t_dry_bulb - 4.186 * t_wet_bulb)
    } else {
        ((2830. - 0.24 * t_wet_bulb) * ws_star - 1.006 * (t_dry_bulb - t_wet_bulb))
            / (2830. + 1.86 * t_dry_bulb - 2.1 * t_wet_bulb)
    };
    Ok(hum_ratio.max(MIN_HUM_RATIO))
}

/// The saturation pressures at the ends of the equations' range, which
/// every dew point is checked against. They are worked out once.
fn vap_pres_bounds() -> Result<(f64, f64), DwellingError> {
    static BOUNDS: OnceLock<(f64, f64)> = OnceLock::new();
    if let Some(bounds) = BOUNDS.get() {
        return Ok(*bounds);
    }
    let bounds = (sat_vap_pres(BOUNDS_C.0)?, sat_vap_pres(BOUNDS_C.1)?);
    Ok(*BOUNDS.get_or_init(|| bounds))
}

/// `GetTDewPointFromVapPres`: Newton's method on the logarithm of the
/// saturation pressure, started at the dry bulb temperature.
fn t_dew_point_from_vap_pres(t_dry_bulb: f64, vap_pres: f64) -> Result<f64, DwellingError> {
    let (lowest, highest) = vap_pres_bounds()?;
    if vap_pres < lowest || vap_pres > highest {
        return Err(out_of_range(format!(
            "vapor pressure of {vap_pres} Pa is outside the range of the equations"
        )));
    }
    let ln_vp = vap_pres.ln();
    let mut t_dew_point = t_dry_bulb;
    for _ in 0..=MAX_ITERATIONS {
        let previous = t_dew_point;
        let ln_vp_iter = sat_vap_pres(previous)?.ln();
        t_dew_point = (previous - (ln_vp_iter - ln_vp) / d_ln_pws(previous))
            .max(BOUNDS_C.0)
            .min(BOUNDS_C.1);
        if (t_dew_point - previous).abs() <= TOLERANCE_K {
            return Ok(t_dew_point.min(t_dry_bulb));
        }
    }
    Err(out_of_range("the dew point iteration did not converge"))
}

/// `GetTWetBulbFromHumRatio`: bisection between the dew point and the dry
/// bulb temperature.
pub fn t_wet_bulb_from_hum_ratio(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure: f64,
) -> Result<f64, DwellingError> {
    check_hum_ratio(hum_ratio)?;
    let bounded = hum_ratio.max(MIN_HUM_RATIO);
    let dew_point =
        t_dew_point_from_vap_pres(t_dry_bulb, vap_pres_from_hum_ratio(bounded, pressure))?;
    let (mut sup, mut inf) = (t_dry_bulb, dew_point);
    let mut t_wet_bulb = (inf + sup) / 2.0;
    let mut index = 1;
    while sup - inf > TOLERANCE_K {
        if hum_ratio_from_t_wet_bulb_unchecked(t_dry_bulb, t_wet_bulb, pressure)? > bounded {
            sup = t_wet_bulb;
        } else {
            inf = t_wet_bulb;
        }
        t_wet_bulb = (sup + inf) / 2.0;
        if index >= MAX_ITERATIONS {
            return Err(out_of_range("the wet bulb iteration did not converge"));
        }
        index += 1;
    }
    Ok(t_wet_bulb)
}

/// `GetHumRatioFromTWetBulb`.
pub fn hum_ratio_from_t_wet_bulb(
    t_dry_bulb: f64,
    t_wet_bulb: f64,
    pressure: f64,
) -> Result<f64, DwellingError> {
    if t_wet_bulb > t_dry_bulb {
        return Err(out_of_range(format!(
            "wet bulb temperature of {t_wet_bulb} C is above the dry bulb temperature of {t_dry_bulb} C"
        )));
    }
    hum_ratio_from_t_wet_bulb_unchecked(t_dry_bulb, t_wet_bulb, pressure)
}

/// `GetTDewPointFromHumRatio`: dew point in degrees C.
pub fn t_dew_point_from_hum_ratio(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure: f64,
) -> Result<f64, DwellingError> {
    check_hum_ratio(hum_ratio)?;
    t_dew_point_from_vap_pres(t_dry_bulb, vap_pres_from_hum_ratio(hum_ratio, pressure))
}

/// `GetMoistAirEnthalpy`: enthalpy of moist air in J per kg of dry air.
pub fn moist_air_enthalpy(t_dry_bulb: f64, hum_ratio: f64) -> Result<f64, DwellingError> {
    check_hum_ratio(hum_ratio)?;
    let bounded = hum_ratio.max(MIN_HUM_RATIO);
    Ok((1.006 * t_dry_bulb + bounded * (2501. + 1.86 * t_dry_bulb)) * 1000.0)
}

/// `GetHumRatioFromEnthalpyAndTDryBulb`.
pub fn hum_ratio_from_enthalpy_and_t_dry_bulb(enthalpy: f64, t_dry_bulb: f64) -> f64 {
    let hum_ratio = (enthalpy / 1000.0 - 1.006 * t_dry_bulb) / (2501.0 + 1.86 * t_dry_bulb);
    hum_ratio.max(MIN_HUM_RATIO)
}

/// `GetTDryBulbFromEnthalpyAndHumRatio`.
pub fn t_dry_bulb_from_enthalpy_and_hum_ratio(
    enthalpy: f64,
    hum_ratio: f64,
) -> Result<f64, DwellingError> {
    check_hum_ratio(hum_ratio)?;
    let bounded = hum_ratio.max(MIN_HUM_RATIO);
    Ok((enthalpy / 1000.0 - 2501.0 * bounded) / (1.006 + 1.86 * bounded))
}

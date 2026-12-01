//! A cooling coil: how much of its capacity cools the air and how much
//! dries it.
//!
//! Translated from `calculate_shr`, `coil_ao_factor`, `coil_bypass_factor`
//! and `iterate` of `ochre/utils/equipment.py` in OCHRE 0.9.2, which cites
//! the EnergyPlus source and the XITERATE routine of ResAC (Brandemuehl).
//! Temperatures are in degrees C, pressures in kPa, capacities in kW and
//! flows in m^3/s.

use crate::error::DwellingError;
use crate::model::psychro;

/// `calculate_mass_flow_rate`: mass flow in kg/s of a volume flow of air at
/// a dry bulb temperature and humidity ratio.
pub fn mass_flow_rate(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure_kpa: f64,
    flow: f64,
) -> Result<f64, DwellingError> {
    Ok(flow * psychro::moist_air_density(t_dry_bulb, hum_ratio, pressure_kpa * 1000.0)?)
}

/// One step of `iterate`: the next guess, whether the last one converged,
/// and the two earlier guesses with their function values.
struct Step {
    x: f64,
    converged: bool,
    x1: f64,
    f1: f64,
    x2: f64,
    f2: f64,
}

/// `iterate`: a root search that perturbs the first guess, then fits a line,
/// then a parabola through the last three guesses, falling back to the line
/// where the parabola does not serve.
#[allow(clippy::too_many_arguments)]
fn iterate(
    x0: f64,
    f0: f64,
    mut x1: f64,
    mut f1: f64,
    mut x2: f64,
    mut f2: f64,
    count: usize,
) -> Step {
    const TOL_REL: f64 = 1e-5;
    const SMALL: f64 = 1e-9;
    const DX: f64 = 0.1;
    if ((x0 - x1).abs() < TOL_REL * x0.abs().max(SMALL) && count != 1) || f0 == 0.0 {
        return Step {
            x: x0,
            converged: true,
            x1,
            f1,
            x2,
            f2,
        };
    }
    let mut x_new = x0;
    let mut mode = count.min(3);
    if mode == 3 {
        if x0 == x1 {
            // Two guesses are equal: a line through the other two.
            x1 = x2;
            f1 = f2;
            mode = 2;
        } else if x0 == x2 {
            mode = 2;
        } else {
            let c = ((f2 - f0) / (x2 - x0) - (f1 - f0) / (x1 - x0)) / (x2 - x1);
            let b = (f1 - f0) / (x1 - x0) - (x1 + x0) * c;
            let a = f0 - (b + c * x0) * x0;
            if c.abs() < SMALL || ((a + (b + c * x1) * x1 - f1) / f1).abs() > SMALL {
                mode = 2;
            } else {
                let discriminant = b.powf(2.0) - 4.0 * a * c;
                if discriminant < 0.0 {
                    mode = 2;
                } else {
                    if discriminant > 0.0 {
                        // Two roots: the one nearer the last guess.
                        x_new = (-b + discriminant.sqrt()) / (2.0 * c);
                        let other = -x_new - b / c;
                        if (x_new - x0).abs() > (other - x0).abs() {
                            x_new = other;
                        }
                    } else {
                        x_new = -b / (2.0 * c);
                    }
                    let replace = if f1 * f0 > 0.0 && f2 * f0 > 0.0 {
                        f2.abs() > f1.abs()
                    } else {
                        f2 * f0 > 0.0
                    };
                    if replace {
                        x2 = x1;
                        f2 = f1;
                    }
                    x1 = x0;
                    f1 = f0;
                }
            }
        }
    }
    if mode == 2 {
        let slope = (f1 - f0) / (x1 - x0);
        if slope == 0.0 {
            mode = 1;
        } else {
            x_new = x0 - f0 / slope;
            x2 = x1;
            f2 = f1;
            x1 = x0;
            f1 = f0;
        }
    }
    if mode == 1 {
        x_new = if x0.abs() > SMALL {
            x0 * (1.0 + DX)
        } else {
            DX
        };
        x2 = x1;
        f2 = f1;
        x1 = x0;
        f1 = f0;
    }
    Step {
        x: x_new,
        converged: false,
        x1,
        f1,
        x2,
        f2,
    }
}

/// `calculate_shr`: the sensible heat ratio of a coil of total capacity
/// `capacity_kw` and factor `ao` for air entering at `t_dry_bulb` and
/// `hum_ratio`. The apparatus dew point is found by iteration; OCHRE prints
/// a warning when 50 steps do not converge and uses the last value, as here.
pub fn sensible_heat_ratio(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure_kpa: f64,
    capacity_kw: f64,
    flow: f64,
    ao: f64,
) -> Result<f64, DwellingError> {
    let pressure = pressure_kpa * 1000.0;
    let mfr = mass_flow_rate(t_dry_bulb, hum_ratio, pressure_kpa, flow)?;
    let bypass = if mfr > 0.0 { (-ao / mfr).exp() } else { 0.0 };
    let h_in = psychro::moist_air_enthalpy(t_dry_bulb, hum_ratio)?;
    let dh = if mfr > 0.0 {
        capacity_kw * 1000.0 / mfr
    } else {
        0.0
    };
    let h_adp = h_in - dh / (1.0 - bypass);

    let mut t_adp = psychro::t_dew_point_from_hum_ratio(t_dry_bulb, hum_ratio, pressure)?;
    let (mut t1, mut t2) = (t_adp, t_adp);
    let mut w_adp = psychro::hum_ratio_from_rel_hum(t_adp, 1.0, pressure)?;
    let error = h_adp - psychro::moist_air_enthalpy(t_adp, w_adp)?;
    let (mut e1, mut e2) = (error, error);
    for count in 1..=50 {
        w_adp = psychro::hum_ratio_from_rel_hum(t_adp, 1.0, pressure)?;
        let error = h_adp - psychro::moist_air_enthalpy(t_adp, w_adp)?;
        let step = iterate(t_adp, error, t1, e1, t2, e2, count);
        (t_adp, t1, e1, t2, e2) = (step.x, step.x1, step.f1, step.x2, step.f2);
        if step.converged {
            break;
        }
    }
    let h_tin_wadp = psychro::moist_air_enthalpy(t_dry_bulb, w_adp)?;
    Ok(if h_in - h_adp != 0.0 {
        ((h_tin_wadp - h_adp) / (h_in - h_adp)).min(1.0)
    } else {
        1.0
    })
}

/// `coil_bypass_factor`: the share of the air that passes a coil untouched,
/// from its capacity and sensible heat ratio at rated conditions.
pub fn bypass_factor(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure_kpa: f64,
    capacity_kw: f64,
    flow: f64,
    shr: f64,
) -> Result<f64, DwellingError> {
    let pressure = pressure_kpa * 1000.0;
    let mfr = mass_flow_rate(t_dry_bulb, hum_ratio, pressure_kpa, flow)?;
    let dh = capacity_kw * 1000.0 / mfr;
    let h_in = psychro::moist_air_enthalpy(t_dry_bulb, hum_ratio)?;
    let h_tin_wout = h_in - (1.0 - shr) * dh;
    let w_out = psychro::hum_ratio_from_enthalpy_and_t_dry_bulb(h_tin_wout, t_dry_bulb);
    let dw = hum_ratio - w_out;
    let h_out = h_in - dh;
    let t_out = psychro::t_dry_bulb_from_enthalpy_and_hum_ratio(h_out, w_out)?;
    // OCHRE computes the outlet's relative humidity here and prints an
    // error above saturation; the call also checks the state.
    psychro::rel_hum_from_hum_ratio(t_out, w_out, pressure)?;
    let mut t_adp = psychro::t_dew_point_from_hum_ratio(t_out, w_out, pressure)?;

    if shr == 1.0 {
        let w_adp = psychro::hum_ratio_from_t_wet_bulb(t_adp, t_adp, pressure)?;
        let h_adp = psychro::moist_air_enthalpy(t_adp, w_adp)?;
        return Ok(((h_out - h_adp) / (h_in - h_adp)).max(0.01));
    }

    // Move the apparatus dew point until the line from the inlet to it has
    // the slope of the line from the inlet to the outlet.
    let slope = dw / (t_dry_bulb - t_out);
    let mut count = 0;
    let mut tolerance = 1.0;
    let mut error_last = 100.0;
    let mut d_t_adp = 5.0;
    let mut w_adp = f64::NAN;
    while count < 100 && tolerance > 0.001 {
        if count > 0 {
            t_adp += d_t_adp;
        }
        w_adp = psychro::hum_ratio_from_t_wet_bulb(t_adp, t_adp, pressure)?;
        let error = ((hum_ratio - w_adp) / (t_dry_bulb - t_adp) - slope) / slope;
        if (error > 0.0 && error_last < 0.0) || (error < 0.0 && error_last > 0.0) {
            d_t_adp = -d_t_adp / 2.0;
        }
        error_last = error;
        tolerance = error.abs();
        count += 1;
    }
    let h_adp = psychro::moist_air_enthalpy(t_adp, w_adp)?;
    Ok(((h_out - h_adp) / (h_in - h_adp)).max(0.01))
}

/// `coil_ao_factor`: the coil's `UA / cp` in kg/s, from its capacity and
/// sensible heat ratio at rated conditions.
pub fn ao_factor(
    t_dry_bulb: f64,
    hum_ratio: f64,
    pressure_kpa: f64,
    capacity_kw: f64,
    flow: f64,
    shr: f64,
) -> Result<f64, DwellingError> {
    let bypass = bypass_factor(t_dry_bulb, hum_ratio, pressure_kpa, capacity_kw, flow, shr)?;
    let mfr = mass_flow_rate(t_dry_bulb, hum_ratio, pressure_kpa, flow)?;
    Ok(-bypass.ln() * mfr)
}

//! The moisture in a zone's air: its humidity ratio follows the latent heat
//! gains, and relative humidity, density and wet bulb temperature follow it.
//!
//! Translated from `HumidityModel` of OCHRE 0.9.2
//! (`ochre/Models/Humidity.py`).

use std::sync::OnceLock;

use crate::error::DwellingError;
use crate::model::psychro;

/// Heat of vaporization of water in kJ/kg.
pub const H_VAP: f64 = 2454.0;
/// OCHRE's `humidity_cap_mult`: the moisture capacity of a zone and what is
/// in it, in multiples of that of its air.
const HUMIDITY_CAP_MULT: f64 = 15.0;

/// The humidity of one zone.
#[derive(Clone, Debug)]
pub struct HumidityModel {
    step_s: f64,
    volume_m3: f64,
    pressure_pa: f64,
    /// Latent heat gains in W, set for a time step before `update`.
    pub latent_gains_w: f64,
    /// OCHRE's `latent_gains_init`: the gains an envelope collects for a
    /// step before the equipment's are added.
    pub latent_gains_init_w: f64,
    w: f64,
    rh: f64,
    density: f64,
    /// The wet bulb temperature, found when it is first asked for: its
    /// search costs as much as the rest of the update, and many a dwelling
    /// has no device that wants it.
    wet_bulb: OnceLock<f64>,
    /// The dry bulb temperature in degrees C and the pressure in Pa of the
    /// last update, which the wet bulb belongs to.
    wet_bulb_at: (f64, f64),
}

impl HumidityModel {
    /// A zone of `volume_m3` at `t_zone_c` whose air starts with the outdoor
    /// humidity ratio, at the outdoor pressure in kPa.
    pub fn new(
        step_s: f64,
        volume_m3: f64,
        ambient_humidity_ratio: f64,
        ambient_pressure_kpa: f64,
        t_zone_c: f64,
    ) -> Result<Self, DwellingError> {
        let pressure_pa = ambient_pressure_kpa * 1000.0;
        let w = ambient_humidity_ratio;
        Ok(Self {
            step_s,
            volume_m3,
            pressure_pa,
            latent_gains_w: 0.0,
            latent_gains_init_w: 0.0,
            w,
            rh: psychro::rel_hum_from_hum_ratio(t_zone_c, w, pressure_pa)?,
            density: psychro::moist_air_density(t_zone_c, w, pressure_pa)?,
            wet_bulb: OnceLock::from(psychro::t_wet_bulb_from_hum_ratio(
                t_zone_c,
                w,
                pressure_pa,
            )?),
            wet_bulb_at: (t_zone_c, pressure_pa),
        })
    }

    /// The most air a zone exchanges for moisture, in m^3/s.
    pub fn max_latent_flow_m3_per_s(&self) -> f64 {
        self.volume_m3 * HUMIDITY_CAP_MULT / self.step_s
    }

    /// Humidity ratio in kg of water per kg of dry air.
    pub fn humidity_ratio(&self) -> f64 {
        self.w
    }

    /// Relative humidity as a fraction.
    pub fn relative_humidity(&self) -> f64 {
        self.rh
    }

    /// Density of the moist air in kg/m^3.
    pub fn density(&self) -> f64 {
        self.density
    }

    /// Wet bulb temperature in degrees C after the last update. It is
    /// computed on the first call after an update, with OCHRE's result.
    pub fn wet_bulb_c(&self) -> Result<f64, DwellingError> {
        if let Some(wet_bulb) = self.wet_bulb.get() {
            return Ok(*wet_bulb);
        }
        let (t_c, pressure_pa) = self.wet_bulb_at;
        let wet_bulb = psychro::t_wet_bulb_from_hum_ratio(t_c, self.w, pressure_pa)?;
        Ok(*self.wet_bulb.get_or_init(|| wet_bulb))
    }

    /// Air pressure in Pa; the envelope sets it from the weather.
    /// Air pressure in Pa.
    pub fn pressure_pa(&self) -> f64 {
        self.pressure_pa
    }

    pub fn set_pressure_pa(&mut self, pressure_pa: f64) {
        self.pressure_pa = pressure_pa;
    }

    /// `HumidityModel.update_humidity`: take up the step's latent gains at
    /// the indoor temperature `t_indoor_c`. Air that would pass saturation
    /// stays saturated; the surplus condenses.
    pub fn update(&mut self, t_indoor_c: f64) -> Result<(), DwellingError> {
        let gain =
            self.latent_gains_w * self.step_s / 1000.0 / (self.density * self.volume_m3 * H_VAP);
        self.w += gain / HUMIDITY_CAP_MULT;
        if self.w < 0.0 {
            self.w = 0.0;
        }
        self.rh = psychro::rel_hum_from_hum_ratio(t_indoor_c, self.w, self.pressure_pa)?;
        if self.rh > 1.0 {
            self.rh = 1.0;
            self.w = psychro::hum_ratio_from_rel_hum(t_indoor_c, self.rh, self.pressure_pa)?;
        }
        self.density = psychro::moist_air_density(t_indoor_c, self.w, self.pressure_pa)?;
        self.wet_bulb = OnceLock::new();
        self.wet_bulb_at = (t_indoor_c, self.pressure_pa);
        Ok(())
    }
}

/// `HumidityModel.get_dry_air_density`: density of the dry air in moist air,
/// in kg/m^3, at a pressure in kPa.
pub fn dry_air_density(
    t_c: f64,
    humidity_ratio: f64,
    pressure_kpa: f64,
) -> Result<f64, DwellingError> {
    let density = psychro::moist_air_density(t_c, humidity_ratio, pressure_kpa * 1000.0)?;
    Ok(density * 1.0 / (1.0 + humidity_ratio))
}

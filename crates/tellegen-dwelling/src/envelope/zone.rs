//! A zone of air inside the building: the living space, the attic, the
//! garage, the foundation. It exchanges air with the outdoors and its
//! surfaces exchange long-wave radiation with each other.
//!
//! Translated from `Zone` of `ochre/Models/Envelope.py`. OCHRE cites
//! EnergyPlus's infiltration models and ResStock's natural ventilation.

use serde::{Deserialize, Serialize};

use crate::error::DwellingError;
use crate::model::humidity::{HumidityModel, H_VAP};
use crate::model::linalg::pairwise_sum;

/// Heat capacity of air in kJ/kg-K.
const CP_AIR: f64 = 1.006;
/// Density of air in kg/m^3, for a zone's heat capacity only.
const RHO_AIR: f64 = 1.2041;
const KELVIN: f64 = 273.15;
/// OCHRE's `cfm_to_m3s`, to the digit its unit conversion returns.
const CFM_TO_M3S: f64 = 0.0004719474431999999;
/// 73 degrees F in degrees C, likewise: above it windows may be opened.
const DEFAULT_T_BASE_C: f64 = 22.77777777777783;
/// Square centimeters in a square foot, likewise.
const FT2_TO_CM2: f64 = 929.0303999999999;
/// m^3/hour in m^3/s, likewise: OCHRE multiplies by it.
const M3_PER_HOUR_TO_M3_PER_S: f64 = 0.0002777777777777778;
/// Above this outdoor humidity ratio windows stay shut.
const MAX_OA_HUMIDITY_RATIO: f64 = 0.0115;

/// The zones OCHRE knows, in the order it holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ZoneName {
    Indoor,
    Foundation,
    Garage,
    Attic,
}

impl ZoneName {
    /// OCHRE's label for the zone's node.
    pub fn label(self) -> &'static str {
        match self {
            ZoneName::Indoor => "LIV",
            ZoneName::Foundation => "FND",
            ZoneName::Garage => "GAR",
            ZoneName::Attic => "ATC",
        }
    }

    /// OCHRE's name for the zone.
    pub fn name(self) -> &'static str {
        match self {
            ZoneName::Indoor => "Indoor",
            ZoneName::Foundation => "Foundation",
            ZoneName::Garage => "Garage",
            ZoneName::Attic => "Attic",
        }
    }
}

/// OCHRE's "Infiltration Method".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InfiltrationMethod {
    /// The ASHRAE enhanced model, from stack and wind coefficients.
    Ashrae,
    /// An effective leakage area.
    Ela,
    /// A constant number of air changes per hour.
    Ach,
}

fn default_thermal_mass_multiplier() -> f64 {
    7.0
}

fn default_true() -> bool {
    true
}

/// A zone, in OCHRE's property names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ZoneSpec {
    pub name: ZoneName,
    /// "Volume (m^3)".
    pub volume_m3: f64,
    /// "Thermal Mass Multiplier": the zone's heat capacity in multiples of
    /// that of its air.
    #[serde(default = "default_thermal_mass_multiplier")]
    pub thermal_mass_multiplier: f64,
    #[serde(default)]
    pub infiltration_method: Option<InfiltrationMethod>,
    /// `inf_n_i`, `inf_sft`, `inf_c`, `inf_Cs` and `inf_Cw` of the ASHRAE
    /// method, in that order.
    #[serde(default)]
    pub ashrae: Option<[f64; 5]>,
    /// "ELA (cm^2)".
    #[serde(default)]
    pub ela_cm2: Option<f64>,
    /// "ELA stack coefficient (L/s/cm^4/K)", for the ELA method and for
    /// natural ventilation.
    #[serde(default)]
    pub ela_stack_coefficient: Option<f64>,
    /// "ELA wind coefficient (L/s/cm^4/(m/s))", likewise.
    #[serde(default)]
    pub ela_wind_coefficient: Option<f64>,
    /// "Air Changes (1/hour)" of the ACH method.
    #[serde(default)]
    pub air_changes_per_hour: Option<f64>,
    /// "Balanced Ventilation".
    #[serde(default = "default_true")]
    pub balanced_ventilation: bool,
    /// "Sensible Recovery Efficiency (-)" of the ventilation.
    #[serde(default)]
    pub sensible_recovery_efficiency: f64,
    /// "Latent Recovery Efficiency (-)" of the ventilation.
    #[serde(default)]
    pub latent_recovery_efficiency: f64,
    /// `enable_humidity`; by default the living space alone has a humidity
    /// model.
    #[serde(default)]
    pub enable_humidity: Option<bool>,
}

/// A zone's method of infiltration with its parameters.
#[derive(Clone, Copy, Debug)]
enum Infiltration {
    None,
    Ashrae {
        n_i: f64,
        sft: f64,
        c: f64,
        cs: f64,
        cw: f64,
    },
    Ela {
        ela: f64,
        stack: f64,
        wind: f64,
    },
    Ach(f64),
}

/// A zone while the envelope runs.
#[derive(Clone, Debug)]
pub struct Zone {
    pub name: ZoneName,
    /// Volume in m^3.
    pub volume: f64,
    /// Heat capacity in kJ/K.
    pub capacitance: f64,
    /// Air temperature in degrees C.
    pub temperature: f64,
    /// The zone's humidity, where it is modeled.
    pub humidity: Option<HumidityModel>,
    /// Sensible gains from equipment other than HVAC in the step, in W.
    pub internal_sens_gain: f64,
    /// Latent gains from that equipment, in W.
    pub internal_latent_gain: f64,
    /// Sensible gains from HVAC equipment, in W.
    pub hvac_sens_gain: f64,
    /// Latent gains from HVAC equipment, in W.
    pub hvac_latent_gain: f64,
    /// Radiation the zone's air takes up in the step, in W.
    pub radiation_heat: f64,
    /// Infiltration: flow in m^3/s and heat in W.
    pub inf_flow: f64,
    pub inf_heat: f64,
    /// Forced ventilation, likewise.
    pub forced_vent_flow: f64,
    pub forced_vent_heat: f64,
    /// Natural ventilation through open windows, likewise.
    pub nat_vent_flow: f64,
    pub nat_vent_heat: f64,
    infiltration: Infiltration,
    nat_vent_coefficients: Option<(f64, f64)>,
    balanced_ventilation: bool,
    sens_recovery_eff: f64,
    lat_recovery_eff: f64,
    /// Window area that is open when the windows are, in m^2.
    pub(crate) open_window_area: Option<f64>,
    /// How often interior radiation is iterated per time step.
    pub(crate) iterations: usize,
    /// The zone's surfaces, as indices into the envelope's list.
    pub(crate) surfaces: Vec<usize>,
    /// Share of the zone's long-wave radiation each surface takes.
    pub(crate) view_factors: Vec<f64>,
    /// Index of the zone's temperature among the envelope's states.
    pub(crate) t_idx: usize,
    /// Index of the zone's heat gain among the envelope's inputs.
    pub(crate) h_idx: usize,
}

impl Zone {
    pub(crate) fn new(
        spec: &ZoneSpec,
        step_s: u32,
        ambient_humidity_ratio: f64,
        ambient_pressure_kpa: f64,
    ) -> Result<Self, DwellingError> {
        let invalid = |what: &str| {
            DwellingError::InvalidRequest(format!("zone `{}` needs {what}", spec.name.name()))
        };
        let infiltration = match spec.infiltration_method {
            None => Infiltration::None,
            Some(InfiltrationMethod::Ashrae) => {
                let [n_i, sft, c, cs, cw] = spec
                    .ashrae
                    .ok_or_else(|| invalid("`ashrae` coefficients"))?;
                Infiltration::Ashrae {
                    n_i,
                    sft,
                    c,
                    cs,
                    cw,
                }
            }
            Some(InfiltrationMethod::Ela) => Infiltration::Ela {
                ela: spec.ela_cm2.ok_or_else(|| invalid("`ela_cm2`"))?,
                stack: spec
                    .ela_stack_coefficient
                    .ok_or_else(|| invalid("`ela_stack_coefficient`"))?,
                wind: spec
                    .ela_wind_coefficient
                    .ok_or_else(|| invalid("`ela_wind_coefficient`"))?,
            },
            Some(InfiltrationMethod::Ach) => Infiltration::Ach(
                spec.air_changes_per_hour
                    .ok_or_else(|| invalid("`air_changes_per_hour`"))?,
            ),
        };
        let with_humidity = spec
            .enable_humidity
            .unwrap_or(spec.name == ZoneName::Indoor);
        let humidity = if with_humidity {
            Some(HumidityModel::new(
                f64::from(step_s),
                spec.volume_m3,
                ambient_humidity_ratio,
                ambient_pressure_kpa,
                20.0,
            )?)
        } else {
            None
        };
        Ok(Self {
            name: spec.name,
            volume: spec.volume_m3,
            capacitance: spec.volume_m3 * RHO_AIR * CP_AIR * spec.thermal_mass_multiplier,
            temperature: 0.0,
            humidity,
            internal_sens_gain: 0.0,
            internal_latent_gain: 0.0,
            hvac_sens_gain: 0.0,
            hvac_latent_gain: 0.0,
            radiation_heat: 0.0,
            inf_flow: 0.0,
            inf_heat: 0.0,
            forced_vent_flow: 0.0,
            forced_vent_heat: 0.0,
            nat_vent_flow: 0.0,
            nat_vent_heat: 0.0,
            infiltration,
            nat_vent_coefficients: spec.ela_stack_coefficient.zip(spec.ela_wind_coefficient),
            balanced_ventilation: spec.balanced_ventilation,
            sens_recovery_eff: spec.sensible_recovery_efficiency,
            lat_recovery_eff: spec.latent_recovery_efficiency,
            open_window_area: None,
            iterations: (step_s / 300) as usize + 3,
            surfaces: Vec::new(),
            view_factors: Vec::new(),
            t_idx: 0,
            h_idx: 0,
        })
    }

    /// Whether the zone's infiltration depends on the wind.
    pub(crate) fn needs_wind(&self) -> bool {
        matches!(
            self.infiltration,
            Infiltration::Ashrae { .. } | Infiltration::Ela { .. }
        ) || (self.name == ZoneName::Indoor && self.nat_vent_coefficients.is_some())
    }

    /// `Zone.update_infiltration`: the sensible heat in W the zone gains from
    /// infiltration and, for the living space, forced and natural
    /// ventilation, no more than `h_limit` in size. Latent gains go to the
    /// zone's humidity model.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_infiltration(
        &mut self,
        t_ext: f64,
        t_zone: f64,
        wind_speed: f64,
        density: f64,
        w_amb: f64,
        h_limit: Option<f64>,
        vent_cfm: f64,
        t_base: Option<f64>,
    ) -> f64 {
        let delta_t = t_ext - t_zone;
        match self.infiltration {
            Infiltration::Ashrae {
                n_i,
                sft,
                c,
                cs,
                cw,
            } => {
                let by_temperature = c * cs * delta_t.abs().powf(n_i);
                let by_wind = c * cw * (sft * wind_speed).powf(2.0 * n_i);
                self.inf_flow = (by_temperature.powi(2) + by_wind.powi(2)).sqrt();
            }
            Infiltration::Ach(air_changes) => self.inf_flow = air_changes * self.volume / 3600.0,
            Infiltration::Ela { ela, stack, wind } => {
                self.inf_flow =
                    1.0 * ela / 1000.0 * (stack * delta_t.abs() + wind * wind_speed.powi(2)).sqrt();
            }
            Infiltration::None => {}
        }

        if self.name == ZoneName::Indoor {
            self.forced_vent_flow = vent_cfm * CFM_TO_M3S;
            // Windows open when it is warmer inside than outside and than
            // the base temperature, and the outdoor air is not too humid.
            let t_base = t_base.unwrap_or(DEFAULT_T_BASE_C);
            let run = w_amb < MAX_OA_HUMIDITY_RATIO && t_zone > t_ext && t_zone > t_base;
            self.nat_vent_flow = match (run, self.open_window_area, self.nat_vent_coefficients) {
                (true, Some(open_area), Some((stack, wind))) => {
                    // OCHRE converts the area as if it were in square feet.
                    let nat_vent_area = open_area * 0.6 * FT2_TO_CM2;
                    let max_flow = 20.0 * self.volume * M3_PER_HOUR_TO_M3_PER_S;
                    let adj = ((t_zone - t_base) / (t_zone - t_ext)).clamp(0.0, 1.0);
                    let data = stack * delta_t.abs() + wind * wind_speed.powi(2);
                    (nat_vent_area * adj * data.sqrt() / 1000.0).min(max_flow)
                }
                _ => 0.0,
            };
        }

        let total_nat_flow = self.inf_flow + self.nat_vent_flow;
        let (sensible_flow, latent_flow) = if self.balanced_ventilation {
            (
                total_nat_flow + self.forced_vent_flow * (1.0 - self.sens_recovery_eff),
                total_nat_flow + self.forced_vent_flow * (1.0 - self.lat_recovery_eff),
            )
        } else {
            // Balanced and unbalanced flows add in quadrature; the natural
            // flows are scaled down so that the parts sum to the total.
            let sensible = (total_nat_flow.powi(2) + self.forced_vent_flow.powi(2)).sqrt();
            let ratio = (sensible - self.forced_vent_flow) / total_nat_flow;
            self.inf_flow *= ratio;
            self.nat_vent_flow *= ratio;
            (sensible, sensible)
        };

        let mut sensible_gain = sensible_flow * density * CP_AIR * delta_t * 1000.0;
        if let Some(limit) = h_limit {
            if sensible_gain.abs() > limit.abs() {
                sensible_gain = limit;
            }
        }
        if sensible_flow != 0.0 {
            self.inf_heat = sensible_gain * self.inf_flow / sensible_flow;
            self.nat_vent_heat = sensible_gain * self.nat_vent_flow / sensible_flow;
            self.forced_vent_heat = sensible_gain * self.forced_vent_flow / sensible_flow;
        } else {
            self.inf_heat = 0.0;
            self.nat_vent_heat = 0.0;
            self.forced_vent_heat = 0.0;
        }
        if let Some(humidity) = &mut self.humidity {
            let latent_flow = latent_flow.min(humidity.max_latent_flow_m3_per_s());
            let latent_gains =
                latent_flow * H_VAP * density * 1000.0 * (w_amb - humidity.humidity_ratio());
            humidity.latent_gains_init_w += latent_gains;
        }
        sensible_gain
    }
}

/// The result of one zone's interior radiation balance: each surface's new
/// temperature, the temperature before it, and its net long-wave gain in W.
pub(crate) struct InteriorRadiation {
    pub temperatures: Vec<f64>,
    pub previous: Vec<f64>,
    pub net_gains: Vec<f64>,
    /// The last change of a surface temperature, when it stayed above 1 K.
    pub large_fluctuation: bool,
}

/// `Zone.calculate_interior_radiation`: long-wave exchange between a zone's
/// surfaces. Each surface radiates by its temperature and takes its share of
/// the total; the surface temperatures are relaxed toward balance a few
/// times per time step.
#[allow(clippy::too_many_arguments)]
pub(crate) fn interior_radiation(
    zone_name: &str,
    iterations: usize,
    t_zone: f64,
    t_boundaries: &[f64],
    rad_fractions: &[f64],
    rad_resistances: &[f64],
    e_factors: &[f64],
    view_factors: &[f64],
    temperatures: &[f64],
    previous: &[f64],
) -> Result<InteriorRadiation, DwellingError> {
    let n = t_boundaries.len();
    let no_rad: Vec<f64> = (0..n)
        .map(|i| rad_fractions[i] * t_boundaries[i] + (1.0 - rad_fractions[i]) * t_zone)
        .collect();
    let t_min = no_rad.iter().copied().fold(f64::INFINITY, f64::min);
    let t_max = no_rad.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let radiated = |t: &[f64]| -> Vec<f64> {
        (0..n)
            .map(|i| e_factors[i] * (t[i] + KELVIN).powf(4.0))
            .collect()
    };
    let mut t = temperatures.to_vec();
    let mut t_prev = previous.to_vec();
    let mut max_error = 0.0;
    for _ in 0..iterations {
        let out = radiated(&t);
        let total = pairwise_sum(&out);
        let new: Vec<f64> = (0..n)
            .map(|i| {
                let balanced = (no_rad[i]
                    + (total * view_factors[i] - out[i]) * rad_resistances[i])
                    .max(t_min)
                    .min(t_max);
                t[i] + 0.3 * (balanced - t[i]) + 0.2 * (t[i] - t_prev[i])
            })
            .collect();
        t_prev = t;
        t = new;
        max_error = (0..n).map(|i| (t[i] - t_prev[i]).abs()).fold(0.0, f64::max);
        if max_error < 0.01 {
            break;
        }
    }
    let out = radiated(&t);
    let total = pairwise_sum(&out);
    let net_gains: Vec<f64> = (0..n).map(|i| total * view_factors[i] - out[i]).collect();
    if pairwise_sum(&net_gains).abs() > 10.0 {
        return Err(DwellingError::Numerical(format!(
            "{zone_name} zone internal radiation does not balance"
        )));
    }
    Ok(InteriorRadiation {
        temperatures: t,
        previous: t_prev,
        net_gains,
        large_fluctuation: max_error > 1.0,
    })
}

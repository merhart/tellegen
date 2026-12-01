//! One boundary of a building: a wall, a roof, a floor, a window, or the
//! furniture of a zone.
//!
//! Translated from `Boundary` and `BoundarySurface` of
//! `ochre/Models/Envelope.py` and from `create_rc_data`,
//! `calculate_film_resistances`, `calculate_window_parameters` and
//! `get_boundary_tilt` of `ochre/utils/envelope.py`. The film coefficients
//! follow EnergyPlus's TARP algorithm indoors and its DOE-2 model outdoors,
//! the window parameters its simple window model; OCHRE cites the
//! EnergyPlus Engineering Reference for each.

use serde::{Deserialize, Serialize};

use crate::error::DwellingError;

/// Stefan-Boltzmann constant in W/m^2-K^4, as OCHRE writes it.
const STEFAN_BOLTZMANN: f64 = 5.6704e-8;
const KELVIN: f64 = 273.15;
/// OCHRE's order of zones by height, which also orders their typical
/// temperatures: ground, foundation, living space, garage, attic, outdoors.
const ZONE_ORDER: [&str; 6] = ["GND", "FND", "LIV", "GAR", "ATC", "EXT"];

/// Where the building stands, as far as the boundaries need it: OCHRE's
/// `location` averages from the weather file.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Location {
    /// "Average Wind Speed (m/s)".
    #[serde(default = "default_wind_speed")]
    pub average_wind_speed_m_per_s: f64,
    /// "Average Ambient Temperature (C)".
    #[serde(default = "default_temperature")]
    pub average_ambient_temperature_c: f64,
    /// "Average Ground Temperature (C)".
    #[serde(default = "default_temperature")]
    pub average_ground_temperature_c: f64,
}

fn default_wind_speed() -> f64 {
    2.0
}

fn default_temperature() -> f64 {
    10.0
}

impl Default for Location {
    fn default() -> Self {
        Self {
            average_wind_speed_m_per_s: default_wind_speed(),
            average_ambient_temperature_c: default_temperature(),
            average_ground_temperature_c: default_temperature(),
        }
    }
}

/// A boundary as OCHRE holds it once the layers of its construction are
/// looked up, in OCHRE's property names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoundarySpec {
    /// The boundary's name, such as "Exterior Wall" or "Window". OCHRE takes
    /// the tilt of a boundary without one from its name.
    pub name: String,
    /// "Boundary Label": two letters that prefix its node names, such as "EW".
    pub label: String,
    /// "Area (m^2)", one value per orientation.
    pub area_m2: Vec<f64>,
    /// "Exterior Zone Label": `EXT`, `GND`, or the label of a zone.
    pub exterior_zone_label: String,
    /// "Interior Zone Label". Equal to the exterior one for a boundary
    /// inside a zone: an interior wall, furniture.
    pub interior_zone_label: String,
    /// "Resistances" of the layers from outside in, in m^2-K/W.
    #[serde(default)]
    pub resistances: Vec<f64>,
    /// "Capacitances" of the layers, in kJ/m^2-K.
    #[serde(default)]
    pub capacitances: Vec<f64>,
    /// "U Factor (W/m^2-K)", for a window.
    #[serde(default)]
    pub u_factor: Option<f64>,
    /// "SHGC (-)", for a window.
    #[serde(default)]
    pub shgc: Option<f64>,
    /// "Shading Fraction (-)", for a window.
    #[serde(default)]
    pub shading_fraction: Option<f64>,
    /// "Exterior Emissivity (-)".
    #[serde(default)]
    pub exterior_emissivity: Option<f64>,
    /// "Interior Emissivity (-)".
    #[serde(default)]
    pub interior_emissivity: Option<f64>,
    /// "Exterior Solar Absorptivity (-)".
    #[serde(default)]
    pub exterior_solar_absorptivity: Option<f64>,
    /// "Interior Solar Absorptivity (-)".
    #[serde(default)]
    pub interior_solar_absorptivity: Option<f64>,
    /// "Exterior Film Resistance (m^2-K/W)", in place of the computed one.
    #[serde(default)]
    pub exterior_film_resistance: Option<f64>,
    /// "Interior Film Resistance (m^2-K/W)", in place of the computed one.
    #[serde(default)]
    pub interior_film_resistance: Option<f64>,
    /// "Tilt (deg)" from horizontal; a roof needs it, the others take it
    /// from their name.
    #[serde(default)]
    pub tilt_deg: Option<f64>,
    /// "Azimuth (deg)", one value per orientation.
    #[serde(default)]
    pub azimuth_deg: Option<Vec<f64>>,
    /// "Radiant Barrier", for the boundaries of an attic.
    #[serde(default)]
    pub radiant_barrier: bool,
}

/// `get_boundary_tilt`: the tilt a boundary has by its name; none for a
/// roof, whose tilt has to be given.
pub fn boundary_tilt(name: &str) -> Result<Option<f64>, DwellingError> {
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["Floor", "Ceiling"]) {
        Ok(Some(0.0))
    } else if has(&["Wall", "Rim Joist", "Window", "Door", "Furniture"]) {
        Ok(Some(90.0))
    } else if name.contains("Roof") {
        Ok(None)
    } else {
        Err(DwellingError::InvalidRequest(format!(
            "unknown boundary name `{name}`"
        )))
    }
}

/// `RCModel.par` for two resistors.
fn parallel(a: f64, b: f64) -> f64 {
    if a == 0.0 || b == 0.0 {
        0.0
    } else {
        1.0 / (1.0 / a + 1.0 / b)
    }
}

/// `create_rc_data`: the capacitances of a boundary's nodes and the
/// resistances between them, from those of its layers. Each layer's
/// resistance is split around its node; nodes without capacitance are
/// merged away; a boundary inside one zone is cut in half; a window is a
/// single resistance from its U factor.
pub fn create_rc_data(
    capacitances: &[f64],
    resistances: &[f64],
    same_zones: bool,
    u_window: Option<f64>,
) -> (Vec<f64>, Vec<f64>) {
    if let Some(u) = u_window {
        let res_int = if u < 5.85 {
            1.0 / (0.359073 * u.ln() + 6.949915)
        } else {
            1.0 / (1.788041 * u - 2.886625)
        };
        let res_ext = 0.0;
        return (Vec::new(), vec![1.0 / u - res_int - res_ext]);
    }
    let mut cap: Vec<f64> = capacitances.to_vec();
    let mut res: Vec<f64> = resistances.to_vec();
    if same_zones {
        let half = cap.len() / 2;
        if cap.len().is_multiple_of(2) {
            cap.truncate(half);
            res.truncate(half);
        } else {
            let middle = cap[half] / 2.0;
            cap.truncate(half);
            cap.push(middle);
            res.truncate(half + 1);
        }
    }
    let nodes = cap.len();
    // The resistance of each layer is split before and after its node.
    let padded: Vec<f64> = std::iter::once(0.0)
        .chain(res.iter().copied())
        .chain(std::iter::once(0.0))
        .collect();
    let mut res: Vec<f64> = (0..=nodes)
        .map(|i| (padded[i] + padded[i + 1]) / 2.0)
        .collect();
    while let Some(index) = cap.iter().position(|c| *c == 0.0) {
        cap.remove(index);
        let moved = res.remove(index);
        res[index] += moved;
    }
    if same_zones {
        res.pop();
    }
    (cap, res)
}

/// `calculate_film_resistances`: the exterior and interior film resistance
/// of a boundary in m^2-K/W, from typical temperatures of the zones on
/// either side, its tilt, and the average wind where it faces outdoors.
pub fn film_resistances(
    spec: &BoundarySpec,
    location: &Location,
) -> Result<(f64, f64), DwellingError> {
    let position = |label: &str| {
        ZONE_ORDER
            .iter()
            .position(|zone| *zone == label)
            .ok_or_else(|| {
                DwellingError::InvalidRequest(format!(
                    "`{}` has the unknown zone label `{label}`",
                    spec.name
                ))
            })
    };
    let ext = position(&spec.exterior_zone_label)?;
    let int = position(&spec.interior_zone_label)?;
    let tilt = match spec.tilt_deg {
        Some(tilt) => tilt,
        None => boundary_tilt(&spec.name)?.ok_or_else(|| {
            DwellingError::InvalidRequest(format!("`{}` needs a tilt", spec.name))
        })?,
    };
    // Typical temperatures: ground, living space and outdoors are given, the
    // zones between them interpolated by their place in the order.
    let ground = location.average_ground_temperature_c;
    let living = 20.0;
    let outdoors = location.average_ambient_temperature_c + 5.0;
    let slope_low = (living - ground) / 2.0;
    let slope_high = (outdoors - living) / 3.0;
    let typical = [
        ground,
        slope_low * 1.0 + ground,
        living,
        slope_high * 1.0 + living,
        slope_high * 2.0 + living,
        outdoors,
    ];
    let (t_ext, t_int) = (typical[ext], typical[int]);
    let ext_above = ext > int;
    let ext_hotter = t_ext >= t_int;
    let above_hotter = ext_above == ext_hotter;

    let delta_t = (t_ext - t_int).abs().max(12.9);
    let cube_root = delta_t.powf(1.0 / 3.0);
    let h_natural = if tilt == 90.0 {
        1.31 * cube_root
    } else {
        let cos_tilt = tilt.to_radians().cos().abs();
        if above_hotter {
            9.482 * cube_root / (7.238 - cos_tilt)
        } else {
            1.810 * cube_root / (1.382 + cos_tilt)
        }
    };
    let h_forced = if spec.exterior_zone_label == "EXT" {
        let wind = location.average_wind_speed_m_per_s;
        let h_glass = (h_natural.powi(2) + (3.40 * wind.powf(0.75)).powi(2)).sqrt();
        1.67 * (h_glass - h_natural)
    } else {
        0.0
    };
    Ok((1.0 / (h_natural + h_forced), 1.0 / h_natural))
}

/// `calculate_window_parameters`: a window's solar transmittance and
/// absorptivity from its solar heat gain coefficient, its U factor and the
/// resistance of its glazing.
pub fn window_parameters(shgc: f64, u: f64, res_material: f64) -> (f64, f64) {
    let transmittance = if u > 3.95 {
        if shgc < 0.7206 {
            0.939998 * shgc.powi(2) + 0.20332 * shgc
        } else {
            1.30415 * shgc - 0.30515
        }
    } else if shgc < 0.15 {
        0.41040 * shgc
    } else {
        0.085775 * shgc.powi(2) + 0.963954 * shgc - 0.084958
    };
    let x = shgc - transmittance;
    let (res_int, res_ext) = if u > 3.95 {
        (
            1.0 / (29.436546 * x.powi(3) - 21.943415 * x.powi(2) + 9.945872 * x + 7.426151),
            1.0 / (2.225824 * x + 20.57708),
        )
    } else {
        (
            1.0 / (199.8208128 * x.powi(3) - 90.639733 * x.powi(2) + 19.737055 * x + 6.766575),
            1.0 / (5.763355 * x + 20.541528),
        )
    };
    let radiation_frac = (res_ext + res_material / 2.0) / (res_ext + res_material + res_int);
    (transmittance, x / radiation_frac)
}

/// One side of a boundary, facing a zone, the outdoors or the ground.
#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    /// Label of the zone the surface faces.
    pub zone_label: String,
    /// Whether it faces the outdoors.
    pub is_exterior: bool,
    /// The boundary node closest to the surface, or the zone on the other
    /// side for a window, which has no node.
    pub node: String,
    /// Area in m^2.
    pub area: f64,
    pub emissivity: f64,
    /// Solar absorptivity.
    pub absorptivity: f64,
    /// Solar transmittance: that of a window, zero for another exterior
    /// surface, none for an interior one.
    pub transmittance: Option<f64>,
    /// Film resistance in m^2-K/W.
    pub res_film: f64,
    /// Emissivity times the Stefan-Boltzmann constant and the area, in
    /// W/K^4; none for a surface that does not radiate.
    pub e_factor: Option<f64>,
    /// Share of radiation on the surface that reaches the node behind it.
    pub radiation_frac: f64,
    /// Resistance from the zone to the node behind the surface, in K/W.
    pub res_total: f64,
    /// Resistance that turns a radiative gain into a rise of the surface
    /// temperature, in K/W.
    pub radiation_res: f64,
    /// Tilt from horizontal in degrees, for a surface outdoors.
    pub tilt_deg: Option<f64>,
    /// Azimuths in degrees, for a surface outdoors.
    pub azimuths_deg: Option<Vec<f64>>,
    /// Share of the surface's long-wave exchange that is with the sky.
    pub sky_view_factor: f64,
    /// How often the radiation balance is iterated per time step.
    pub iterations: usize,
}

/// A boundary as an RC chain between two zones, with its surfaces.
#[derive(Clone, Debug, PartialEq)]
pub struct Boundary {
    pub name: String,
    pub label: String,
    /// Total area in m^2.
    pub area: f64,
    pub exterior_zone_label: String,
    pub interior_zone_label: String,
    /// Names of the boundary's nodes from the exterior side in.
    pub nodes: Vec<String>,
    /// Capacitance of each node in kJ/K.
    pub capacitors: Vec<(String, f64)>,
    /// Resistance between two nodes in K/W, film resistances included. The
    /// nodes `<label>-ext` and `<label>-int` stand for the surfaces; they
    /// have no capacitance.
    pub resistors: Vec<(String, String, f64)>,
    pub ext_surface: Surface,
    /// None for a boundary inside one zone, which has one surface.
    pub int_surface: Option<Surface>,
}

impl Boundary {
    /// Build a boundary for a time step of `step_s` seconds.
    /// `linearize_ext_radiation` folds a linear stand-in for long-wave
    /// radiation into the film resistance of a surface outdoors.
    pub fn new(
        spec: &BoundarySpec,
        location: &Location,
        step_s: u32,
        linearize_ext_radiation: bool,
    ) -> Result<Self, DwellingError> {
        let invalid =
            |message: String| DwellingError::InvalidRequest(format!("`{}`: {message}", spec.name));
        let area = spec.area_m2.iter().fold(0.0, |sum, a| sum + a);
        let is_window = spec.name == "Window";
        if spec.capacitances.is_empty() && !is_window {
            return Err(invalid("no RC coefficients".to_owned()));
        }
        if spec.resistances.len() != spec.capacitances.len() {
            return Err(invalid(format!(
                "{} resistances for {} capacitances",
                spec.resistances.len(),
                spec.capacitances.len()
            )));
        }
        let (film_ext, film_int) = film_resistances(spec, location)?;
        let film_ext = spec.exterior_film_resistance.unwrap_or(film_ext);
        let film_int = spec.interior_film_resistance.unwrap_or(film_int);

        let same_zones = spec.exterior_zone_label == spec.interior_zone_label;
        let (cap_values, res_values) = create_rc_data(
            &spec.capacitances,
            &spec.resistances,
            same_zones,
            spec.u_factor,
        );
        let nodes: Vec<String> = (1..=cap_values.len())
            .map(|i| format!("{}{i}", spec.label))
            .collect();
        let iterations = (step_s / 300) as usize + 1;

        let surface = |is_ext_surface: bool,
                       zone_label: &str,
                       node: String,
                       res_material: f64|
         -> Result<Surface, DwellingError> {
            let is_exterior = zone_label == "EXT";
            let in_attic = zone_label == "ATC";
            let (emissivity, absorptivity, transmittance) = if is_window {
                let (shgc, u, shading) = match (spec.shgc, spec.u_factor, spec.shading_fraction) {
                    (Some(shgc), Some(u), Some(shading)) => (shgc, u, shading),
                    _ => {
                        return Err(invalid(
                            "a window needs a U factor, an SHGC and a shading fraction".to_owned(),
                        ))
                    }
                };
                let (transmittance, absorptivity) =
                    window_parameters(shgc * shading, u, res_material);
                (0.84, absorptivity, Some(transmittance))
            } else {
                let barrier = in_attic && spec.radiant_barrier;
                let e_default = if barrier { 0.05 } else { 0.90 };
                let a_default = if barrier { 0.05 } else { 0.60 };
                if is_ext_surface {
                    (
                        spec.exterior_emissivity.unwrap_or(e_default),
                        spec.exterior_solar_absorptivity.unwrap_or(a_default),
                        Some(0.0),
                    )
                } else {
                    (
                        spec.interior_emissivity.unwrap_or(e_default),
                        spec.interior_solar_absorptivity.unwrap_or(a_default),
                        None,
                    )
                }
            };
            let mut res_film = if is_ext_surface { film_ext } else { film_int };
            let e_factor = (emissivity != 0.0).then_some(emissivity * STEFAN_BOLTZMANN * area);
            if let (true, true, Some(e_factor)) = (linearize_ext_radiation, is_exterior, e_factor) {
                // dH/dT of e_factor * T^4 at 15 degrees C, as a resistance.
                let t_ref: f64 = 15.0 + KELVIN;
                let res_radiation = 1.0 / (4.0 * e_factor * t_ref.powi(3)) * area;
                res_film = parallel(res_film, res_radiation);
            }
            let (tilt_deg, azimuths_deg, sky_view_factor) = if is_exterior {
                let tilt = match spec.tilt_deg {
                    Some(tilt) => tilt,
                    None => boundary_tilt(&spec.name)?
                        .ok_or_else(|| invalid("a roof needs a tilt".to_owned()))?,
                };
                let azimuths = spec
                    .azimuth_deg
                    .clone()
                    .or_else(|| (tilt == 0.0).then(|| vec![0.0]));
                let sky = ((1.0 + tilt.to_radians().cos()) / 2.0).powf(1.5);
                (Some(tilt), azimuths, sky)
            } else {
                (None, None, 0.0)
            };
            Ok(Surface {
                zone_label: zone_label.to_owned(),
                is_exterior,
                node,
                area,
                emissivity,
                absorptivity,
                transmittance,
                res_film,
                e_factor,
                radiation_frac: res_film / (res_film + res_material),
                res_total: (res_film + res_material) / area,
                radiation_res: res_film / area,
                tilt_deg,
                azimuths_deg,
                sky_view_factor,
                iterations,
            })
        };

        // A window has no node: each surface names the zone beyond it.
        let node_ext = nodes
            .first()
            .cloned()
            .unwrap_or_else(|| spec.interior_zone_label.clone());
        let ext_surface = surface(true, &spec.exterior_zone_label, node_ext, res_values[0])?;
        let int_surface = if same_zones {
            None
        } else {
            let node_int = nodes
                .last()
                .cloned()
                .unwrap_or_else(|| spec.exterior_zone_label.clone());
            let res_material = res_values[res_values.len() - 1];
            Some(surface(
                false,
                &spec.interior_zone_label,
                node_int,
                res_material,
            )?)
        };

        let mut node_list = vec![
            spec.exterior_zone_label.clone(),
            format!("{}-ext", spec.label),
        ];
        node_list.extend(nodes.iter().cloned());
        let mut chain = vec![ext_surface.res_film];
        chain.extend(res_values.iter().copied());
        if let Some(int_surface) = &int_surface {
            node_list.push(format!("{}-int", spec.label));
            node_list.push(spec.interior_zone_label.clone());
            chain.push(int_surface.res_film);
        } else {
            node_list.reverse();
            chain.reverse();
        }
        if node_list.len() != chain.len() + 1 {
            return Err(invalid("its layers do not chain".to_owned()));
        }
        let resistors = chain
            .iter()
            .enumerate()
            .map(|(i, r)| (node_list[i].clone(), node_list[i + 1].clone(), r / area))
            .collect();
        Ok(Self {
            name: spec.name.clone(),
            label: spec.label.clone(),
            area,
            exterior_zone_label: spec.exterior_zone_label.clone(),
            interior_zone_label: spec.interior_zone_label.clone(),
            capacitors: nodes
                .iter()
                .cloned()
                .zip(cap_values.iter().map(|c| c * area))
                .collect(),
            nodes,
            resistors,
            ext_surface,
            int_surface,
        })
    }
}

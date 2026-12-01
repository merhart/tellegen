//! The envelope as a whole: zones and boundaries as one RC network, stepped
//! with the weather.
//!
//! Translated from `Envelope` of `ochre/Models/Envelope.py`. Each time step
//! the envelope takes the outdoor conditions from its schedule, works out the
//! solar and long-wave radiation on its surfaces and the air its zones
//! exchange with the outdoors, and advances the temperatures of every node.
//!
//! Not translated: the linear stand-ins for interior radiation and for
//! infiltration, model reduction, and the random draw OCHRE makes for the
//! initial indoor temperature, which the caller gives instead.

use serde::{Deserialize, Serialize};

use crate::envelope::boundary::{Boundary, BoundarySpec, Location, Surface};
use crate::envelope::zone::{Zone, ZoneName, ZoneRadiation, ZoneSpec};
use crate::error::DwellingError;
use crate::model::humidity::{dry_air_density, HumidityModel};
use crate::model::linalg::Matrix;
use crate::model::power::fourth;
use crate::model::rc::{RcModel, RcParameters};
use crate::request::TimeGrid;
use crate::schedule::{Column, ScheduleTable};

const KELVIN: f64 = 273.15;
/// Standard pressure in kPa, for a schedule without one.
const STANDARD_PRESSURE_KPA: f64 = 101.325;
/// 400 Btu/hour in W, to the digit OCHRE's unit conversion returns.
const DEFAULT_OCCUPANT_GAIN_W: f64 = 117.22844444444445;

/// How long-wave radiation between the building and its surroundings is
/// treated: OCHRE's `external_radiation_method`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExternalRadiation {
    /// Each exterior surface's temperature and radiation are solved every step.
    #[default]
    Full,
    /// A resistance in each exterior film stands in for the radiation.
    Linear,
    /// No long-wave radiation outdoors.
    None,
}

/// How long-wave radiation between the surfaces of a zone is treated:
/// OCHRE's `internal_radiation_method`, without its linear option.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InternalRadiation {
    /// The surfaces of each zone exchange radiation every step.
    #[default]
    Full,
    /// No long-wave radiation indoors.
    None,
}

fn default_occupant_gain() -> f64 {
    DEFAULT_OCCUPANT_GAIN_W
}

fn default_convective_fraction() -> f64 {
    0.563
}

fn default_latent_fraction() -> f64 {
    0.437
}

/// Heat an occupant gives off: OCHRE's `occupancy` properties.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OccupancySpec {
    /// "Gain per Occupant (W)".
    #[serde(default = "default_occupant_gain")]
    pub gain_per_occupant_w: f64,
    /// "Convective Gain Fraction (-)".
    #[serde(default = "default_convective_fraction")]
    pub convective_gain_fraction: f64,
    /// "Radiative Gain Fraction (-)".
    #[serde(default)]
    pub radiative_gain_fraction: f64,
    /// "Latent Gain Fraction (-)".
    #[serde(default = "default_latent_fraction")]
    pub latent_gain_fraction: f64,
}

impl Default for OccupancySpec {
    fn default() -> Self {
        Self {
            gain_per_occupant_w: default_occupant_gain(),
            convective_gain_fraction: default_convective_fraction(),
            radiative_gain_fraction: 0.0,
            latent_gain_fraction: default_latent_fraction(),
        }
    }
}

/// An envelope: zones, the boundaries between them and around them, and how
/// it starts. It reads the schedule columns `Ambient Dry Bulb (C)`,
/// `Ambient Humidity Ratio (-)`, `Ground Temperature (C)` and
/// `Wind Speed (m/s)` where a boundary or a zone needs them, and, when
/// present, `Ambient Pressure (kPa)`, `Sky Temperature (C)`,
/// `Occupancy (Persons)`, `Internal Gains (W)`, `Ventilation Rate (cfm)`
/// and `<boundary name> Irradiance (W)` for each boundary facing outdoors.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct EnvelopeSpec {
    pub zones: Vec<ZoneSpec>,
    pub boundaries: Vec<BoundarySpec>,
    #[serde(default)]
    pub location: Location,
    #[serde(default)]
    pub occupancy: OccupancySpec,
    /// The indoor temperature at the start, in degrees C. Every other
    /// temperature starts at its steady state between this one, the outdoor
    /// and the ground temperature. OCHRE draws it at random around a
    /// setpoint unless `initial_temp_setpoint` is a number.
    pub initial_indoor_temperature_c: f64,
    #[serde(default)]
    pub external_radiation: ExternalRadiation,
    #[serde(default)]
    pub internal_radiation: InternalRadiation,
    /// Keep the energy through each surface of the living space as a state,
    /// as OCHRE does from verbosity 5 for its component loads.
    #[serde(default)]
    pub component_loads: bool,
}

/// One surface of a boundary while the envelope runs.
#[derive(Clone, Debug)]
pub struct SurfaceState {
    /// The boundary it belongs to, as an index into the envelope's list.
    pub boundary: usize,
    /// Whether it is the boundary's exterior side.
    pub exterior_side: bool,
    pub surface: Surface,
    /// Surface temperature in degrees C.
    pub temperature: f64,
    /// Solar gain the surface absorbs, in W.
    pub solar_gain: f64,
    /// Solar gain a window passes into its zone, in W.
    pub transmitted_gain: f64,
    /// Net long-wave gain of the surface, in W.
    pub lwr_gain: f64,
    /// Sensible heat equipment gives the surface, in W.
    pub internal_gain: f64,
    /// Radiation through this surface that reaches its zone's air, in W.
    pub radiation_to_zone: f64,
    t_prev: f64,
    t_boundary: f64,
    window_view_factor: f64,
    t_idx: Option<usize>,
    h_idx: Option<usize>,
    /// For a boundary's exterior side: the zone its interior side faces, as
    /// an index into the envelope's zones, and whether it has nodes.
    interior_zone: Option<usize>,
    has_nodes: bool,
    /// For a boundary's interior side: its exterior side, as an index into
    /// the envelope's surfaces.
    outside: Option<usize>,
}

/// The schedule columns an envelope reads.
#[derive(Clone, Debug)]
struct Columns {
    ambient: Column,
    humidity_ratio: Column,
    ground: Option<Column>,
    wind: Option<Column>,
    pressure: Option<Column>,
    sky: Option<Column>,
    occupancy: Option<Column>,
    internal_gains: Option<Column>,
    ventilation: Option<Column>,
    /// Irradiance on each boundary, by the envelope's boundary index.
    irradiance: Vec<Option<Column>>,
}

/// The envelope of a building.
#[derive(Clone, Debug)]
pub struct Envelope {
    rc: RcModel,
    zones: Vec<Zone>,
    boundaries: Vec<Boundary>,
    surfaces: Vec<SurfaceState>,
    /// The surfaces that face outdoors, by index, in boundary order.
    exterior: Vec<usize>,
    /// The living space, as an index into `zones`.
    indoor: usize,
    ext_t_idx: usize,
    gnd_t_idx: Option<usize>,
    n_internal_nodes: usize,
    run_external_rad: bool,
    run_internal_rad: bool,
    occupancy_sensible_gain: f64,
    occupancy_latent_gain: f64,
    /// Heating and cooling setpoints of the HVAC equipment, which decide
    /// when windows open and what counts as unmet load.
    /// The heat equipment gives each input in a step, kept between steps to
    /// save the allocation.
    gains: Vec<f64>,
    /// The first interior wall of the living space, as an index into
    /// `surfaces`: where a heat pump water heater puts part of its heat.
    interior_wall: Option<usize>,
    heating_setpoint: Option<f64>,
    cooling_setpoint: Option<f64>,
    heating_deadband: f64,
    cooling_deadband: f64,
    unmet_hvac_load: f64,
    schedule: Columns,
    row: usize,
    next_row: usize,
    steps: usize,
    warnings: Vec<String>,
}

fn column(
    schedule: &ScheduleTable,
    key: &str,
    steps: usize,
) -> Result<Option<Column>, DwellingError> {
    schedule.for_steps(key, steps)
}

fn required(schedule: &ScheduleTable, key: &str, steps: usize) -> Result<Column, DwellingError> {
    column(schedule, key, steps)?
        .ok_or_else(|| DwellingError::Schedule(format!("no column `{key}` for the envelope")))
}

impl Envelope {
    pub fn new(
        spec: &EnvelopeSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
    ) -> Result<Self, DwellingError> {
        let steps = time.steps;
        let step_s = f64::from(time.step_s);
        let ambient = required(schedule, "Ambient Dry Bulb (C)", steps)?;
        let humidity_ratio = required(schedule, "Ambient Humidity Ratio (-)", steps)?;
        let pressure = column(schedule, "Ambient Pressure (kPa)", steps)?;
        let pressure_0 = pressure.as_ref().map_or(STANDARD_PRESSURE_KPA, |p| p[0]);

        let mut zone_specs: Vec<&ZoneSpec> = spec.zones.iter().collect();
        zone_specs.sort_by_key(|zone| zone.name);
        let mut zones = zone_specs
            .iter()
            .map(|zone| Zone::new(zone, time.step_s, humidity_ratio[0], pressure_0))
            .collect::<Result<Vec<_>, _>>()?;
        let indoor = zones
            .iter()
            .position(|zone| zone.name == ZoneName::Indoor)
            .ok_or_else(|| {
                DwellingError::InvalidRequest("an envelope needs an indoor zone".to_owned())
            })?;

        // OCHRE drops a boundary without area.
        let linear = spec.external_radiation == ExternalRadiation::Linear;
        let boundaries = spec
            .boundaries
            .iter()
            .filter(|b| b.area_m2.iter().fold(0.0, |sum, a| sum + a) != 0.0)
            .map(|b| Boundary::new(b, &spec.location, time.step_s, linear))
            .collect::<Result<Vec<_>, _>>()?;

        let mut surfaces: Vec<SurfaceState> = Vec::new();
        let mut ext_of = Vec::with_capacity(boundaries.len());
        let mut int_of = Vec::with_capacity(boundaries.len());
        let state = |boundary: usize, exterior_side: bool, surface: &Surface| SurfaceState {
            boundary,
            exterior_side,
            surface: surface.clone(),
            temperature: 0.0,
            solar_gain: 0.0,
            transmitted_gain: 0.0,
            lwr_gain: 0.0,
            internal_gain: 0.0,
            radiation_to_zone: 0.0,
            t_prev: 0.0,
            t_boundary: 0.0,
            window_view_factor: 0.0,
            t_idx: None,
            h_idx: None,
            interior_zone: None,
            has_nodes: false,
            outside: None,
        };
        for (i, boundary) in boundaries.iter().enumerate() {
            let outside = surfaces.len();
            ext_of.push(outside);
            surfaces.push(state(i, true, &boundary.ext_surface));
            surfaces[outside].has_nodes = !boundary.nodes.is_empty();
            surfaces[outside].interior_zone = boundary.int_surface.as_ref().and_then(|surface| {
                zones
                    .iter()
                    .position(|zone| zone.name.label() == surface.zone_label)
            });
            int_of.push(boundary.int_surface.as_ref().map(|surface| {
                surfaces.push(state(i, false, surface));
                let inside = surfaces.len() - 1;
                surfaces[inside].outside = Some(outside);
                inside
            }));
        }
        let exterior: Vec<usize> = ext_of
            .iter()
            .copied()
            .filter(|s| surfaces[*s].surface.is_exterior)
            .collect();

        // `Zone.create_surfaces`: a zone's surfaces, interior sides first,
        // with their shares of its long-wave and transmitted solar radiation.
        for zone in &mut zones {
            let label = zone.name.label();
            let facing = |index: &usize| surfaces[*index].surface.zone_label == label;
            zone.surfaces = int_of
                .iter()
                .flatten()
                .copied()
                .filter(facing)
                .chain(ext_of.iter().copied().filter(facing))
                .collect();
            if zone.surfaces.is_empty() {
                continue;
            }
            let of = |f: &dyn Fn(&Surface) -> f64| -> Vec<f64> {
                zone.surfaces
                    .iter()
                    .map(|s| f(&surfaces[*s].surface))
                    .collect()
            };
            zone.radiation = ZoneRadiation::new(
                of(&|s| s.radiation_frac),
                of(&|s| s.radiation_res),
                of(&|s| s.e_factor.unwrap_or(0.0)),
            );
            let emitting = of(&|s| s.area * s.emissivity);
            let total = emitting.iter().fold(0.0, |sum, v| sum + v);
            zone.view_factors = emitting.iter().map(|v| v / total).collect();
            let absorbing = of(&|s| s.area * s.absorptivity);
            let total = absorbing.iter().fold(0.0, |sum, v| sum + v);
            for (s, v) in zone.surfaces.iter().zip(&absorbing) {
                surfaces[*s].window_view_factor = v / total;
            }
            let window_area = zone
                .surfaces
                .iter()
                .filter(|s| boundaries[surfaces[**s].boundary].name == "Window")
                .fold(0.0, |sum, s| sum + surfaces[*s].surface.area);
            if window_area > 0.0 {
                zone.open_window_area = Some(window_area * 0.67 * 0.5 * 0.2);
            }
        }

        // `Envelope.load_rc_data`: one RC network of all boundaries and zones.
        let mut capacitances: Vec<(String, f64)> = Vec::new();
        let mut resistances: Vec<(String, String, f64)> = Vec::new();
        for boundary in &boundaries {
            for (a, b, r) in &boundary.resistors {
                match resistances.iter_mut().find(|(x, y, _)| x == a && y == b) {
                    Some(existing) => {
                        existing.2 = if existing.2 == 0.0 || *r == 0.0 {
                            0.0
                        } else {
                            1.0 / (1.0 / existing.2 + 1.0 / r)
                        };
                    }
                    None => resistances.push((a.clone(), b.clone(), *r)),
                }
            }
            capacitances.extend(
                boundary
                    .capacitors
                    .iter()
                    .map(|(node, c)| (node.clone(), c * 1000.0)),
            );
        }
        capacitances.extend(
            zones
                .iter()
                .map(|zone| (zone.name.label().to_owned(), zone.capacitance * 1000.0)),
        );
        let has_ext_zone = |label: &str| boundaries.iter().any(|b| b.exterior_zone_label == label);
        if !has_ext_zone("EXT") {
            return Err(DwellingError::InvalidRequest(
                "an envelope needs a boundary that faces outdoors".to_owned(),
            ));
        }
        let mut external_nodes = vec!["EXT".to_owned()];
        if has_ext_zone("GND") {
            external_nodes.push("GND".to_owned());
        }
        let energy_flow_states = if spec.component_loads {
            zones[indoor]
                .surfaces
                .iter()
                .map(|s| (surfaces[*s].surface.node.clone(), "LIV".to_owned()))
                .collect()
        } else {
            Vec::new()
        };
        // Heat goes into a boundary only at the nodes behind its surfaces.
        let unused_inputs: Vec<String> = boundaries
            .iter()
            .flat_map(|b| {
                let int_node = b.int_surface.as_ref().map(|s| s.node.as_str());
                b.nodes
                    .iter()
                    .filter(move |node| {
                        *node != &b.ext_surface.node && Some(node.as_str()) != int_node
                    })
                    .map(|node| format!("H_{node}"))
            })
            .collect();
        let n_internal_nodes = capacitances.len();
        let mut rc = RcModel::new(
            &RcParameters {
                capacitances,
                resistances,
                external_nodes,
                energy_flow_states,
                unused_inputs,
            },
            step_s,
        )?;

        let ground = column(schedule, "Ground Temperature (C)", steps)?;
        let space = rc.state_space();
        let gnd_t_idx = space.input_index("T_GND");
        if gnd_t_idx.is_some() && ground.is_none() {
            return Err(DwellingError::Schedule(
                "no column `Ground Temperature (C)` for the envelope".to_owned(),
            ));
        }
        let ext_t_idx = space
            .input_index("T_EXT")
            .expect("a boundary faces outdoors");
        let initial = initial_states(
            space.state_names(),
            space.a_continuous(),
            space.b_continuous(),
            ext_t_idx,
            gnd_t_idx,
            spec.initial_indoor_temperature_c,
            ambient[0],
            ground.as_ref().map_or(10.0, |g| g[0]),
        )?;
        rc.state_space_mut().set_states(&initial);

        let space = rc.state_space();
        for zone in &mut zones {
            let label = zone.name.label();
            zone.t_idx = space
                .state_index(&format!("T_{label}"))
                .expect("every zone is a node");
            zone.h_idx = space
                .input_index(&format!("H_{label}"))
                .expect("every zone takes heat");
            zone.temperature = space.states()[zone.t_idx];
            for s in &zone.surfaces {
                surfaces[*s].temperature = zone.temperature;
                surfaces[*s].t_prev = zone.temperature;
            }
        }
        for s in &exterior {
            surfaces[*s].temperature = ambient[0];
            surfaces[*s].t_prev = ambient[0];
        }
        for surface in &mut surfaces {
            surface.t_idx = space.state_index(&format!("T_{}", surface.surface.node));
            surface.h_idx = space.input_index(&format!("H_{}", surface.surface.node));
        }

        let wind = column(schedule, "Wind Speed (m/s)", steps)?;
        if wind.is_none() && zones.iter().any(Zone::needs_wind) {
            return Err(DwellingError::Schedule(
                "no column `Wind Speed (m/s)` for the envelope".to_owned(),
            ));
        }
        let irradiance = boundaries
            .iter()
            .map(|b| column(schedule, &format!("{} Irradiance (W)", b.name), steps))
            .collect::<Result<Vec<_>, _>>()?;
        let occupancy = &spec.occupancy;
        let gains = vec![0.0; rc.state_space().inputs_init().len()];
        let interior_wall = zones[indoor]
            .surfaces
            .iter()
            .copied()
            .find(|s| boundaries[surfaces[*s].boundary].name == "Interior Wall");
        Ok(Self {
            rc,
            zones,
            boundaries,
            surfaces,
            exterior,
            indoor,
            ext_t_idx,
            gnd_t_idx,
            n_internal_nodes,
            run_external_rad: spec.external_radiation == ExternalRadiation::Full,
            run_internal_rad: spec.internal_radiation == InternalRadiation::Full,
            occupancy_sensible_gain: (occupancy.convective_gain_fraction
                + occupancy.radiative_gain_fraction)
                * occupancy.gain_per_occupant_w,
            occupancy_latent_gain: occupancy.latent_gain_fraction * occupancy.gain_per_occupant_w,
            gains,
            interior_wall,
            heating_setpoint: None,
            cooling_setpoint: None,
            heating_deadband: 0.0,
            cooling_deadband: 0.0,
            unmet_hvac_load: 0.0,
            schedule: Columns {
                ambient,
                humidity_ratio,
                ground,
                wind,
                pressure,
                sky: column(schedule, "Sky Temperature (C)", steps)?,
                occupancy: column(schedule, "Occupancy (Persons)", steps)?,
                internal_gains: column(schedule, "Internal Gains (W)", steps)?,
                ventilation: column(schedule, "Ventilation Rate (cfm)", steps)?,
                irradiance,
            },
            row: 0,
            next_row: 0,
            steps,
            warnings: Vec::new(),
        })
    }

    /// The RC network: its states are the temperatures of every boundary
    /// node and zone, then any energy flows.
    pub fn rc(&self) -> &RcModel {
        &self.rc
    }

    /// The zones, in OCHRE's order: indoor, foundation, garage, attic.
    pub fn zones(&self) -> &[Zone] {
        &self.zones
    }

    /// A zone by name.
    pub fn zone(&self, name: ZoneName) -> Option<&Zone> {
        self.zones.iter().find(|zone| zone.name == name)
    }

    /// A zone by name, to add the gains of equipment to it between
    /// `update_inputs` and `update_model`.
    pub fn zone_mut(&mut self, name: ZoneName) -> Option<&mut Zone> {
        self.zones.iter_mut().find(|zone| zone.name == name)
    }

    pub fn boundaries(&self) -> &[Boundary] {
        &self.boundaries
    }

    /// Every surface of every boundary, exterior side before interior side.
    pub fn surfaces(&self) -> &[SurfaceState] {
        &self.surfaces
    }

    /// "Temperature - Indoor (C)".
    pub fn indoor_temperature_c(&self) -> f64 {
        self.zones[self.indoor].temperature
    }

    /// The inputs of the last `update_model`: the temperatures outdoors and
    /// of the ground, and the heat into every zone and surface node. That of
    /// a zone is OCHRE's "Net Sensible Heat Gain".
    pub fn inputs(&self) -> &[f64] {
        self.rc.state_space().inputs()
    }

    /// OCHRE's "Net Sensible Heat Gain" of each zone in the last
    /// `update_model`, in W, in the order of `zones`.
    pub fn net_sensible_gains_w(&self) -> Vec<f64> {
        let inputs = self.inputs();
        self.zones.iter().map(|zone| inputs[zone.h_idx]).collect()
    }

    /// The setpoint and deadband of the heating equipment, which it gives
    /// each step. With a cooling setpoint too, windows open above the mean
    /// of the two.
    pub fn set_heating_setpoint(&mut self, setpoint_c: f64, deadband_k: f64) {
        self.heating_setpoint = Some(setpoint_c);
        self.heating_deadband = deadband_k;
    }

    /// The setpoint and deadband of the cooling equipment.
    pub fn set_cooling_setpoint(&mut self, setpoint_c: f64, deadband_k: f64) {
        self.cooling_setpoint = Some(setpoint_c);
        self.cooling_deadband = deadband_k;
    }

    /// OCHRE's "Unmet HVAC Load (C)": how far the living space is outside
    /// the comfort band after the last step, negative when too cold.
    pub fn unmet_hvac_load_c(&self) -> f64 {
        self.unmet_hvac_load
    }

    /// The heat in W that brings the living space to `desired_indoor_c` at
    /// the end of the step when it is spread over zones in the given
    /// shares, beyond the inputs already set for the step: what OCHRE's
    /// ideal HVAC equipment solves for. The value is for a share of 1.
    pub fn solve_for_zone_heat(&self, shares: &[(ZoneName, f64)], desired_indoor_c: f64) -> f64 {
        self.rc.solve_for_shares_as_output(
            self.zones[self.indoor].t_idx,
            shares
                .iter()
                .filter_map(|(name, share)| self.zone(*name).map(|zone| (zone.h_idx, *share))),
            desired_indoor_c,
        )
    }

    /// Wet bulb temperature of the living space in degrees C, where its
    /// humidity is modeled.
    pub fn indoor_wet_bulb_c(&self) -> Result<Option<f64>, DwellingError> {
        self.zones[self.indoor]
            .humidity
            .as_ref()
            .map(HumidityModel::wet_bulb_c)
            .transpose()
    }

    /// `Equipment.add_gains_to_zone` for a device in the living space: add
    /// sensible and latent heat in W to the step's gains. The share
    /// `wall_fraction` of the sensible heat goes to the first interior wall
    /// instead of the air, as a heat pump water heater's does; without an
    /// interior wall it goes to the air too.
    pub fn add_indoor_gains(&mut self, sensible_w: f64, latent_w: f64, wall_fraction: f64) {
        let wall = self.interior_wall.filter(|_| wall_fraction != 0.0);
        let zone = &mut self.zones[self.indoor];
        match wall {
            Some(wall) => {
                zone.internal_sens_gain += sensible_w * (1.0 - wall_fraction);
                self.surfaces[wall].internal_gain += sensible_w * wall_fraction;
            }
            None => zone.internal_sens_gain += sensible_w,
        }
        zone.internal_latent_gain += latent_w;
    }

    /// Forget the gains devices added in the step, as OCHRE's dwelling does
    /// before it runs its devices again without a grid. The schedule's
    /// internal gains go with them.
    pub fn reset_equipment_gains(&mut self) {
        for zone in &mut self.zones {
            zone.internal_sens_gain = 0.0;
            zone.internal_latent_gain = 0.0;
            zone.hvac_sens_gain = 0.0;
            zone.hvac_latent_gain = 0.0;
            for s in &zone.surfaces {
                self.surfaces[*s].internal_gain = 0.0;
            }
        }
    }

    /// Warnings raised since the last call, oldest first.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// `Envelope.update_inputs`: read the weather of the next time step and
    /// work out radiation and infiltration from it. Gains of equipment are
    /// reset; they are added to the zones before `update_model`.
    pub fn update_inputs(&mut self) -> Result<(), DwellingError> {
        if self.next_row >= self.steps {
            return Err(DwellingError::State(format!(
                "the envelope is past the last of its {} time steps",
                self.steps
            )));
        }
        self.row = self.next_row;
        self.next_row += 1;
        let row = self.row;
        let pressure = self
            .schedule
            .pressure
            .as_ref()
            .map_or(STANDARD_PRESSURE_KPA, |p| p[row]);

        self.rc.state_space_mut().inputs_init_mut().fill(0.0);
        for zone in &mut self.zones {
            if let Some(humidity) = &mut zone.humidity {
                humidity.latent_gains_init_w = 0.0;
                humidity.set_pressure_pa(pressure * 1000.0);
            }
            zone.radiation_heat = 0.0;
            zone.internal_sens_gain = 0.0;
            zone.internal_latent_gain = 0.0;
            zone.hvac_sens_gain = 0.0;
            zone.hvac_latent_gain = 0.0;
            for s in &zone.surfaces {
                self.surfaces[*s].internal_gain = 0.0;
                self.surfaces[*s].radiation_to_zone = 0.0;
            }
        }

        let t_ext = self.schedule.ambient[row];
        let t_ground = self.schedule.ground.as_ref().map(|g| g[row]);
        let occupancy = self.schedule.occupancy.as_ref().map_or(0.0, |o| o[row]);
        let other_gains = self
            .schedule
            .internal_gains
            .as_ref()
            .map_or(0.0, |g| g[row]);
        let liv_h = self.zones[self.indoor].h_idx;
        let inputs = self.rc.state_space_mut().inputs_init_mut();
        inputs[self.ext_t_idx] = t_ext;
        if let (Some(index), Some(t)) = (self.gnd_t_idx, t_ground) {
            inputs[index] = t;
        }
        inputs[liv_h] += occupancy * self.occupancy_sensible_gain;
        let indoor = &mut self.zones[self.indoor];
        if let Some(humidity) = &mut indoor.humidity {
            humidity.latent_gains_init_w += occupancy * self.occupancy_latent_gain;
        }
        indoor.internal_sens_gain += other_gains;

        self.update_radiation()?;
        self.update_infiltration(pressure)
    }

    /// `Envelope.update_radiation`: solar gains and long-wave exchange of
    /// the exterior surfaces, solar gains through the windows, and the
    /// long-wave exchange among the surfaces of each zone.
    fn update_radiation(&mut self) -> Result<(), DwellingError> {
        let row = self.row;
        let t_ext = self.schedule.ambient[row];
        let t_sky = self
            .schedule
            .sky
            .as_ref()
            .map(|s| s[row])
            .filter(|t| !t.is_nan());
        let Self {
            rc,
            surfaces,
            zones,
            boundaries,
            schedule,
            warnings,
            exterior,
            run_external_rad,
            run_internal_rad,
            ..
        } = self;
        let (states, inputs) = rc.state_space_mut().states_and_inputs_init_mut();

        for &index in exterior.iter() {
            let boundary = surfaces[index].boundary;
            let solar = schedule.irradiance[boundary]
                .as_ref()
                .map_or(0.0, |i| i[row]);
            let surface = &mut surfaces[index];
            surface.solar_gain = solar * surface.surface.absorptivity;
            let mut h_radiation = surface.solar_gain;
            if let Some(t_idx) = surface.t_idx {
                surface.t_boundary = states[t_idx];
            }
            if *run_external_rad {
                if exterior_radiation(surface, t_ext, t_sky) {
                    warnings.push(format!(
                        "Large fluctuations in {} long-wave radiation",
                        boundaries[boundary].name
                    ));
                }
                h_radiation += surface.lwr_gain;
            }
            let to_node = h_radiation * surface.surface.radiation_frac;
            let transmitted = solar * surface.surface.transmittance.unwrap_or(0.0);
            // The zone behind the boundary, for a window and what it lets in.
            let zone = surface.interior_zone;
            if !surface.has_nodes {
                // A window has no node: what it absorbs goes to the zone.
                let zone = zone.expect("a window opens into a zone");
                surface.radiation_to_zone += to_node;
                zones[zone].radiation_heat += to_node;
            } else if let Some(h_idx) = surface.h_idx {
                inputs[h_idx] += to_node;
            }
            surface.transmitted_gain = transmitted;
            if transmitted > 0.0 {
                // Sunlight through a window lands on the zone's surfaces by
                // their area and absorptivity; what a surface does not pass
                // on to its node warms the zone's air.
                let zone = &mut zones[zone.expect("a window opens into a zone")];
                for &s in &zone.surfaces {
                    let lit = &surfaces[s];
                    let factor = transmitted * lit.window_view_factor;
                    let frac = lit.surface.radiation_frac;
                    if let Some(h_idx) = lit.h_idx {
                        inputs[h_idx] += factor * frac;
                    }
                    surfaces[index].radiation_to_zone += factor * (1.0 - frac);
                    zone.radiation_heat += factor * (1.0 - frac);
                }
            }
        }

        for zone in zones.iter_mut() {
            for &s in &zone.surfaces {
                surfaces[s].t_boundary = match (surfaces[s].t_idx, surfaces[s].outside) {
                    (Some(t_idx), _) => states[t_idx],
                    // A window: the node behind its inside is its outside.
                    (None, Some(outside)) => surfaces[outside].temperature,
                    (None, None) => unreachable!("a surface without a node is a window's inside"),
                };
            }
            if *run_internal_rad && !zone.surfaces.is_empty() {
                let radiation = &mut zone.radiation;
                for (k, &s) in zone.surfaces.iter().enumerate() {
                    radiation.t_boundaries[k] = surfaces[s].t_boundary;
                    radiation.temperatures[k] = surfaces[s].temperature;
                    radiation.previous[k] = surfaces[s].t_prev;
                }
                let fluctuating = radiation.balance(
                    zone.name.name(),
                    zone.iterations,
                    zone.temperature,
                    &zone.view_factors,
                )?;
                if fluctuating {
                    warnings.push(format!(
                        "Large fluctuations in {} Zone internal radiation",
                        zone.name.name()
                    ));
                }
                for (k, &s) in zone.surfaces.iter().enumerate() {
                    let surface = &mut surfaces[s];
                    surface.temperature = radiation.temperatures[k];
                    surface.t_prev = radiation.previous[k];
                    surface.lwr_gain = radiation.net_gains[k];
                    let frac = surface.surface.radiation_frac;
                    if let (Some(_), Some(h_idx)) = (surface.t_idx, surface.h_idx) {
                        inputs[h_idx] += surface.lwr_gain * frac;
                    }
                    surface.radiation_to_zone += surface.lwr_gain * (1.0 - frac);
                    zone.radiation_heat += surface.lwr_gain * (1.0 - frac);
                }
            }
            inputs[zone.h_idx] += zone.radiation_heat;
        }
        Ok(())
    }

    /// `Envelope.update_infiltration`: the heat each zone gains from the air
    /// it exchanges with the outdoors, limited to what would bring the zone
    /// to the outdoor temperature in one step.
    fn update_infiltration(&mut self, pressure_kpa: f64) -> Result<(), DwellingError> {
        let row = self.row;
        let t_ext = self.schedule.ambient[row];
        let w_amb = self.schedule.humidity_ratio[row];
        let wind_speed = self.schedule.wind.as_ref().map_or(0.0, |w| w[row]);
        let vent_cfm = self.schedule.ventilation.as_ref().map_or(0.0, |v| v[row]);
        let density = dry_air_density(t_ext, w_amb, pressure_kpa)?;
        let t_base = match (self.heating_setpoint, self.cooling_setpoint) {
            (Some(heating), Some(cooling)) => Some((heating + cooling) / 2.0),
            _ => None,
        };
        for z in 0..self.zones.len() {
            let (t_idx, h_idx) = (self.zones[z].t_idx, self.zones[z].h_idx);
            let mut h_limit = self.rc.solve_for_input_as_output(t_idx, h_idx, t_ext);
            // Gains that work against the infiltration leave room for more.
            let ext_gains = self.rc.state_space().inputs_init()[h_idx];
            let zone = &mut self.zones[z];
            if (zone.temperature < t_ext) ^ (ext_gains > 0.0) {
                h_limit -= ext_gains;
            }
            let t_zone = zone.temperature;
            let h_inf = if zone.name == ZoneName::Indoor {
                zone.update_infiltration(
                    t_ext,
                    t_zone,
                    wind_speed,
                    density,
                    w_amb,
                    Some(h_limit),
                    vent_cfm,
                    t_base,
                )
            } else {
                zone.update_infiltration(
                    t_ext,
                    t_zone,
                    wind_speed,
                    density,
                    w_amb,
                    Some(h_limit),
                    0.0,
                    None,
                )
            };
            self.rc.state_space_mut().inputs_init_mut()[h_idx] += h_inf;
        }
        Ok(())
    }

    /// `Envelope.update_model`: add the gains of equipment to the step's
    /// inputs and compute the next temperatures.
    pub fn update_model(&mut self) {
        let Self {
            rc,
            surfaces,
            zones,
            gains,
            ..
        } = self;
        gains.fill(0.0);
        for zone in zones.iter_mut() {
            gains[zone.h_idx] += zone.internal_sens_gain + zone.hvac_sens_gain;
            for &s in &zone.surfaces {
                if let Some(h_idx) = surfaces[s].h_idx {
                    gains[h_idx] += surfaces[s].internal_gain;
                }
            }
            if let Some(humidity) = &mut zone.humidity {
                humidity.latent_gains_w = humidity.latent_gains_init_w;
                humidity.latent_gains_w += zone.internal_latent_gain + zone.hvac_latent_gain;
            }
        }
        rc.state_space_mut().update_model_plus(gains);
    }

    /// `Envelope.update_results`: check the next temperatures, make them the
    /// temperatures, and update each zone's humidity.
    pub fn update_results(&mut self) -> Result<(), DwellingError> {
        let next = self.rc.state_space().next_states();
        let t_liv = next[self.zones[self.indoor].t_idx];
        if !(t_liv > -20.0 && t_liv < 50.0) {
            return Err(DwellingError::Numerical(format!(
                "Extreme indoor temperature ({t_liv}) C"
            )));
        }
        if self.cooling_setpoint.is_some_and(|_| t_liv > 30.0)
            || self.heating_setpoint.is_some_and(|_| t_liv < 10.0)
        {
            self.warnings
                .push(format!("Extreme indoor temperature ({t_liv}) C"));
        }
        let nodes = &next[..self.n_internal_nodes];
        let t_min = nodes.iter().copied().fold(f64::INFINITY, f64::min);
        let t_max = nodes.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if t_min < -55.0 || t_max > 130.0 {
            return Err(DwellingError::Numerical(format!(
                "Extreme envelope temperatures: {t_min} to {t_max} C"
            )));
        }
        if t_min < -40.0 || t_max > 110.0 {
            self.warnings.push(format!(
                "Extreme envelope temperatures: {t_min} to {t_max} C"
            ));
        }
        self.rc.state_space_mut().update_results();
        let states = self.rc.state_space().states();
        for zone in &mut self.zones {
            zone.temperature = states[zone.t_idx];
            if let Some(humidity) = &mut zone.humidity {
                humidity.update(zone.temperature)?;
            }
        }
        // Negative when too cold, positive when too warm.
        self.unmet_hvac_load = 0.0;
        if let Some(setpoint) = self.cooling_setpoint {
            self.unmet_hvac_load += (t_liv - (setpoint + self.cooling_deadband / 2.0)).max(0.0);
        }
        if let Some(setpoint) = self.heating_setpoint {
            self.unmet_hvac_load -= ((setpoint - self.heating_deadband / 2.0) - t_liv).max(0.0);
        }
        Ok(())
    }
}

/// `BoundarySurface.calculate_exterior_radiation`: the long-wave exchange of
/// a surface outdoors with the air and the sky, and the surface temperature
/// that goes with it, relaxed toward balance a few times per time step.
/// Returns whether the temperature moved by more than 5 K in an iteration.
fn exterior_radiation(state: &mut SurfaceState, t_ext: f64, t_sky: Option<f64>) -> bool {
    let surface = &state.surface;
    let e_factor = surface.e_factor.unwrap_or(0.0);
    let from_air = fourth(t_ext + KELVIN);
    let incoming = match t_sky {
        None => e_factor * from_air,
        Some(t_sky) => {
            e_factor
                * ((1.0 - surface.sky_view_factor) * from_air
                    + surface.sky_view_factor * fourth(t_sky + KELVIN))
        }
    };
    // The surface temperature without radiation.
    let t_init = surface.radiation_frac * state.t_boundary + (1.0 - surface.radiation_frac) * t_ext;
    let mut fluctuating = false;
    for _ in 0..surface.iterations {
        let t = state.temperature;
        state.lwr_gain = incoming - e_factor * fourth(t + KELVIN);
        let balanced = (t_init + (state.solar_gain + state.lwr_gain) * surface.radiation_res)
            .max(t - 2.0)
            .min(t + 2.0);
        let relaxed = t + 0.5 * (balanced - t) + 0.1 * (t - state.t_prev);
        state.t_prev = t;
        state.temperature = relaxed;
        let error = (state.temperature - state.t_prev).abs();
        if error < 0.01 {
            break;
        }
        if error > 5.0 {
            fluctuating = true;
        }
    }
    state.lwr_gain = incoming - e_factor * fourth(state.temperature + KELVIN);
    fluctuating
}

/// `Envelope.initialize_state`: every temperature at its steady state for a
/// given indoor, outdoor and ground temperature; energy flows at zero.
#[allow(clippy::too_many_arguments)]
fn initial_states(
    state_names: &[String],
    a_c: &Matrix,
    b_c: &Matrix,
    ext_input: usize,
    gnd_input: Option<usize>,
    indoor: f64,
    outdoor: f64,
    ground: f64,
) -> Result<Vec<f64>, DwellingError> {
    let liv = state_names
        .iter()
        .position(|name| name == "T_LIV")
        .ok_or_else(|| {
            DwellingError::InvalidRequest("an envelope needs an indoor zone".to_owned())
        })?;
    // The indoor temperature moves from the states to the inputs.
    let keep: Vec<usize> = (0..state_names.len())
        .filter(|i| *i != liv && !state_names[*i].starts_with("H_"))
        .collect();
    let mut known = vec![(None, indoor), (Some(ext_input), outdoor)];
    if let Some(index) = gnd_input {
        known.push((Some(index), ground));
    }
    let n = keep.len();
    let mut a = Matrix::zeros(n, n);
    let mut b = Matrix::zeros(n, known.len());
    for (i, row) in keep.iter().enumerate() {
        for (j, col) in keep.iter().enumerate() {
            a[(i, j)] = a_c[(*row, *col)];
        }
        for (j, (input, _)) in known.iter().enumerate() {
            b[(i, j)] = match input {
                None => a_c[(*row, liv)],
                Some(input) => b_c[(*row, *input)],
            };
        }
    }
    let inverse = a.inverse().ok_or_else(|| {
        DwellingError::Numerical(
            "the envelope has no steady state: a node is not connected".to_owned(),
        )
    })?;
    let u: Vec<f64> = known.iter().map(|(_, value)| *value).collect();
    let steady = inverse.scaled(-1.0).mul(&b).mul_vec(&u);
    let mut states = vec![0.0; state_names.len()];
    states[liv] = indoor;
    for (value, index) in steady.iter().zip(&keep) {
        states[*index] = *value;
    }
    Ok(states)
}

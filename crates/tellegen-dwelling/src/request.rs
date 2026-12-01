//! The dwelling description: what the caller asks for, with every default
//! resolved by `serde`.

use serde::{Deserialize, Serialize};

use crate::equipment::EndUse;
use crate::error::DwellingError;
use crate::zip::{ZipAssignment, ZipModel};

/// The time grid of a run: equal steps, counted from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TimeGrid {
    /// Length of a time step in seconds, OCHRE's `time_res`.
    pub step_s: u32,
    /// Number of time steps, OCHRE's `duration` over `time_res`.
    pub steps: usize,
}

/// Where the per-unit voltage given to a dwelling goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VoltageInput {
    /// As OCHRE 0.9.2 behaves: the dwelling reads the voltage and reacts to a
    /// dead grid, but no device sees it, so power does not depend on voltage.
    /// `Simulator.update_inputs` copies only the schedule columns a device
    /// declares, and no device declares "Voltage (-)".
    #[default]
    DwellingOnly,
    /// Every device's ZIP model sees the voltage. A deviation from OCHRE
    /// 0.9.2 as a whole; the ZIP equations themselves are compared with it.
    Equipment,
}

/// Choices where this crate can leave OCHRE 0.9.2. The defaults reproduce it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ModelOptions {
    #[serde(default)]
    pub voltage_input: VoltageInput,
    #[serde(default)]
    pub zip_assignment: ZipAssignment,
}

impl ModelOptions {
    /// True when every choice is OCHRE's, so results are comparable with it.
    pub fn is_ochre(&self) -> bool {
        *self == Self::default()
    }
}

/// The ZIP data of a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ZipChoice {
    /// The row of OCHRE's ZIP table for the device's name, or none when the
    /// table has no such row. This is what an OCHRE dwelling does.
    #[default]
    Table,
    /// No ZIP data: no reactive power and no voltage dependence.
    None,
    Custom(ZipModel),
}

fn default_scheduled_end_use() -> EndUse {
    EndUse::Other
}

/// A load that follows the schedule columns `<name> (kW)` and
/// `<name> (therms/hour)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ScheduledLoadSpec {
    /// The equipment name, which selects the schedule columns and the ZIP
    /// table row.
    pub name: String,
    /// `lighting` for OCHRE's `LightingLoad`, `other` for `ScheduledLoad`.
    #[serde(default = "default_scheduled_end_use")]
    pub end_use: EndUse,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "<end use> Minimum On Time", in seconds where OCHRE takes minutes.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "<end use> Minimum Off Time", in seconds where OCHRE takes minutes.
    #[serde(default)]
    pub min_off_s: u64,
}

impl ScheduledLoadSpec {
    /// A load named `name` with OCHRE's defaults.
    pub fn new(name: impl Into<String>, end_use: EndUse) -> Self {
        Self {
            name: name.into(),
            end_use,
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

fn default_water_heater_name() -> String {
    "Electric Resistance Water Heater".to_owned()
}

fn default_tank_nodes() -> usize {
    2
}

fn default_efficiency() -> f64 {
    1.0
}

fn default_capacity_w() -> f64 {
    crate::water_heater::DEFAULT_CAPACITY_W
}

fn default_max_tank_temperature_c() -> f64 {
    crate::water_heater::DEFAULT_MAX_TANK_TEMPERATURE_C
}

/// A hot water tank, in OCHRE's property names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WaterTankSpec {
    /// "Tank Volume (L)".
    pub volume_l: f64,
    /// "Tank Height (m)".
    pub height_m: f64,
    /// "UA (W/K)": the tank's heat loss, spread over its surface.
    #[serde(default)]
    pub ua_w_per_k: Option<f64>,
    /// "Heat Transfer Coefficient (W/m^2/K)"; it takes precedence over the UA.
    #[serde(default)]
    pub heat_transfer_coefficient_w_per_m2_k: Option<f64>,
    /// OCHRE's `water_nodes`: 1, 2 (a third of the volume above two thirds,
    /// the default) or more equal nodes; 12 is OCHRE's stratified tank.
    #[serde(default = "default_tank_nodes")]
    pub nodes: usize,
    /// "Initial Temperature (C)"; a tenth of the deadband below the setpoint
    /// when absent.
    #[serde(default)]
    pub initial_temperature_c: Option<f64>,
    /// "Mixed Delivery Temperature (C)" of fixtures; 105 degrees F when absent.
    #[serde(default)]
    pub mixed_delivery_temperature_c: Option<f64>,
}

/// An electric resistance water heater. It reads the schedule columns
/// `Water Heating (L/min)`, `Clothes Washer (L/min)`, `Dishwasher (L/min)`,
/// `Mains Temperature (C)` and `Zone Temperature (C)`, and, when present,
/// `Water Heating Setpoint (C)`, `Water Heating Deadband (C)` and
/// `Water Heating Max Power (kW)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ElectricResistanceWaterHeaterSpec {
    /// The equipment name, which selects the ZIP table row.
    #[serde(default = "default_water_heater_name")]
    pub name: String,
    pub tank: WaterTankSpec,
    /// "Setpoint Temperature (C)".
    pub setpoint_c: f64,
    /// "Deadband Temperature (C)": the thermostat calls below the setpoint
    /// less this. 5.56 K when absent.
    #[serde(default)]
    pub deadband_k: Option<f64>,
    /// "Capacity (W)" of each element.
    #[serde(default = "default_capacity_w")]
    pub capacity_w: f64,
    /// "Efficiency (-)".
    #[serde(default = "default_efficiency")]
    pub efficiency: f64,
    /// "Max Tank Temperature (C)": the highest setpoint a control signal can
    /// ask for; 140 degrees F when absent.
    #[serde(default = "default_max_tank_temperature_c")]
    pub max_tank_temperature_c: f64,
    /// "Max Setpoint Ramp Rate (C/min)".
    #[serde(default)]
    pub max_setpoint_ramp_rate_c_per_min: Option<f64>,
    /// "Max Power (kW)".
    #[serde(default)]
    pub max_power_kw: Option<f64>,
    /// Deliver the exact heat the tank needs each step instead of switching
    /// the elements with a thermostat. OCHRE's default: at time steps of five
    /// minutes and more.
    #[serde(default)]
    pub use_ideal_capacity: Option<bool>,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Water Heating Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Water Heating Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl ElectricResistanceWaterHeaterSpec {
    /// A heater with OCHRE's defaults around `tank` and a setpoint.
    pub fn new(tank: WaterTankSpec, setpoint_c: f64) -> Self {
        Self {
            name: default_water_heater_name(),
            tank,
            setpoint_c,
            deadband_k: None,
            capacity_w: default_capacity_w(),
            efficiency: default_efficiency(),
            max_tank_temperature_c: default_max_tank_temperature_c(),
            max_setpoint_ramp_rate_c_per_min: None,
            max_power_kw: None,
            use_ideal_capacity: None,
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

/// One device of a dwelling.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EquipmentSpec {
    Scheduled(ScheduledLoadSpec),
    ElectricResistanceWaterHeater(ElectricResistanceWaterHeaterSpec),
}

impl EquipmentSpec {
    pub fn name(&self) -> &str {
        match self {
            EquipmentSpec::Scheduled(spec) => &spec.name,
            EquipmentSpec::ElectricResistanceWaterHeater(spec) => &spec.name,
        }
    }
}

fn default_name() -> String {
    "dwelling".to_owned()
}

/// A dwelling: a time grid and the devices behind one meter. Devices update
/// in the order given, as an OCHRE dwelling updates its equipment in the
/// order it holds them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DwellingSpec {
    #[serde(default = "default_name")]
    pub name: String,
    pub time: TimeGrid,
    pub equipment: Vec<EquipmentSpec>,
    #[serde(default)]
    pub options: ModelOptions,
}

impl DwellingSpec {
    /// Parse a description from JSON.
    pub fn from_json(text: &str) -> Result<Self, DwellingError> {
        serde_json::from_str(text).map_err(|e| DwellingError::InvalidRequest(e.to_string()))
    }

    pub(crate) fn validate(&self) -> Result<(), DwellingError> {
        if self.time.step_s == 0 {
            return Err(DwellingError::InvalidRequest(
                "time.step_s must be positive".to_owned(),
            ));
        }
        if self.time.steps == 0 {
            return Err(DwellingError::InvalidRequest(
                "time.steps must be positive".to_owned(),
            ));
        }
        for (i, spec) in self.equipment.iter().enumerate() {
            let name = spec.name();
            if name.is_empty() {
                return Err(DwellingError::InvalidRequest(format!(
                    "equipment[{i}] has an empty name"
                )));
            }
            if self.equipment[..i].iter().any(|other| other.name() == name) {
                return Err(DwellingError::InvalidRequest(format!(
                    "equipment name `{name}` appears more than once"
                )));
            }
        }
        Ok(())
    }
}

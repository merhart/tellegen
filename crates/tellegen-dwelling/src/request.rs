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

/// One device of a dwelling.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EquipmentSpec {
    Scheduled(ScheduledLoadSpec),
}

impl EquipmentSpec {
    pub fn name(&self) -> &str {
        match self {
            EquipmentSpec::Scheduled(spec) => &spec.name,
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

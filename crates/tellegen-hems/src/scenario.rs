//! What a run is given: a dwelling and the signals around it.

use serde::{Deserialize, Serialize};
use tellegen_dwelling::{DwellingSpec, ScheduleTable};

use crate::run::BenchError;

/// Series a strategy reacts to or the dwelling needs, one value per time
/// step. An empty series stands for its default at every step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signals {
    /// Price of energy taken from the grid, per kWh. Zero when empty.
    #[serde(default)]
    pub import_price: Vec<f64>,
    /// Price paid for energy fed into the grid, per kWh. Zero when empty.
    #[serde(default)]
    pub export_price: Vec<f64>,
    /// How many steps of prices beyond the present one a strategy sees. A
    /// time-of-use tariff is known far ahead; a real-time price is not.
    #[serde(default)]
    pub price_horizon_steps: usize,
    /// Per-unit voltage at the meter; 1 when empty, and 0 for a dead grid.
    #[serde(default)]
    pub voltage_pu: Vec<f64>,
    /// Air temperature around the dwelling's indoor devices, in degrees C.
    /// When empty the devices read their schedule columns.
    #[serde(default)]
    pub indoor_temperature_c: Vec<f64>,
    /// Wet bulb temperature there, which a heat pump water heater needs.
    #[serde(default)]
    pub indoor_wet_bulb_temperature_c: Vec<f64>,
}

/// One case for a strategy to be run on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    #[serde(default)]
    pub name: String,
    pub dwelling: DwellingSpec,
    /// The dwelling's schedule table: loads, PV power, water draws.
    pub schedule: ScheduleTable,
    #[serde(default)]
    pub signals: Signals,
}

impl Scenario {
    /// Parse a scenario from JSON.
    pub fn from_json(text: &str) -> Result<Self, BenchError> {
        serde_json::from_str(text).map_err(|e| BenchError::Scenario(e.to_string()))
    }

    pub(crate) fn validate(&self) -> Result<(), BenchError> {
        let steps = self.dwelling.time.steps;
        let signals = &self.signals;
        for (name, series) in [
            ("import_price", &signals.import_price),
            ("export_price", &signals.export_price),
            ("voltage_pu", &signals.voltage_pu),
            ("indoor_temperature_c", &signals.indoor_temperature_c),
            (
                "indoor_wet_bulb_temperature_c",
                &signals.indoor_wet_bulb_temperature_c,
            ),
        ] {
            if !series.is_empty() && series.len() != steps {
                return Err(BenchError::Scenario(format!(
                    "signal `{name}` has {} values for {steps} time steps",
                    series.len()
                )));
            }
        }
        Ok(())
    }
}

/// The value of a series at a step, or its default when the series is empty.
pub(crate) fn at(series: &[f64], step: usize, default: f64) -> f64 {
    series.get(step).copied().unwrap_or(default)
}

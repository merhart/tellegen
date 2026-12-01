//! The schedule table: one value per time step for each named column.
//!
//! Columns carry OCHRE's names and units, `MELs (kW)` or
//! `Gas Grill (therms/hour)`, so a schedule OCHRE resolved for the same time
//! grid can be used as it is. Resampling a schedule to the time grid is the
//! host's work; the table holds values already on it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::DwellingError;

/// Named columns of equal length. It travels beside the dwelling description,
/// not inside it, so a description stays small.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct ScheduleTable {
    columns: BTreeMap<String, Vec<f64>>,
}

impl ScheduleTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse a JSON object of column name to array of numbers.
    pub fn from_json(text: &str) -> Result<Self, DwellingError> {
        serde_json::from_str(text).map_err(|e| DwellingError::Schedule(e.to_string()))
    }

    /// Add or replace a column.
    pub fn insert(&mut self, name: impl Into<String>, values: Vec<f64>) {
        self.columns.insert(name.into(), values);
    }

    pub fn column(&self, name: &str) -> Option<&[f64]> {
        self.columns.get(name).map(Vec::as_slice)
    }
}

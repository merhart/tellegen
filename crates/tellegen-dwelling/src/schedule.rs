//! The schedule table: one value per time step for each named column.
//!
//! Columns carry OCHRE's names and units, `MELs (kW)` or
//! `Gas Grill (therms/hour)`, so a schedule OCHRE resolved for the same time
//! grid can be used as it is. Resampling a schedule to the time grid is the
//! host's work; the table holds values already on it.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::DwellingError;

/// Named columns of equal length. It travels beside the dwelling description,
/// not inside it, so a description stays small.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct ScheduleTable {
    columns: BTreeMap<String, Column>,
}

/// One column of a schedule. The devices that read a column share it with
/// the table instead of copying it, and tables can share one too: the
/// weather of a street is held once for all its dwellings when each table
/// is given a clone of the same `Column`.
pub type Column = Arc<[f64]>;

impl ScheduleTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse a JSON object of column name to array of numbers.
    pub fn from_json(text: &str) -> Result<Self, DwellingError> {
        serde_json::from_str(text).map_err(|e| DwellingError::Schedule(e.to_string()))
    }

    /// Add or replace a column: a `Vec<f64>`, or a [`Column`] that other
    /// tables hold too.
    pub fn insert(&mut self, name: impl Into<String>, values: impl Into<Column>) {
        self.columns.insert(name.into(), values.into());
    }

    pub fn column(&self, name: &str) -> Option<&[f64]> {
        self.columns.get(name).map(|values| &**values)
    }

    /// A column to hold on to, shared with the table.
    pub fn shared(&self, name: &str) -> Option<Column> {
        self.columns.get(name).cloned()
    }

    /// The column `key` for a run of `steps` time steps, shared with the
    /// table; none when the table has no such column, and an error when it
    /// has another length.
    pub(crate) fn for_steps(
        &self,
        key: &str,
        steps: usize,
    ) -> Result<Option<Column>, DwellingError> {
        match self.columns.get(key) {
            None => Ok(None),
            Some(values) if values.len() == steps => Ok(Some(Arc::clone(values))),
            Some(values) => Err(DwellingError::Schedule(format!(
                "column `{key}` has {} values for {steps} time steps",
                values.len()
            ))),
        }
    }
}

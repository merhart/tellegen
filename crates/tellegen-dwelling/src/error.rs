//! The crate's error surface. A plain enum with a `Display` so a WebAssembly
//! edge maps it to a string; no `thiserror` dependency.

use std::fmt;

/// Why a dwelling could not be built or stepped. Every variant is a
/// caller-visible condition, not a panic.
#[derive(Clone, Debug, PartialEq)]
pub enum DwellingError {
    /// The dwelling description failed validation.
    InvalidRequest(String),
    /// The schedule table lacks a column, or a column has the wrong length.
    Schedule(String),
    /// A device model stopped on a value OCHRE also refuses, such as a
    /// scheduled power above 40 kW.
    Model { equipment: String, message: String },
    /// The dwelling was driven out of order or past the end of its time grid.
    State(String),
    /// A numerical model could not be built or advanced, such as an RC
    /// network with a non-positive resistance.
    Numerical(String),
}

impl fmt::Display for DwellingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DwellingError::InvalidRequest(m) => write!(f, "invalid request: {m}"),
            DwellingError::Schedule(m) => write!(f, "schedule: {m}"),
            DwellingError::Model { equipment, message } => write!(f, "{equipment}: {message}"),
            DwellingError::State(m) => write!(f, "dwelling state: {m}"),
            DwellingError::Numerical(m) => write!(f, "numerical model: {m}"),
        }
    }
}

impl std::error::Error for DwellingError {}

impl DwellingError {
    /// The machine readable code a host switches on.
    pub fn code(&self) -> &'static str {
        match self {
            DwellingError::InvalidRequest(_) => "invalid_request",
            DwellingError::Schedule(_) => "schedule",
            DwellingError::Model { .. } => "model",
            DwellingError::State(_) => "state",
            DwellingError::Numerical(_) => "numerical",
        }
    }
}

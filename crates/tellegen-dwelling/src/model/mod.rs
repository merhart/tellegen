//! The numerical models devices are built from: a discrete-time state-space
//! model, the resistor-capacitor networks OCHRE uses for water tanks, battery
//! temperature and the building envelope, the stratified water tank, and
//! the humidity of a zone's air with the psychrometric functions behind it,
//! and a cooling coil's split between cooling and drying.
//!
//! Translated from `ochre/Models` and `ochre/utils` of OCHRE 0.9.2 (BSD-3-Clause,
//! `licenses/OCHRE-LICENSE`).

pub mod coil;
pub mod humidity;
pub mod linalg;
pub mod power;
pub mod psychro;
pub mod rc;
pub mod state_space;
pub mod water;

pub use humidity::HumidityModel;
pub use linalg::Matrix;
pub use rc::{RcModel, RcParameters};
pub use state_space::{discretize, StateSpaceModel};
pub use water::{StratifiedWaterModel, TankLoss, WaterInputs, WaterTank};

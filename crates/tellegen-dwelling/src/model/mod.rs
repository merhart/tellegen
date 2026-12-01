//! The numerical models devices are built from: a discrete-time state-space
//! model, the resistor-capacitor networks OCHRE uses for water tanks, battery
//! temperature and the building envelope, and the stratified water tank.
//!
//! Translated from `ochre/Models` of OCHRE 0.9.2 (BSD-3-Clause,
//! `licenses/OCHRE-LICENSE`).

pub mod linalg;
pub mod rc;
pub mod state_space;
pub mod water;

pub use linalg::Matrix;
pub use rc::{RcModel, RcParameters};
pub use state_space::{discretize, StateSpaceModel};
pub use water::{StratifiedWaterModel, TankLoss, WaterInputs, WaterTank};

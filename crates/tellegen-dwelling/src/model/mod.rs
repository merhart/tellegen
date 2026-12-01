//! The numerical models devices are built from: a discrete-time state-space
//! model and the resistor-capacitor networks OCHRE uses for water tanks,
//! battery temperature and the building envelope.
//!
//! Translated from `ochre/Models` of OCHRE 0.9.2 (BSD-3-Clause,
//! `licenses/OCHRE-LICENSE`).

pub mod linalg;
pub mod rc;
pub mod state_space;

pub use linalg::Matrix;
pub use rc::{RcModel, RcParameters};
pub use state_space::{discretize, StateSpaceModel};

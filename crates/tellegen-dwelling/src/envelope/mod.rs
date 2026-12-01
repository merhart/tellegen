//! The building envelope: its boundaries (walls, roofs, floors, windows,
//! furniture) and, in time, its zones and their heat balance.
//!
//! Translated from `ochre/Models/Envelope.py` and `ochre/utils/envelope.py`
//! of OCHRE 0.9.2 (BSD-3-Clause, `licenses/OCHRE-LICENSE`). So far the
//! boundaries are translated: each as a chain of resistors and capacitors
//! with a surface at either end. The zones, infiltration, radiation and the
//! envelope's own time step are not yet.
//!
//! A boundary is described as OCHRE has it after `get_boundary_rc_values`:
//! with the resistances and capacitances of its material layers looked up.
//! That lookup, from construction and insulation names in OCHRE's material
//! tables, is not translated.

pub mod boundary;

pub use boundary::{Boundary, BoundarySpec, Location, Surface};

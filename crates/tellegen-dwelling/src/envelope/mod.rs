//! The building envelope: its boundaries (walls, roofs, floors, windows,
//! furniture), its zones and their heat balance.
//!
//! Translated from `ochre/Models/Envelope.py` and `ochre/utils/envelope.py`
//! of OCHRE 0.9.2 (BSD-3-Clause, `licenses/OCHRE-LICENSE`): the boundaries,
//! each a chain of resistors and capacitors with a surface at either end;
//! the zones with their infiltration and ventilation; and the envelope that
//! joins them into one RC network and steps it with the weather.
//!
//! A boundary is described as OCHRE has it after `get_boundary_rc_values`:
//! with the resistances and capacitances of its material layers looked up.
//! That lookup, from construction and insulation names in OCHRE's material
//! tables, is not translated.

pub mod boundary;
pub mod model;
pub mod zone;

pub use boundary::{Boundary, BoundarySpec, Location, Surface};
pub use model::{
    Envelope, EnvelopeSpec, ExternalRadiation, InternalRadiation, OccupancySpec, SurfaceState,
};
pub use zone::{InfiltrationMethod, Zone, ZoneName, ZoneSpec};

//! The ZIP voltage model of a device: real and reactive power as a quadratic
//! in per-unit voltage, plus a power factor at nominal voltage.
//!
//! Translated from `Equipment.run_zip` and `ZIP Parameters.csv` of OCHRE
//! 0.9.2 (BSD-3-Clause, `licenses/OCHRE-LICENSE`).

use serde::{Deserialize, Serialize};

/// ZIP coefficients and power factor of one device, named as the columns of
/// OCHRE's `ZIP Parameters.csv`: constant impedance, current and power
/// fractions for real (`p`) and reactive (`q`) power.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ZipModel {
    pub zp: f64,
    pub ip: f64,
    pub pp: f64,
    pub zq: f64,
    pub iq: f64,
    pub pq: f64,
    /// Power factor at nominal voltage.
    pub pf: f64,
}

/// Which coefficients scale which power away from nominal voltage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ZipAssignment {
    /// As OCHRE 0.9.2 computes it: `Equipment.run_zip` scales real power with
    /// the reactive coefficients (`Zq`, `Iq`, `Pq`) and reactive power with
    /// the real ones (`Zp`, `Ip`, `Pp`).
    #[default]
    AsOchre,
    /// Real power with the real coefficients and reactive power with the
    /// reactive ones. A deviation from OCHRE 0.9.2, not compared with it.
    Corrected,
}

/// The rows of OCHRE's `ZIP Parameters.csv` marked "Included in OCHRE", in
/// file order: equipment name, then `Zp, Ip, Pp, Zq, Iq, Pq, pf`. The file
/// cites Hajagos and Danai (1998), Bokhari et al. (2014), Arif et al. (2013)
/// and Lu et al. (2008) per row.
const TABLE: &[(&str, [f64; 7])] = &[
    (
        "ASHP Heater",
        [0.72, -0.98, 1.26, 14.78, -23.71, 9.93, 0.84],
    ),
    (
        "MSHP Heater",
        [0.72, -0.98, 1.26, 14.78, -23.71, 9.93, 0.84],
    ),
    (
        "Electric Baseboard",
        [0.92, 0.1, -0.02, 0.15, 0.86, -0.01, 1.0],
    ),
    (
        "Electric Furnace",
        [0.92, 0.1, -0.02, 0.15, 0.86, -0.01, 1.0],
    ),
    (
        "Electric Boiler",
        [0.92, 0.1, -0.02, 0.15, 0.86, -0.01, 1.0],
    ),
    (
        "Air Conditioner",
        [1.6, -2.69, 2.09, 12.53, -21.11, 9.58, 0.96],
    ),
    ("ASHP Cooler", [1.6, -2.69, 2.09, 12.53, -21.11, 9.58, 0.96]),
    ("MSHP Cooler", [1.6, -2.69, 2.09, 12.53, -21.11, 9.58, 0.96]),
    ("Room AC", [1.6, -2.69, 2.09, 12.53, -21.11, 9.58, 0.96]),
    ("Ideal Cooler", [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0]),
    ("Ideal Heater", [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0]),
    (
        "Electric Resistance Water Heater",
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0],
    ),
    (
        "Heat Pump Water Heater",
        [0.825, -0.44, 0.615, 7.465, -11.425, 4.96, 0.97],
    ),
    (
        "Clothes Washer",
        [0.05, 0.31, 0.64, -0.56, 2.2, -0.64, 0.65],
    ),
    ("Clothes Dryer", [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.99]),
    ("Dishwasher", [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.99]),
    (
        "Refrigerator",
        [5.03, -8.48, 4.45, 17.44, -28.62, 12.18, 0.8],
    ),
    ("Freezer", [5.03, -8.48, 4.45, 17.44, -28.62, 12.18, 0.8]),
    ("Range", [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0]),
    ("Lighting", [0.54, 0.5, -0.04, 0.46, 0.51, 0.03, 1.0]),
    (
        "Exterior Lighting",
        [0.54, 0.5, -0.04, 0.46, 0.51, 0.03, 1.0],
    ),
    ("Garage Lighting", [0.54, 0.5, -0.04, 0.46, 0.51, 0.03, 1.0]),
    (
        "Basement Lighting",
        [0.54, 0.5, -0.04, 0.46, 0.51, 0.03, 1.0],
    ),
    (
        "MELs",
        [0.36147, -0.08583, 0.72436, 8.39985, -14.1677, 6.76785, 0.8],
    ),
    (
        "Basement MELs",
        [0.36147, -0.08583, 0.72436, 8.39985, -14.1677, 6.76785, 0.8],
    ),
    (
        "Ventilation Fan",
        [0.26, 0.9, -0.16, 0.5, 0.62, -0.12, 0.87],
    ),
    ("Ceiling Fan", [0.26, 0.9, -0.16, 0.5, 0.62, -0.12, 0.87]),
    ("Pool Heater", [0.92, 0.1, -0.02, 0.15, 0.86, -0.01, 1.0]),
    ("Pool Pump", [0.72, -0.98, 1.26, 14.78, -23.71, 9.93, 0.84]),
    ("Spa Heater", [0.92, 0.1, -0.02, 0.15, 0.86, -0.01, 1.0]),
    ("Spa Pump", [0.72, -0.98, 1.26, 14.78, -23.71, 9.93, 0.84]),
    ("Well Pump", [0.72, -0.98, 1.26, 14.78, -23.71, 9.93, 0.84]),
];

impl ZipModel {
    fn from_row(v: &[f64; 7]) -> Self {
        Self {
            zp: v[0],
            ip: v[1],
            pp: v[2],
            zq: v[3],
            iq: v[4],
            pq: v[5],
            pf: v[6],
        }
    }

    /// Every row of the table, in OCHRE's file order.
    pub fn table() -> impl Iterator<Item = (&'static str, ZipModel)> {
        TABLE.iter().map(|(name, v)| (*name, Self::from_row(v)))
    }

    /// The table row for an equipment name, matched exactly as
    /// `update_equipment_properties` matches it. A name without a row has no
    /// ZIP data in OCHRE and draws no reactive power; "Indoor Lighting" is
    /// one.
    pub fn for_equipment(name: &str) -> Option<Self> {
        TABLE
            .iter()
            .find(|(row, _)| *row == name)
            .map(|(_, v)| Self::from_row(v))
    }
}

/// A [`ZipModel`] prepared the way `Equipment.__init__` stores it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ZipData {
    real: [f64; 3],
    reactive: [f64; 3],
    /// `tan(acos(pf))`: reactive over real power at nominal voltage.
    pf_multiplier: f64,
}

impl From<ZipModel> for ZipData {
    fn from(m: ZipModel) -> Self {
        Self {
            real: [m.zp, m.ip, m.pp],
            reactive: [m.zq, m.iq, m.pq],
            pf_multiplier: m.pf.acos().tan(),
        }
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `Equipment.run_zip` with `v0 = 1`: the electric and reactive power in kW
/// and kvar after the voltage model, given the electric power before it and
/// the reactive power of the previous step.
pub(crate) fn run_zip(
    zip: Option<&ZipData>,
    assignment: ZipAssignment,
    v: f64,
    mut electric_kw: f64,
    reactive_kvar: f64,
) -> (f64, f64) {
    if v == 0.0 {
        electric_kw = 0.0;
    }
    if electric_kw == 0.0 {
        return (electric_kw, 0.0);
    }
    // Without ZIP data OCHRE returns before it touches the reactive power.
    let Some(zip) = zip else {
        return (electric_kw, reactive_kvar);
    };
    if v == 1.0 {
        return (electric_kw, electric_kw * zip.pf_multiplier);
    }
    let quadratic = [v * v, v, 1.0];
    let (for_reactive, for_real) = match assignment {
        ZipAssignment::AsOchre => (zip.real, zip.reactive),
        ZipAssignment::Corrected => (zip.reactive, zip.real),
    };
    let reactive = electric_kw * zip.pf_multiplier * dot(for_reactive, quadratic);
    (electric_kw * dot(for_real, quadratic), reactive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_matches_names_exactly() {
        assert!(ZipModel::for_equipment("MELs").is_some());
        assert!(ZipModel::for_equipment("Indoor Lighting").is_none());
        assert!(ZipModel::for_equipment("mels").is_none());
    }

    #[test]
    fn corrected_assignment_scales_real_power_with_the_real_coefficients() {
        let zip = ZipData::from(ZipModel::for_equipment("Refrigerator").expect("row"));
        let v: f64 = 0.95;
        let (p, q) = run_zip(Some(&zip), ZipAssignment::Corrected, v, 1.0, 0.0);
        let real = 5.03 * v * v - 8.48 * v + 4.45;
        let reactive = 17.44 * v * v - 28.62 * v + 12.18;
        assert!((p - real).abs() < 1e-15);
        assert!((q - 0.8_f64.acos().tan() * reactive).abs() < 1e-15);
    }
}

//! Shared reading of the OCHRE reference files under `tests/data/ochre`.

#![allow(dead_code)]

use serde_json::Value;
use tellegen_dwelling::envelope::BoundarySpec;
use tellegen_dwelling::{Control, ZipChoice, ZipModel};

/// Agreement required between this crate and OCHRE, relative to the larger of
/// 1 and the reference value. The two differ only where NumPy and Rust round
/// `tan(acos(pf))` and a three-term dot product differently.
pub const TOLERANCE: f64 = 1e-13;

/// Largest deviation seen by one test, printed when it ends.
pub struct Deviation {
    tolerance: f64,
    max: f64,
    count: usize,
}

impl Default for Deviation {
    fn default() -> Self {
        Self::within(TOLERANCE)
    }
}

impl Deviation {
    /// A tally that requires agreement within `tolerance`.
    pub fn within(tolerance: f64) -> Self {
        Self {
            tolerance,
            max: 0.0,
            count: 0,
        }
    }

    pub fn max(&self) -> f64 {
        self.max
    }

    pub fn check(&mut self, actual: f64, expected: f64, what: &str, step: usize) {
        self.check_scaled(actual, expected, expected.abs().max(1.0), what, step);
    }

    /// Compare relative to `scale` instead of the reference value, for the
    /// entries of a matrix whose size the largest entry sets.
    pub fn check_scaled(
        &mut self,
        actual: f64,
        expected: f64,
        scale: f64,
        what: &str,
        step: usize,
    ) {
        let deviation = (actual - expected).abs() / scale;
        assert!(
            deviation <= self.tolerance,
            "{what} at {step}: {actual} here, {expected} in OCHRE, {deviation:e} apart"
        );
        self.max = self.max.max(deviation);
        self.count += 1;
    }

    pub fn report(&self, case: &str) {
        println!(
            "{case}: {} values compared, largest relative deviation {:e}",
            self.count, self.max
        );
    }
}

pub fn parse(text: &str) -> Value {
    let value: Value = serde_json::from_str(text).expect("reference file is JSON");
    assert_eq!(
        value["meta"]["ochre"],
        tellegen_dwelling::OCHRE_VERSION,
        "the reference was written by another OCHRE release"
    );
    value
}

pub fn numbers(value: &Value) -> Vec<f64> {
    value
        .as_array()
        .expect("an array")
        .iter()
        .map(|v| v.as_f64().expect("a number"))
        .collect()
}

pub fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .expect("an array")
        .iter()
        .map(|v| v.as_str().expect("a string"))
        .collect()
}

/// OCHRE's `Zp, Ip, Pp, Zq, Iq, Pq, pf` keywords.
pub fn zip_model(value: &Value) -> ZipModel {
    let field = |key: &str| value[key].as_f64().expect("a ZIP value");
    ZipModel {
        zp: field("Zp"),
        ip: field("Ip"),
        pp: field("Pp"),
        zq: field("Zq"),
        iq: field("Iq"),
        pq: field("Pq"),
        pf: field("pf"),
    }
}

/// The ZIP keywords a reference run passed, or none.
pub fn zip_choice(value: &Value) -> ZipChoice {
    if value.is_null() {
        ZipChoice::None
    } else {
        ZipChoice::Custom(zip_model(value))
    }
}

/// Compare a device's storage view with OCHRE's equivalent battery model,
/// given in the order of `EBM_KEYS` in `make_reference.py`.
pub fn check_storage(
    deviation: &mut Deviation,
    storage: &tellegen_dwelling::EquivalentBattery,
    expected: &Value,
    step: usize,
) {
    let here = [
        Some(storage.energy_kwh),
        Some(storage.min_energy_kwh),
        Some(storage.max_energy_kwh),
        Some(storage.max_power_kw),
        Some(storage.efficiency),
        Some(storage.baseline_power_kw),
        storage.max_discharge_power_kw,
        storage.discharge_efficiency,
    ];
    let names = [
        "stored energy",
        "minimum energy",
        "maximum energy",
        "maximum power",
        "storage efficiency",
        "baseline power",
        "maximum discharge power",
        "discharge efficiency",
    ];
    for ((value, expected), name) in here
        .iter()
        .zip(expected.as_array().expect("EBM"))
        .zip(names)
    {
        match (value, expected.as_f64()) {
            (Some(value), Some(expected)) => deviation.check(*value, expected, name, step),
            (None, None) => {}
            other => panic!("{name} at step {step}: {other:?}"),
        }
    }
}

/// One of OCHRE's control dictionaries; `null` and `{}` are both no signal.
pub fn control(value: &Value) -> Option<Control> {
    const KEYS: [&str; 19] = [
        "Load Fraction",
        "P Setpoint",
        "Gas Setpoint",
        "Setpoint",
        "Deadband",
        "Max Power",
        "SOC",
        "Min SOC",
        "Max SOC",
        "Self Consumption Mode",
        "Max Import Limit",
        "Max Export Limit",
        "SOC Rate",
        "Delay",
        "P Curtailment (kW)",
        "P Curtailment (%)",
        "Q Setpoint",
        "Power Factor",
        "Priority",
    ];
    let map = value.as_object()?;
    // A key with `null` is one OCHRE reads as absent.
    let field = |key: &str| map.get(key).and_then(Value::as_f64);
    for key in map.keys() {
        assert!(KEYS.contains(&key.as_str()), "unknown control key {key}");
    }
    Some(Control {
        load_fraction: field("Load Fraction"),
        p_setpoint_kw: field("P Setpoint"),
        gas_setpoint_therms_per_hour: field("Gas Setpoint"),
        setpoint_c: field("Setpoint"),
        deadband_k: field("Deadband"),
        max_power_kw: field("Max Power"),
        soc: field("SOC"),
        min_soc: field("Min SOC"),
        max_soc: field("Max SOC"),
        self_consumption_mode: map.get("Self Consumption Mode").and_then(Value::as_bool),
        max_import_limit_kw: field("Max Import Limit"),
        max_export_limit_kw: field("Max Export Limit"),
        soc_rate_per_hour: field("SOC Rate"),
        // OCHRE takes `True` for one time step, or a number of them.
        delay_steps: map.get("Delay").and_then(|delay| match delay {
            Value::Bool(delay) => Some(u32::from(*delay)),
            other => other.as_u64().map(|n| u32::try_from(n).expect("u32")),
        }),
        p_curtailment_kw: field("P Curtailment (kW)"),
        p_curtailment_pct: field("P Curtailment (%)"),
        q_setpoint_kvar: field("Q Setpoint"),
        power_factor: field("Power Factor"),
        inverter_priority: map.get("Priority").map(|priority| {
            match priority.as_str().expect("a priority") {
                "Watt" => tellegen_dwelling::InverterPriority::Watt,
                "Var" => tellegen_dwelling::InverterPriority::Var,
                "CPF" => tellegen_dwelling::InverterPriority::Cpf,
                other => panic!("unknown priority {other}"),
            }
        }),
    })
}

/// A boundary from OCHRE's property names, as `get_boundary_rc_values`
/// resolved it.
pub fn boundary_spec(boundary: &Value) -> BoundarySpec {
    let properties = &boundary["properties"];
    let number = |key: &str| properties.get(key).and_then(Value::as_f64);
    let list = |key: &str| properties.get(key).map(numbers);
    let text = |key: &str| properties[key].as_str().expect("a label").to_owned();
    BoundarySpec {
        name: boundary["name"].as_str().expect("a name").to_owned(),
        label: text("Boundary Label"),
        area_m2: list("Area (m^2)").expect("areas"),
        exterior_zone_label: text("Exterior Zone Label"),
        interior_zone_label: text("Interior Zone Label"),
        resistances: list("Resistances").unwrap_or_default(),
        capacitances: list("Capacitances").unwrap_or_default(),
        u_factor: number("U Factor (W/m^2-K)"),
        shgc: number("SHGC (-)"),
        shading_fraction: number("Shading Fraction (-)"),
        exterior_emissivity: number("Exterior Emissivity (-)"),
        interior_emissivity: number("Interior Emissivity (-)"),
        exterior_solar_absorptivity: number("Exterior Solar Absorptivity (-)"),
        interior_solar_absorptivity: number("Interior Solar Absorptivity (-)"),
        exterior_film_resistance: number("Exterior Film Resistance (m^2-K/W)"),
        interior_film_resistance: number("Interior Film Resistance (m^2-K/W)"),
        tilt_deg: number("Tilt (deg)"),
        azimuth_deg: list("Azimuth (deg)"),
        radiant_barrier: properties
            .get("Radiant Barrier")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

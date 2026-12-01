//! Shared reading of the OCHRE reference files under `tests/data/ochre`.

#![allow(dead_code)]

use serde_json::Value;
use tellegen_dwelling::envelope::{
    BoundarySpec, EnvelopeSpec, ExternalRadiation, InfiltrationMethod, InternalRadiation, Location,
    OccupancySpec, ZoneName, ZoneSpec,
};
use tellegen_dwelling::{
    BackupSpec, DwellingSpec, ElectricResistanceWaterHeaterSpec, EndUse, EquipmentSpec,
    EventLoadSpec, GasGeneratorSpec, GasWaterHeaterSpec, GeneratorEfficiency,
    HeatPumpWaterHeaterSpec, HvacKind, HvacSpec, ModelOptions, ScheduleTable, ScheduledLoadSpec,
    TanklessWaterHeaterSpec, TimeGrid, TwoSpeedControl, WaterTankSpec,
};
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
    const KEYS: [&str; 27] = [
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
        "Capacity",
        "Max Capacity Fraction",
        "ER Capacity",
        "Max ER Capacity Fraction",
        "Disable Speed 1",
        "Disable Speed 2",
        "Disable Speed 3",
        "Disable Speed 4",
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
        capacity_w: field("Capacity"),
        max_capacity_fraction: field("Max Capacity Fraction"),
        er_capacity_w: field("ER Capacity"),
        max_er_capacity_fraction: field("Max ER Capacity Fraction"),
        // OCHRE reads a missing or false "Disable Speed" alike, but only a
        // signal that has one of the keys names the speeds here.
        disable_speeds: map
            .keys()
            .any(|key| key.starts_with("Disable Speed"))
            .then(|| {
                (1..=4)
                    .filter(|speed| {
                        map.get(&format!("Disable Speed {speed}"))
                            .and_then(Value::as_bool)
                            == Some(true)
                    })
                    .collect()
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

/// A zone from OCHRE's property names.
pub fn zone_spec(name: &str, zone: &Value) -> ZoneSpec {
    let number = |key: &str| zone.get(key).and_then(Value::as_f64);
    let method =
        zone.get("Infiltration Method")
            .and_then(Value::as_str)
            .map(|method| match method {
                "ASHRAE" => InfiltrationMethod::Ashrae,
                "ELA" => InfiltrationMethod::Ela,
                "ACH" => InfiltrationMethod::Ach,
                other => panic!("unknown infiltration method {other}"),
            });
    let coefficient = |key: &str| number(key).expect("an ASHRAE coefficient");
    ZoneSpec {
        name: match name {
            "Indoor" => ZoneName::Indoor,
            "Foundation" => ZoneName::Foundation,
            "Garage" => ZoneName::Garage,
            "Attic" => ZoneName::Attic,
            other => panic!("unknown zone {other}"),
        },
        volume_m3: number("Volume (m^3)").expect("a volume"),
        thermal_mass_multiplier: number("Thermal Mass Multiplier").unwrap_or(7.0),
        infiltration_method: method,
        ashrae: (method == Some(InfiltrationMethod::Ashrae))
            .then(|| ["inf_n_i", "inf_sft", "inf_c", "inf_Cs", "inf_Cw"].map(coefficient)),
        ela_cm2: number("ELA (cm^2)"),
        ela_stack_coefficient: number("ELA stack coefficient (L/s/cm^4/K)"),
        ela_wind_coefficient: number("ELA wind coefficient (L/s/cm^4/(m/s))"),
        air_changes_per_hour: number("Air Changes (1/hour)"),
        balanced_ventilation: zone
            .get("Balanced Ventilation")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        sensible_recovery_efficiency: number("Sensible Recovery Efficiency (-)").unwrap_or(0.0),
        latent_recovery_efficiency: number("Latent Recovery Efficiency (-)").unwrap_or(0.0),
        enable_humidity: None,
    }
}

/// The envelope of a reference run: its zones, boundaries, location and
/// options, as `envelope_setup` in `make_reference.py` records them.
pub fn envelope_spec(run: &Value) -> EnvelopeSpec {
    let average = |key: &str| run["location"][key].as_f64().expect("an average");
    let mut occupancy = OccupancySpec::default();
    let share = |key: &str, default: f64| {
        run["occupancy"]
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(default)
    };
    occupancy.gain_per_occupant_w = share("Gain per Occupant (W)", occupancy.gain_per_occupant_w);
    occupancy.convective_gain_fraction = share(
        "Convective Gain Fraction (-)",
        occupancy.convective_gain_fraction,
    );
    occupancy.radiative_gain_fraction = share(
        "Radiative Gain Fraction (-)",
        occupancy.radiative_gain_fraction,
    );
    occupancy.latent_gain_fraction =
        share("Latent Gain Fraction (-)", occupancy.latent_gain_fraction);
    EnvelopeSpec {
        zones: run["zones"]
            .as_object()
            .expect("zones")
            .iter()
            .map(|(name, zone)| zone_spec(name, zone))
            .collect(),
        boundaries: run["boundaries"]
            .as_array()
            .expect("boundaries")
            .iter()
            .map(boundary_spec)
            .collect(),
        location: Location {
            average_wind_speed_m_per_s: average("Average Wind Speed (m/s)"),
            average_ambient_temperature_c: average("Average Ambient Temperature (C)"),
            average_ground_temperature_c: average("Average Ground Temperature (C)"),
        },
        occupancy,
        initial_indoor_temperature_c: run["initial_indoor_temperature_c"]
            .as_f64()
            .expect("a temperature"),
        external_radiation: match run["external_radiation"].as_str().expect("a method") {
            "full" => ExternalRadiation::Full,
            "linear" => ExternalRadiation::Linear,
            "none" => ExternalRadiation::None,
            other => panic!("unknown method {other}"),
        },
        internal_radiation: match run["internal_radiation"].as_str().expect("a method") {
            "full" => InternalRadiation::Full,
            "none" => InternalRadiation::None,
            other => panic!("unknown method {other}"),
        },
        component_loads: run["component_loads"].as_bool().expect("a flag"),
    }
}

/// The schedule columns OCHRE resolved for a reference run.
pub fn schedule_table(run: &Value) -> ScheduleTable {
    let mut schedule = ScheduleTable::new();
    for (column, values) in run["schedule"].as_object().expect("a schedule") {
        schedule.insert(column.clone(), numbers(values));
    }
    schedule
}

/// Compare a row of values that may hold nulls: OCHRE keeps no temperature
/// for a surface on the ground.
pub fn check_row(
    deviation: &mut Deviation,
    here: &[f64],
    expected: &Value,
    scale: Option<f64>,
    what: &str,
    step: usize,
) {
    let expected = expected.as_array().expect("a row");
    assert_eq!(here.len(), expected.len(), "{what} at {step}");
    for (k, (here, expected)) in here.iter().zip(expected).enumerate() {
        let Some(expected) = expected.as_f64() else {
            continue;
        };
        let what = format!("{what} {k}");
        match scale {
            Some(scale) => deviation.check_scaled(*here, expected, scale, &what, step),
            None => deviation.check(*here, expected, &what, step),
        }
    }
}

/// An electric resistance water heater from OCHRE's property names.
pub fn water_heater_spec(properties: &Value) -> ElectricResistanceWaterHeaterSpec {
    let number = |key: &str| properties.get(key).and_then(Value::as_f64);
    let whole = |key: &str| properties.get(key).and_then(Value::as_u64);
    let tank = WaterTankSpec {
        volume_l: number("Tank Volume (L)").expect("volume"),
        height_m: number("Tank Height (m)").expect("height"),
        ua_w_per_k: number("UA (W/K)"),
        heat_transfer_coefficient_w_per_m2_k: number("Heat Transfer Coefficient (W/m^2/K)"),
        nodes: whole("water_nodes").map(|n| usize::try_from(n).expect("usize")),
        initial_temperature_c: number("Initial Temperature (C)"),
        mixed_delivery_temperature_c: number("Mixed Delivery Temperature (C)"),
    };
    let mut spec = ElectricResistanceWaterHeaterSpec::new(
        tank,
        number("Setpoint Temperature (C)").expect("setpoint"),
    );
    spec.deadband_k = number("Deadband Temperature (C)");
    if let Some(capacity) = number("Capacity (W)") {
        spec.capacity_w = capacity;
    }
    if let Some(efficiency) = number("Efficiency (-)") {
        spec.efficiency = efficiency;
    }
    if let Some(max) = number("Max Tank Temperature (C)") {
        spec.max_tank_temperature_c = max;
    }
    spec.max_setpoint_ramp_rate_c_per_min = number("Max Setpoint Ramp Rate (C/min)");
    spec.max_power_kw = number("Max Power (kW)");
    spec.use_ideal_capacity = properties
        .get("use_ideal_capacity")
        .and_then(Value::as_bool);
    spec.min_on_s = whole("Water Heating Minimum On Time").unwrap_or(0) * 60;
    spec.min_off_s = whole("Water Heating Minimum Off Time").unwrap_or(0) * 60;
    spec
}

/// A tankless water heater from OCHRE's property names; gas-fired when it
/// has a parasitic power.
pub fn tankless_water_heater_spec(name: &str, properties: &Value) -> TanklessWaterHeaterSpec {
    let number = |key: &str| properties.get(key).and_then(Value::as_f64);
    let whole = |key: &str| properties.get(key).and_then(Value::as_u64);
    let mut spec =
        TanklessWaterHeaterSpec::new(number("Setpoint Temperature (C)").expect("a setpoint"));
    name.clone_into(&mut spec.name);
    if let Some(capacity) = number("Capacity (W)") {
        spec.capacity_w = capacity;
    }
    if let Some(efficiency) = number("Efficiency (-)") {
        spec.efficiency = efficiency;
    }
    if let Some(max) = number("Max Tank Temperature (C)") {
        spec.max_tank_temperature_c = max;
    }
    spec.gas_parasitic_power_w = number("Parasitic Power (W)");
    spec.mixed_delivery_temperature_c = number("Mixed Delivery Temperature (C)");
    spec.max_setpoint_ramp_rate_c_per_min = number("Max Setpoint Ramp Rate (C/min)");
    spec.max_power_kw = number("Max Power (kW)");
    spec.min_on_s = whole("Water Heating Minimum On Time").unwrap_or(0) * 60;
    spec.min_off_s = whole("Water Heating Minimum Off Time").unwrap_or(0) * 60;
    spec
}

/// A gas water heater from OCHRE's property names: the resistance heater's
/// tank and limits, and the energy factor.
pub fn gas_water_heater_spec(properties: &Value) -> GasWaterHeaterSpec {
    let base = water_heater_spec(properties);
    let energy_factor = properties["Energy Factor (-)"]
        .as_f64()
        .expect("an energy factor");
    let mut spec = GasWaterHeaterSpec::new(base.tank, base.setpoint_c, energy_factor);
    spec.deadband_k = base.deadband_k;
    spec.capacity_w = base.capacity_w;
    spec.efficiency = base.efficiency;
    spec.max_tank_temperature_c = base.max_tank_temperature_c;
    spec.max_setpoint_ramp_rate_c_per_min = base.max_setpoint_ramp_rate_c_per_min;
    spec.max_power_kw = base.max_power_kw;
    spec.use_ideal_capacity = base.use_ideal_capacity;
    spec.min_on_s = base.min_on_s;
    spec.min_off_s = base.min_off_s;
    spec
}

/// The heat pump water heater a reference run built: the resistance heater's
/// properties, plus OCHRE's "HPWH" ones.
pub fn heat_pump_water_heater_spec(properties: &Value) -> HeatPumpWaterHeaterSpec {
    let base = water_heater_spec(properties);
    let number = |key: &str| properties.get(key).and_then(Value::as_f64);
    let minutes = |key: &str| properties.get(key).and_then(Value::as_u64).map(|m| m * 60);
    let mut spec = HeatPumpWaterHeaterSpec::new(
        base.tank,
        base.setpoint_c,
        number("HPWH COP (-)").expect("a COP"),
    );
    spec.deadband_k = base.deadband_k;
    spec.capacity_w = base.capacity_w;
    spec.efficiency = base.efficiency;
    spec.max_tank_temperature_c = base.max_tank_temperature_c;
    spec.max_setpoint_ramp_rate_c_per_min = base.max_setpoint_ramp_rate_c_per_min;
    spec.max_power_kw = base.max_power_kw;
    spec.use_ideal_capacity = base.use_ideal_capacity;
    spec.min_on_s = base.min_on_s;
    spec.min_off_s = base.min_off_s;
    spec.heat_pump_capacity_w = number("HPWH Capacity (W)");
    if let Some(power) = number("HPWH Power (W)") {
        spec.heat_pump_power_w = power;
    }
    if let Some(shr) = number("HPWH SHR (-)") {
        spec.sensible_heat_ratio = shr;
    }
    if let Some(factor) = number("HPWH Interaction Factor (-)") {
        spec.interaction_factor = factor;
    }
    if let Some(factor) = number("HPWH Wall Interaction Factor (-)") {
        spec.wall_interaction_factor = factor;
    }
    if let Some(seconds) = minutes("HPWH Minimum On Time (min)") {
        spec.heat_pump_min_on_s = seconds;
    }
    if let Some(seconds) = minutes("HPWH Minimum Off Time (min)") {
        spec.heat_pump_min_off_s = seconds;
    }
    spec.hp_only_mode = properties
        .get("hp_only_mode")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    spec
}

/// One of OCHRE's HVAC classes by its equipment name.
pub fn hvac_kind(name: &str) -> HvacKind {
    match name {
        "Generic Heater" => HvacKind::GenericHeater,
        "Generic Cooler" => HvacKind::GenericCooler,
        "Electric Furnace" => HvacKind::ElectricFurnace,
        "Electric Boiler" => HvacKind::ElectricBoiler,
        "Electric Baseboard" => HvacKind::ElectricBaseboard,
        "Gas Furnace" => HvacKind::GasFurnace,
        "Gas Boiler" => HvacKind::GasBoiler,
        "Air Conditioner" => HvacKind::AirConditioner,
        "Room AC" => HvacKind::RoomAc,
        "ASHP Cooler" => HvacKind::AshpCooler,
        "MSHP Cooler" => HvacKind::MshpCooler,
        "Heat Pump Heater" => HvacKind::HeatPumpHeater,
        "ASHP Heater" => HvacKind::AshpHeater,
        "MSHP Heater" => HvacKind::MshpHeater,
        other => panic!("unknown equipment {other}"),
    }
}

/// Heating or cooling equipment as `hvac_description` in
/// `make_reference.py` records it.
pub fn hvac_spec(hvac: &Value) -> HvacSpec {
    let number = |key: &str| hvac[key].as_f64().unwrap_or_else(|| panic!("no {key}"));
    let name = hvac["kind"].as_str().expect("a name");
    let backup = hvac["backup"].as_object().map(|backup| {
        let value = |key: &str| backup.get(key).and_then(Value::as_f64);
        BackupSpec {
            capacity_w: value("Backup Capacity (W)").expect("a capacity"),
            eir: value("Backup EIR (-)").unwrap_or(1.0),
            heat_pump_lockout_temperature_c: Some(
                value("Heat Pump Lockout Temperature (C)").unwrap_or(-17.78),
            ),
            lockout_temperature_c: value("Backup Lockout Temperature (C)").unwrap_or(4.44),
            setpoint_offset_c: value("Backup Setpoint Offset (C)"),
            lockout_time_min: value("Backup Lockout Time (minutes)").unwrap_or(0.0),
            soft_lockout_time_min: value("Backup Soft Lockout Time (minutes)"),
            minimum_on_time_min: value("Minimum Backup On Time (minutes)").unwrap_or(0.0),
        }
    });
    HvacSpec {
        device: hvac_kind(name),
        capacity_w: numbers(&hvac["capacity_w"]),
        eir: numbers(&hvac["eir"]),
        shr: (!hvac["shr"].is_null()).then(|| numbers(&hvac["shr"])),
        rated_auxiliary_power_w: number("rated_auxiliary_power_w"),
        minimum_capacity_w: number("minimum_capacity_w"),
        conditioned_space_fraction: number("conditioned_space_fraction"),
        duct_dse: number("duct_dse"),
        duct_zone: hvac["duct_zone"].as_str().map(|zone| match zone {
            "Indoor" => ZoneName::Indoor,
            "Foundation" => ZoneName::Foundation,
            "Garage" => ZoneName::Garage,
            "Attic" => ZoneName::Attic,
            other => panic!("unknown zone {other}"),
        }),
        basement_airflow_ratio: number("basement_airflow_ratio"),
        deadband_k: number("deadband_k"),
        deadband_offset: number("deadband_offset"),
        use_ideal_capacity: Some(hvac["use_ideal_capacity"].as_bool().expect("a flag")),
        minimum_on_time_min: number("minimum_on_time_min"),
        minimum_off_time_min: number("minimum_off_time_min"),
        two_speed_control: match hvac["two_speed_control"].as_str() {
            None | Some("Time") => TwoSpeedControl::Time,
            Some("Time2") => TwoSpeedControl::Time2,
            Some("Setpoint") => TwoSpeedControl::Setpoint,
            Some(other) => panic!("unknown control type {other}"),
        },
        minimum_low_time_min: number("minimum_low_time_min"),
        minimum_high_time_min: number("minimum_high_time_min"),
        startup_capacity_degradation: number("startup_capacity_degradation"),
        disable_biquadratics: hvac["disable_biquadratics"].as_bool().expect("a flag"),
        disable_part_load_factor: hvac["disable_part_load_factor"].as_bool().expect("a flag"),
        backup,
        // The row of OCHRE's ZIP table for the device, as OCHRE's dwelling takes it.
        zip: tellegen_dwelling::ZipChoice::Table,
    }
}

/// A gas generator as `generator_description` in `make_reference.py`
/// records it.
pub fn generator_spec(generator: &Value) -> GasGeneratorSpec {
    let number = |key: &str| generator[key].as_f64();
    let efficiency_type = match generator["efficiency_type"].as_str().expect("a type") {
        "constant" => GeneratorEfficiency::Constant,
        "quadratic" => GeneratorEfficiency::Quadratic,
        "curve" => GeneratorEfficiency::Curve(
            generator["efficiency_curve"]
                .as_array()
                .expect("a curve")
                .iter()
                .map(|point| {
                    let point = numbers(point);
                    (point[0], point[1])
                })
                .collect(),
        ),
        other => panic!("unknown efficiency type {other}"),
    };
    // OCHRE's ZIP table has no row for a generator.
    assert_eq!(generator["zip"], false);
    GasGeneratorSpec {
        name: generator["name"].as_str().expect("a name").to_owned(),
        capacity_kw: number("capacity_kw").expect("a capacity"),
        capacity_min_kw: number("capacity_min_kw"),
        ramp_rate_kw_per_min: number("ramp_rate_kw_per_min"),
        efficiency: number("efficiency").expect("an efficiency"),
        efficiency_type,
        self_consumption_mode: generator["self_consumption_mode"]
            .as_bool()
            .expect("a flag"),
        import_limit_kw: number("import_limit_kw").expect("a limit"),
        export_limit_kw: number("export_limit_kw").expect("a limit"),
        zip: tellegen_dwelling::ZipChoice::Table,
        min_on_s: 0,
        min_off_s: 0,
    }
}

/// One device of a whole dwelling as `dwelling_run` in `make_reference.py`
/// records it.
pub fn house_equipment_spec(entry: &Value) -> EquipmentSpec {
    let name = entry["name"].as_str().expect("a name");
    let gain = |key: &str| entry[key].as_f64().expect("a fraction");
    // OCHRE puts every device of these dwellings in the living space.
    assert_eq!(entry["zone"], "Indoor", "{name}");
    match entry["class"].as_str().expect("a class") {
        class @ ("ScheduledLoad" | "LightingLoad") => {
            let end_use = match entry["end_use"].as_str().expect("an end use") {
                "Lighting" => EndUse::Lighting,
                "Other" => EndUse::Other,
                other => panic!("{name}: end use {other}"),
            };
            assert_eq!(
                class == "LightingLoad",
                end_use == EndUse::Lighting,
                "{name}"
            );
            let mut spec = ScheduledLoadSpec::new(name, end_use);
            spec.sensible_gain_fraction = gain("sensible_gain_fraction");
            spec.latent_gain_fraction = gain("latent_gain_fraction");
            EquipmentSpec::Scheduled(spec)
        }
        "EventBasedLoad" => {
            let mut spec = EventLoadSpec::new(name);
            spec.sensible_gain_fraction = gain("sensible_gain_fraction");
            spec.latent_gain_fraction = gain("latent_gain_fraction");
            EquipmentSpec::EventBased(spec)
        }
        "ElectricResistanceWaterHeater" => {
            let mut spec = water_heater_spec(&entry["properties"]);
            name.clone_into(&mut spec.name);
            EquipmentSpec::ElectricResistanceWaterHeater(spec)
        }
        "HeatPumpWaterHeater" => {
            let mut spec = heat_pump_water_heater_spec(&entry["properties"]);
            name.clone_into(&mut spec.name);
            EquipmentSpec::HeatPumpWaterHeater(spec)
        }
        _ => EquipmentSpec::Hvac(hvac_spec(&entry["hvac"])),
    }
}

/// The whole dwelling of a reference run and its schedule, repeated
/// `repeats` times end to end: once for the comparison with OCHRE, more
/// often for a long run.
pub fn house(run: &Value, repeats: usize) -> (DwellingSpec, ScheduleTable) {
    let steps = usize::try_from(run["steps"].as_u64().expect("steps")).expect("usize");
    let step_s = u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32");
    let spec = DwellingSpec {
        name: "house".to_owned(),
        time: TimeGrid::new(step_s, steps * repeats),
        equipment: run["equipment"]
            .as_array()
            .expect("equipment")
            .iter()
            .map(house_equipment_spec)
            .collect(),
        envelope: Some(envelope_spec(run)),
        options: ModelOptions::default(),
    };
    let mut schedule = ScheduleTable::new();
    for (column, values) in run["schedule"].as_object().expect("a schedule") {
        schedule.insert(column.clone(), numbers(values).repeat(repeats));
    }
    (spec, schedule)
}

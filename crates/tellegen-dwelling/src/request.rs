//! The dwelling description: what the caller asks for, with every default
//! resolved by `serde`.

use serde::{Deserialize, Serialize};

use crate::envelope::EnvelopeSpec;
use crate::equipment::{EndUse, InverterPriority};
use crate::error::DwellingError;
use crate::generator::GasGeneratorSpec;
use crate::hvac::HvacSpec;
use crate::zip::{ZipAssignment, ZipModel};

/// The time grid of a run: equal steps, counted from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TimeGrid {
    /// Length of a time step in seconds, OCHRE's `time_res`.
    pub step_s: u32,
    /// Number of time steps, OCHRE's `duration` over `time_res`.
    pub steps: usize,
    /// Seconds from midnight to the start of the first time step. A battery's
    /// degradation step runs at midnight; nothing else reads the clock yet.
    #[serde(default)]
    pub start_second_of_day: u32,
}

impl TimeGrid {
    /// A grid that starts at midnight.
    pub fn new(step_s: u32, steps: usize) -> Self {
        Self {
            step_s,
            steps,
            start_second_of_day: 0,
        }
    }
}

/// Where the per-unit voltage given to a dwelling goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VoltageInput {
    /// As OCHRE 0.9.2 behaves: the dwelling reads the voltage and reacts to a
    /// dead grid, but no device sees it, so power does not depend on voltage.
    /// `Simulator.update_inputs` copies only the schedule columns a device
    /// declares, and no device declares "Voltage (-)".
    #[default]
    DwellingOnly,
    /// Every device's ZIP model sees the voltage. A deviation from OCHRE
    /// 0.9.2 as a whole; the ZIP equations themselves are compared with it.
    Equipment,
}

/// Choices where this crate can leave OCHRE 0.9.2. The defaults reproduce it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ModelOptions {
    #[serde(default)]
    pub voltage_input: VoltageInput,
    #[serde(default)]
    pub zip_assignment: ZipAssignment,
}

impl ModelOptions {
    /// True when every choice is OCHRE's, so results are comparable with it.
    pub fn is_ochre(&self) -> bool {
        *self == Self::default()
    }
}

/// The ZIP data of a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ZipChoice {
    /// The row of OCHRE's ZIP table for the device's name, or none when the
    /// table has no such row. This is what an OCHRE dwelling does.
    #[default]
    Table,
    /// No ZIP data: no reactive power and no voltage dependence.
    None,
    Custom(ZipModel),
}

fn default_scheduled_end_use() -> EndUse {
    EndUse::Other
}

/// A load that follows the schedule columns `<name> (kW)` and
/// `<name> (therms/hour)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ScheduledLoadSpec {
    /// The equipment name, which selects the schedule columns and the ZIP
    /// table row.
    pub name: String,
    /// `lighting` for OCHRE's `LightingLoad`, `ev` for `ScheduledEV`, `other`
    /// for `ScheduledLoad`.
    #[serde(default = "default_scheduled_end_use")]
    pub end_use: EndUse,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Convective Gain Fraction (-)" plus "Radiative Gain Fraction
    /// (-)": the share of the device's power that warms the living space
    /// of a dwelling with an envelope.
    #[serde(default)]
    pub sensible_gain_fraction: f64,
    /// OCHRE's "Latent Gain Fraction (-)": the share that moistens it.
    #[serde(default)]
    pub latent_gain_fraction: f64,
    /// OCHRE's "<end use> Minimum On Time", in seconds where OCHRE takes minutes.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "<end use> Minimum Off Time", in seconds where OCHRE takes minutes.
    #[serde(default)]
    pub min_off_s: u64,
}

impl ScheduledLoadSpec {
    /// A load named `name` with OCHRE's defaults.
    pub fn new(name: impl Into<String>, end_use: EndUse) -> Self {
        Self {
            name: name.into(),
            end_use,
            zip: ZipChoice::Table,
            sensible_gain_fraction: 0.0,
            latent_gain_fraction: 0.0,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

fn default_water_heater_name() -> String {
    "Electric Resistance Water Heater".to_owned()
}

fn default_efficiency() -> f64 {
    1.0
}

fn default_capacity_w() -> f64 {
    crate::water_heater::DEFAULT_CAPACITY_W
}

fn default_max_tank_temperature_c() -> f64 {
    crate::water_heater::DEFAULT_MAX_TANK_TEMPERATURE_C
}

/// A hot water tank, in OCHRE's property names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WaterTankSpec {
    /// "Tank Volume (L)".
    pub volume_l: f64,
    /// "Tank Height (m)".
    pub height_m: f64,
    /// "UA (W/K)": the tank's heat loss, spread over its surface.
    #[serde(default)]
    pub ua_w_per_k: Option<f64>,
    /// "Heat Transfer Coefficient (W/m^2/K)"; it takes precedence over the UA.
    #[serde(default)]
    pub heat_transfer_coefficient_w_per_m2_k: Option<f64>,
    /// OCHRE's `water_nodes`: 1, 2 (a third of the volume above two thirds)
    /// or more equal nodes. When absent, 2 for a resistance water heater and
    /// 12 for a heat pump one, as in OCHRE.
    #[serde(default)]
    pub nodes: Option<usize>,
    /// "Initial Temperature (C)"; a tenth of the deadband below the setpoint
    /// when absent.
    #[serde(default)]
    pub initial_temperature_c: Option<f64>,
    /// "Mixed Delivery Temperature (C)" of fixtures; 105 degrees F when absent.
    #[serde(default)]
    pub mixed_delivery_temperature_c: Option<f64>,
}

/// An electric resistance water heater. It reads the schedule columns
/// `Water Heating (L/min)`, `Clothes Washer (L/min)`, `Dishwasher (L/min)`,
/// `Mains Temperature (C)` and `Zone Temperature (C)`, and, when present,
/// `Water Heating Setpoint (C)`, `Water Heating Deadband (C)` and
/// `Water Heating Max Power (kW)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ElectricResistanceWaterHeaterSpec {
    /// The equipment name, which selects the ZIP table row.
    #[serde(default = "default_water_heater_name")]
    pub name: String,
    pub tank: WaterTankSpec,
    /// "Setpoint Temperature (C)".
    pub setpoint_c: f64,
    /// "Deadband Temperature (C)": the thermostat calls below the setpoint
    /// less this. 5.56 K when absent.
    #[serde(default)]
    pub deadband_k: Option<f64>,
    /// "Capacity (W)" of each element.
    #[serde(default = "default_capacity_w")]
    pub capacity_w: f64,
    /// "Efficiency (-)".
    #[serde(default = "default_efficiency")]
    pub efficiency: f64,
    /// "Max Tank Temperature (C)": the highest setpoint a control signal can
    /// ask for; 140 degrees F when absent.
    #[serde(default = "default_max_tank_temperature_c")]
    pub max_tank_temperature_c: f64,
    /// "Max Setpoint Ramp Rate (C/min)".
    #[serde(default)]
    pub max_setpoint_ramp_rate_c_per_min: Option<f64>,
    /// "Max Power (kW)".
    #[serde(default)]
    pub max_power_kw: Option<f64>,
    /// Deliver the exact heat the tank needs each step instead of switching
    /// the elements with a thermostat. OCHRE's default: at time steps of five
    /// minutes and more.
    #[serde(default)]
    pub use_ideal_capacity: Option<bool>,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Water Heating Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Water Heating Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl ElectricResistanceWaterHeaterSpec {
    /// A heater with OCHRE's defaults around `tank` and a setpoint.
    pub fn new(tank: WaterTankSpec, setpoint_c: f64) -> Self {
        Self {
            name: default_water_heater_name(),
            tank,
            setpoint_c,
            deadband_k: None,
            capacity_w: default_capacity_w(),
            efficiency: default_efficiency(),
            max_tank_temperature_c: default_max_tank_temperature_c(),
            max_setpoint_ramp_rate_c_per_min: None,
            max_power_kw: None,
            use_ideal_capacity: None,
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

/// How a battery's efficiency is computed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BatteryEfficiency {
    /// OCHRE's default: from the voltage drop over the pack's internal
    /// resistance, which grows with power.
    #[default]
    Advanced,
    /// The stated charge and discharge efficiencies.
    Constant,
}

fn default_battery_name() -> String {
    "Battery".to_owned()
}

fn default_true() -> bool {
    true
}

macro_rules! battery_defaults {
    ($($name:ident = $value:expr;)*) => {
        $(fn $name() -> f64 { $value })*
    };
}

// OCHRE's `Battery/default_parameters.csv`.
battery_defaults! {
    battery_capacity_kwh = 10.0;
    battery_capacity_kw = 5.0;
    battery_soc_init = 0.5;
    battery_soc_max = 0.95;
    battery_soc_min = 0.15;
    battery_efficiency = 0.98;
    battery_efficiency_inverter = 0.97;
    battery_initial_voltage_v = 50.4;
    battery_v_cell = 3.6;
    battery_ah_cell = 70.0;
    battery_r_cell_ohm = 0.002;
    battery_thermal_r = 0.5;
    battery_thermal_c = 90000.0;
}

/// A battery, with the names and defaults of OCHRE's battery parameter file.
/// It reads the schedule columns `Battery Electric Power (kW)`,
/// `Battery SOC (-)`, `Battery Min SOC (-)`, `Battery Max SOC (-)`,
/// `Battery Max Import Limit (kW)` and `Battery Max Export Limit (kW)` when
/// they exist. A dwelling updates its batteries after its other devices.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BatterySpec {
    #[serde(default = "default_battery_name")]
    pub name: String,
    /// `capacity_kwh`: nominal energy capacity.
    #[serde(default = "battery_capacity_kwh")]
    pub capacity_kwh: f64,
    /// `capacity`: maximum charge and discharge power in kW.
    #[serde(default = "battery_capacity_kw")]
    pub capacity_kw: f64,
    #[serde(default = "battery_soc_init")]
    pub soc_init: f64,
    #[serde(default = "battery_soc_max")]
    pub soc_max: f64,
    #[serde(default = "battery_soc_min")]
    pub soc_min: f64,
    /// `efficiency_charge`, for the constant efficiency type.
    #[serde(default = "battery_efficiency")]
    pub efficiency_charge: f64,
    /// `efficiency`: discharge efficiency, for the constant efficiency type.
    #[serde(default = "battery_efficiency")]
    pub efficiency: f64,
    #[serde(default = "battery_efficiency_inverter")]
    pub efficiency_inverter: f64,
    /// `discharge_pct`: self-discharge in percent per day.
    #[serde(default)]
    pub discharge_pct_per_day: f64,
    /// `initial_voltage`: open-circuit pack voltage, which sets the number of
    /// cells in series.
    #[serde(default = "battery_initial_voltage_v")]
    pub initial_voltage_v: f64,
    #[serde(default = "battery_v_cell")]
    pub v_cell: f64,
    #[serde(default = "battery_ah_cell")]
    pub ah_cell: f64,
    /// `r_cell`: cell resistance in ohm.
    #[serde(default = "battery_r_cell_ohm")]
    pub r_cell_ohm: f64,
    /// `import_limit`: the dwelling's import that self-consumption aims to
    /// stay under, in kW.
    #[serde(default)]
    pub import_limit_kw: f64,
    /// `export_limit`, likewise for export, in kW.
    #[serde(default)]
    pub export_limit_kw: f64,
    #[serde(default)]
    pub efficiency_type: BatteryEfficiency,
    /// Follow the dwelling's net power instead of a schedule.
    #[serde(default)]
    pub self_consumption_mode: bool,
    /// Charge with no more than the PV power.
    #[serde(default)]
    pub charge_solar_only: bool,
    /// Model capacity fade, once a day at midnight; OCHRE's default.
    #[serde(default = "default_true")]
    pub enable_degradation: bool,
    /// "Initial Battery Temperature (C)". Giving it enables OCHRE's thermal
    /// model, on which the capacity then depends. OCHRE 0.9.2 runs that model
    /// with an ambient temperature and a heat input of zero, and so does this
    /// crate: the battery cools toward 0 degrees C whatever its surroundings.
    #[serde(default)]
    pub thermal_model_initial_temperature_c: Option<f64>,
    /// `thermal_r` in K/W.
    #[serde(default = "battery_thermal_r")]
    pub thermal_r_k_per_w: f64,
    /// `thermal_c` in J/K.
    #[serde(default = "battery_thermal_c")]
    pub thermal_c_j_per_k: f64,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Battery Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Battery Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl Default for BatterySpec {
    /// OCHRE's default battery: 10 kWh, 5 kW, following a schedule.
    fn default() -> Self {
        Self {
            name: default_battery_name(),
            capacity_kwh: battery_capacity_kwh(),
            capacity_kw: battery_capacity_kw(),
            soc_init: battery_soc_init(),
            soc_max: battery_soc_max(),
            soc_min: battery_soc_min(),
            efficiency_charge: battery_efficiency(),
            efficiency: battery_efficiency(),
            efficiency_inverter: battery_efficiency_inverter(),
            discharge_pct_per_day: 0.0,
            initial_voltage_v: battery_initial_voltage_v(),
            v_cell: battery_v_cell(),
            ah_cell: battery_ah_cell(),
            r_cell_ohm: battery_r_cell_ohm(),
            import_limit_kw: 0.0,
            export_limit_kw: 0.0,
            efficiency_type: BatteryEfficiency::Advanced,
            self_consumption_mode: false,
            charge_solar_only: false,
            enable_degradation: true,
            thermal_model_initial_temperature_c: None,
            thermal_r_k_per_w: battery_thermal_r(),
            thermal_c_j_per_k: battery_thermal_c(),
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

/// The kind of electric vehicle; with its range it selects OCHRE's default
/// charging power.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VehicleType {
    /// Battery electric vehicle.
    Bev,
    /// Plug-in hybrid.
    Phev,
}

/// The charger a vehicle uses at home.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ChargingLevel {
    /// 1.4 kW.
    Level1,
    /// 3.6 kW for a plug-in hybrid, 7.2 kW for a battery electric vehicle
    /// under 175 miles of range and 11.5 kW above.
    Level2,
}

/// One stay of the vehicle at home.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ParkingEvent {
    /// Arrival, in seconds from the start of the run. It is rounded to the
    /// nearest time step; an event may start before the run.
    pub start_s: i64,
    /// Departure, in seconds from the start of the run, rounded likewise.
    pub end_s: i64,
    /// State of charge on arrival, between 0 and 1.
    pub start_soc: f64,
}

fn default_ev_name() -> String {
    "EV".to_owned()
}

/// An electric vehicle that charges while parked. Its parking events come
/// from the caller, in order and without overlap; OCHRE's `event_schedule`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ElectricVehicleSpec {
    #[serde(default = "default_ev_name")]
    pub name: String,
    pub vehicle_type: VehicleType,
    pub charging_level: ChargingLevel,
    /// Battery capacity in kWh. It or `range_miles` is required; with both,
    /// the capacity counts.
    #[serde(default)]
    pub capacity_kwh: Option<f64>,
    /// Range in miles, which gives the capacity at 325 Wh per mile.
    #[serde(default)]
    pub range_miles: Option<f64>,
    /// Charging power in kW, instead of the default of the charging level.
    #[serde(default)]
    pub max_power_kw: Option<f64>,
    pub events: Vec<ParkingEvent>,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "EV Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "EV Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

fn default_pv_name() -> String {
    "PV".to_owned()
}

fn default_inverter_min_pf() -> Option<f64> {
    Some(0.8)
}

/// A photovoltaic system whose AC power is given in the schedule column
/// `<name> (kW)`, negative when generating. A series with a positive mean is
/// taken as generation and its sign reversed, with a warning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PvSpec {
    #[serde(default = "default_pv_name")]
    pub name: String,
    /// DC capacity in kW; the largest generation in the schedule when absent.
    #[serde(default)]
    pub capacity_kw: Option<f64>,
    /// Inverter rating in kVA; the capacity when absent.
    #[serde(default)]
    pub inverter_capacity_kva: Option<f64>,
    #[serde(default)]
    pub inverter_priority: InverterPriority,
    /// The lowest power factor the inverter runs at; 0.8 when absent, and
    /// `null` for no such limit.
    #[serde(default = "default_inverter_min_pf")]
    pub inverter_min_pf: Option<f64>,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "PV Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "PV Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl Default for PvSpec {
    fn default() -> Self {
        Self {
            name: default_pv_name(),
            capacity_kw: None,
            inverter_capacity_kva: None,
            inverter_priority: InverterPriority::Var,
            inverter_min_pf: default_inverter_min_pf(),
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

/// An appliance that runs in events, such as OCHRE's "Clothes Washer",
/// "Clothes Dryer", "Dishwasher" and "Cooking Range". Its runs are the
/// stretches of power in the schedule column `<name> (kW)`; each draws the
/// mean power of its stretch. A column `<name> (therms/hour)` extends a run
/// but, as in OCHRE, no gas use is reported.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct EventLoadSpec {
    /// The equipment name, which selects the schedule columns and the ZIP
    /// table row.
    pub name: String,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Convective Gain Fraction (-)" plus "Radiative Gain Fraction
    /// (-)": the share of the device's power that warms the living space
    /// of a dwelling with an envelope.
    #[serde(default)]
    pub sensible_gain_fraction: f64,
    /// OCHRE's "Latent Gain Fraction (-)": the share that moistens it.
    #[serde(default)]
    pub latent_gain_fraction: f64,
    /// OCHRE's "Other Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Other Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl EventLoadSpec {
    /// An appliance named `name` with OCHRE's defaults.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            zip: ZipChoice::Table,
            sensible_gain_fraction: 0.0,
            latent_gain_fraction: 0.0,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

fn default_gas_water_heater_name() -> String {
    "Gas Water Heater".to_owned()
}

/// OCHRE's `GasWaterHeater`: a tank heated by a burner at its bottom. It
/// reads the schedule columns of the resistance heater.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GasWaterHeaterSpec {
    #[serde(default = "default_gas_water_heater_name")]
    pub name: String,
    pub tank: WaterTankSpec,
    /// "Setpoint Temperature (C)".
    pub setpoint_c: f64,
    /// "Deadband Temperature (C)"; 5.56 K when absent.
    #[serde(default)]
    pub deadband_k: Option<f64>,
    /// "Capacity (W)": the heat the burner gives the water.
    #[serde(default = "default_capacity_w")]
    pub capacity_w: f64,
    /// "Efficiency (-)": heat to the water per heat of the gas burned.
    #[serde(default = "default_efficiency")]
    pub efficiency: f64,
    /// "Energy Factor (-)". It sets the share of the tank's losses that
    /// warms the surroundings, and below 0.7 the heater needs no
    /// electricity and keeps running without a grid.
    pub energy_factor: f64,
    /// "Max Tank Temperature (C)"; 140 degrees F when absent.
    #[serde(default = "default_max_tank_temperature_c")]
    pub max_tank_temperature_c: f64,
    /// "Max Setpoint Ramp Rate (C/min)".
    #[serde(default)]
    pub max_setpoint_ramp_rate_c_per_min: Option<f64>,
    /// "Max Power (kW)": a limit on the gas burned, as power.
    #[serde(default)]
    pub max_power_kw: Option<f64>,
    /// Burn the exact heat the tank needs each step instead of switching
    /// with a thermostat; OCHRE's default from time steps of five minutes.
    #[serde(default)]
    pub use_ideal_capacity: Option<bool>,
    /// OCHRE's "Water Heating Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Water Heating Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl GasWaterHeaterSpec {
    /// A heater with OCHRE's defaults around `tank`, a setpoint and an
    /// energy factor.
    pub fn new(tank: WaterTankSpec, setpoint_c: f64, energy_factor: f64) -> Self {
        Self {
            name: default_gas_water_heater_name(),
            tank,
            setpoint_c,
            deadband_k: None,
            capacity_w: default_capacity_w(),
            efficiency: default_efficiency(),
            energy_factor,
            max_tank_temperature_c: default_max_tank_temperature_c(),
            max_setpoint_ramp_rate_c_per_min: None,
            max_power_kw: None,
            use_ideal_capacity: None,
            min_on_s: 0,
            min_off_s: 0,
        }
    }

    /// The same tank and limits as a resistance heater's description, which
    /// the heaters share.
    pub(crate) fn as_resistance(&self) -> ElectricResistanceWaterHeaterSpec {
        ElectricResistanceWaterHeaterSpec {
            name: self.name.clone(),
            tank: self.tank.clone(),
            setpoint_c: self.setpoint_c,
            deadband_k: self.deadband_k,
            capacity_w: self.capacity_w,
            efficiency: self.efficiency,
            max_tank_temperature_c: self.max_tank_temperature_c,
            max_setpoint_ramp_rate_c_per_min: self.max_setpoint_ramp_rate_c_per_min,
            max_power_kw: self.max_power_kw,
            use_ideal_capacity: self.use_ideal_capacity,
            zip: ZipChoice::None,
            min_on_s: self.min_on_s,
            min_off_s: self.min_off_s,
        }
    }
}

fn default_tankless_capacity_w() -> f64 {
    20_000.0
}

/// OCHRE's `TanklessWaterHeater`, or with `gas_parasitic_power_w` its
/// `GasTanklessWaterHeater`: water heated as it is drawn. It reads the
/// schedule columns of the resistance heater. OCHRE names the two "Tankless
/// Water Heater" and "Gas Tankless Water Heater".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TanklessWaterHeaterSpec {
    /// The equipment name, which selects the ZIP table row.
    pub name: String,
    /// "Setpoint Temperature (C)".
    pub setpoint_c: f64,
    /// "Capacity (W)": the most heat it gives the water; 20 kW when absent.
    #[serde(default = "default_tankless_capacity_w")]
    pub capacity_w: f64,
    /// "Efficiency (-)".
    #[serde(default = "default_efficiency")]
    pub efficiency: f64,
    /// "Parasitic Power (W)" of a gas-fired heater: electric power it draws
    /// at all times. Its presence makes the heater gas-fired.
    #[serde(default)]
    pub gas_parasitic_power_w: Option<f64>,
    /// "Mixed Delivery Temperature (C)": what fixtures mix down to.
    #[serde(default)]
    pub mixed_delivery_temperature_c: Option<f64>,
    /// "Max Tank Temperature (C)": the highest setpoint a control signal can
    /// ask for; 140 degrees F when absent.
    #[serde(default = "default_max_tank_temperature_c")]
    pub max_tank_temperature_c: f64,
    /// "Max Setpoint Ramp Rate (C/min)".
    #[serde(default)]
    pub max_setpoint_ramp_rate_c_per_min: Option<f64>,
    /// "Max Power (kW)".
    #[serde(default)]
    pub max_power_kw: Option<f64>,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Water Heating Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Water Heating Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl TanklessWaterHeaterSpec {
    /// An electric tankless heater with OCHRE's defaults and a setpoint.
    pub fn new(setpoint_c: f64) -> Self {
        Self {
            name: "Tankless Water Heater".to_owned(),
            setpoint_c,
            capacity_w: default_tankless_capacity_w(),
            efficiency: default_efficiency(),
            gas_parasitic_power_w: None,
            mixed_delivery_temperature_c: None,
            max_tank_temperature_c: default_max_tank_temperature_c(),
            max_setpoint_ramp_rate_c_per_min: None,
            max_power_kw: None,
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
        }
    }

    /// A gas-fired tankless heater that draws `parasitic_power_w` of
    /// electricity.
    pub fn new_gas(setpoint_c: f64, parasitic_power_w: f64) -> Self {
        Self {
            name: "Gas Tankless Water Heater".to_owned(),
            gas_parasitic_power_w: Some(parasitic_power_w),
            ..Self::new(setpoint_c)
        }
    }

    /// The limits a tankless heater shares with a resistance heater. The
    /// tank is that of OCHRE's ideal water model, which stands behind it.
    pub(crate) fn as_resistance(&self) -> ElectricResistanceWaterHeaterSpec {
        ElectricResistanceWaterHeaterSpec {
            name: self.name.clone(),
            tank: WaterTankSpec {
                volume_l: 1000.0,
                height_m: 1.0,
                ua_w_per_k: None,
                heat_transfer_coefficient_w_per_m2_k: None,
                nodes: Some(1),
                initial_temperature_c: Some(self.setpoint_c),
                mixed_delivery_temperature_c: self.mixed_delivery_temperature_c,
            },
            setpoint_c: self.setpoint_c,
            deadband_k: None,
            capacity_w: self.capacity_w,
            efficiency: self.efficiency,
            max_tank_temperature_c: self.max_tank_temperature_c,
            max_setpoint_ramp_rate_c_per_min: self.max_setpoint_ramp_rate_c_per_min,
            max_power_kw: self.max_power_kw,
            use_ideal_capacity: Some(true),
            zip: self.zip,
            min_on_s: self.min_on_s,
            min_off_s: self.min_off_s,
        }
    }
}

fn default_heat_pump_water_heater_name() -> String {
    "Heat Pump Water Heater".to_owned()
}

fn default_heat_pump_power_w() -> f64 {
    500.0
}

fn default_parasitic_power_w() -> f64 {
    1.0
}

fn default_fan_power_w() -> f64 {
    35.0
}

fn default_sensible_heat_ratio() -> f64 {
    0.88
}

fn default_interaction_factor() -> f64 {
    0.75
}

fn default_wall_interaction_factor() -> f64 {
    0.5
}

fn default_heat_pump_min_on_s() -> u64 {
    600
}

/// A heat pump water heater: a tank heated by a heat pump, with two
/// resistance elements as backup. Beside the schedule columns of a resistance
/// water heater it reads `Zone Wet Bulb Temperature (C)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HeatPumpWaterHeaterSpec {
    /// The equipment name, which selects the ZIP table row.
    #[serde(default = "default_heat_pump_water_heater_name")]
    pub name: String,
    pub tank: WaterTankSpec,
    /// "Setpoint Temperature (C)".
    pub setpoint_c: f64,
    /// "Deadband Temperature (C)"; 8.17 K when absent.
    #[serde(default)]
    pub deadband_k: Option<f64>,
    /// "HPWH COP (-)": the nominal coefficient of performance.
    pub cop: f64,
    /// "HPWH Capacity (W)": nominal heat output; `heat_pump_power_w` times
    /// the COP when absent.
    #[serde(default)]
    pub heat_pump_capacity_w: Option<f64>,
    /// "HPWH Power (W)": nominal electric power of the heat pump.
    #[serde(default = "default_heat_pump_power_w")]
    pub heat_pump_power_w: f64,
    /// "HPWH Parasitics (W)": standby power while the heat pump is off.
    #[serde(default = "default_parasitic_power_w")]
    pub parasitic_power_w: f64,
    /// "HPWH Fan Power (W)".
    #[serde(default = "default_fan_power_w")]
    pub fan_power_w: f64,
    /// "HPWH SHR (-)": the sensible share of the heat taken from the air.
    #[serde(default = "default_sensible_heat_ratio")]
    pub sensible_heat_ratio: f64,
    /// "HPWH Interaction Factor (-)": the share of the heater's heat exchange
    /// that reaches the zone. OCHRE's default for a heater indoors.
    #[serde(default = "default_interaction_factor")]
    pub interaction_factor: f64,
    /// "HPWH Wall Interaction Factor (-)": the share of the heat it gives
    /// the zone that goes to the interior walls, in a dwelling with an
    /// envelope.
    #[serde(default = "default_wall_interaction_factor")]
    pub wall_interaction_factor: f64,
    /// Never use the resistance elements.
    #[serde(default)]
    pub hp_only_mode: bool,
    /// "Capacity (W)" of each resistance element.
    #[serde(default = "default_capacity_w")]
    pub capacity_w: f64,
    /// "Efficiency (-)" of the resistance elements.
    #[serde(default = "default_efficiency")]
    pub efficiency: f64,
    /// "Max Tank Temperature (C)"; 140 degrees F when absent.
    #[serde(default = "default_max_tank_temperature_c")]
    pub max_tank_temperature_c: f64,
    /// "Max Setpoint Ramp Rate (C/min)".
    #[serde(default)]
    pub max_setpoint_ramp_rate_c_per_min: Option<f64>,
    /// "Max Power (kW)".
    #[serde(default)]
    pub max_power_kw: Option<f64>,
    /// Deliver the exact heat the tank needs each step instead of switching
    /// with a thermostat; OCHRE's default at five minutes and more.
    #[serde(default)]
    pub use_ideal_capacity: Option<bool>,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Water Heating Minimum On Time" of the elements, in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Water Heating Minimum Off Time", in seconds. OCHRE replaces
    /// it by `heat_pump_min_off_s`; it is kept for the description's symmetry.
    #[serde(default)]
    pub min_off_s: u64,
    /// "HPWH Minimum On Time (min)" of the heat pump, in seconds; ten minutes
    /// when absent.
    #[serde(default = "default_heat_pump_min_on_s")]
    pub heat_pump_min_on_s: u64,
    /// "HPWH Minimum Off Time (min)", in seconds.
    #[serde(default)]
    pub heat_pump_min_off_s: u64,
}

impl HeatPumpWaterHeaterSpec {
    /// A heater with OCHRE's defaults around `tank`, a setpoint and a COP.
    pub fn new(tank: WaterTankSpec, setpoint_c: f64, cop: f64) -> Self {
        Self {
            name: default_heat_pump_water_heater_name(),
            tank,
            setpoint_c,
            deadband_k: None,
            cop,
            heat_pump_capacity_w: None,
            heat_pump_power_w: default_heat_pump_power_w(),
            parasitic_power_w: default_parasitic_power_w(),
            fan_power_w: default_fan_power_w(),
            sensible_heat_ratio: default_sensible_heat_ratio(),
            interaction_factor: default_interaction_factor(),
            wall_interaction_factor: default_wall_interaction_factor(),
            hp_only_mode: false,
            capacity_w: default_capacity_w(),
            efficiency: default_efficiency(),
            max_tank_temperature_c: default_max_tank_temperature_c(),
            max_setpoint_ramp_rate_c_per_min: None,
            max_power_kw: None,
            use_ideal_capacity: None,
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
            heat_pump_min_on_s: default_heat_pump_min_on_s(),
            heat_pump_min_off_s: 0,
        }
    }
}

/// One device of a dwelling.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EquipmentSpec {
    Scheduled(ScheduledLoadSpec),
    ElectricResistanceWaterHeater(ElectricResistanceWaterHeaterSpec),
    HeatPumpWaterHeater(HeatPumpWaterHeaterSpec),
    GasWaterHeater(GasWaterHeaterSpec),
    TanklessWaterHeater(TanklessWaterHeaterSpec),
    Battery(BatterySpec),
    ElectricVehicle(ElectricVehicleSpec),
    Pv(PvSpec),
    EventBased(EventLoadSpec),
    /// Heating or cooling equipment; the dwelling needs an `envelope`.
    Hvac(HvacSpec),
    /// A gas generator or fuel cell.
    GasGenerator(GasGeneratorSpec),
}

impl EquipmentSpec {
    pub fn name(&self) -> &str {
        match self {
            EquipmentSpec::Scheduled(spec) => &spec.name,
            EquipmentSpec::ElectricResistanceWaterHeater(spec) => &spec.name,
            EquipmentSpec::HeatPumpWaterHeater(spec) => &spec.name,
            EquipmentSpec::GasWaterHeater(spec) => &spec.name,
            EquipmentSpec::TanklessWaterHeater(spec) => &spec.name,
            EquipmentSpec::Battery(spec) => &spec.name,
            EquipmentSpec::ElectricVehicle(spec) => &spec.name,
            EquipmentSpec::Pv(spec) => &spec.name,
            EquipmentSpec::EventBased(spec) => &spec.name,
            EquipmentSpec::Hvac(spec) => spec.device.name(),
            EquipmentSpec::GasGenerator(spec) => &spec.name,
        }
    }
}

fn default_name() -> String {
    "dwelling".to_owned()
}

/// A dwelling: a time grid and the devices behind one meter. Devices update
/// in the order given, as an OCHRE dwelling updates its equipment in the
/// order it holds them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DwellingSpec {
    #[serde(default = "default_name")]
    pub name: String,
    pub time: TimeGrid,
    pub equipment: Vec<EquipmentSpec>,
    /// The building around the devices. With it the dwelling computes its
    /// indoor temperature, and devices give their heat to its zones.
    #[serde(default)]
    pub envelope: Option<EnvelopeSpec>,
    #[serde(default)]
    pub options: ModelOptions,
}

impl DwellingSpec {
    /// Parse a description from JSON.
    pub fn from_json(text: &str) -> Result<Self, DwellingError> {
        serde_json::from_str(text).map_err(|e| DwellingError::InvalidRequest(e.to_string()))
    }

    pub(crate) fn validate(&self) -> Result<(), DwellingError> {
        if self.time.step_s == 0 {
            return Err(DwellingError::InvalidRequest(
                "time.step_s must be positive".to_owned(),
            ));
        }
        if self.time.steps == 0 {
            return Err(DwellingError::InvalidRequest(
                "time.steps must be positive".to_owned(),
            ));
        }
        for (i, spec) in self.equipment.iter().enumerate() {
            let name = spec.name();
            if name.is_empty() {
                return Err(DwellingError::InvalidRequest(format!(
                    "equipment[{i}] has an empty name"
                )));
            }
            if self.equipment[..i].iter().any(|other| other.name() == name) {
                return Err(DwellingError::InvalidRequest(format!(
                    "equipment name `{name}` appears more than once"
                )));
            }
        }
        Ok(())
    }
}

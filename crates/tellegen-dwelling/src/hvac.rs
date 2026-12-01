//! Heating and cooling equipment: furnaces, boilers, baseboards, air
//! conditioners and heat pumps, each acting on a building envelope.
//!
//! Translated from `ochre/Equipment/HVAC.py` of OCHRE 0.9.2. A device runs
//! either with ideal capacity, where it delivers each step what holds the
//! setpoint, or behind a thermostat with a deadband. Air conditioners and
//! heat pumps follow the biquadratic performance curves OCHRE takes from
//! D. Cutler et al. (2013), "Improved Modeling of Residential Air
//! Conditioners and Heat Pumps for Energy Calculations"; the tables under
//! `src/ochre_defaults` are OCHRE's.
//!
//! A device with more than one speed takes capacity, EIR and SHR per
//! speed; [`HvacSpec::set_multispeed`] fills them from OCHRE's table.
//!
//! Not translated: duty cycle control, the duct efficiency of ASHRAE 152
//! (the caller gives it), and the equivalent battery model, which OCHRE
//! marks as unfinished.

use serde::{Deserialize, Serialize};

use crate::envelope::{Envelope, ZoneName};
use crate::equipment::{Control, Core, EndUse, EquipmentResult, OFF, ON, ON_OFF};
use crate::error::DwellingError;
use crate::model::power::cube;
use crate::model::{coil, psychro};
use crate::request::{ModelOptions, TimeGrid, ZipChoice};
use crate::schedule::{Column, ScheduleTable};
use crate::water_heater::zip_data;

/// Heat capacity of air in kJ/kg-K, as `HVAC.py` has it.
const CP_AIR: f64 = 1.005;
/// Density of air in kg/m^3.
const RHO_AIR: f64 = 1.2041;
/// OCHRE's `kwh_to_therms`, to the digit its unit conversion returns.
const KWH_TO_THERMS: f64 = 0.034121411564883755;
/// 350 and 312 cfm per ton of capacity in m^3/s per W, likewise: the air
/// flow of a heater and of a cooler without performance curves.
const HEATER_FLOW_PER_W: f64 = 4.696857942706357e-05;
const COOLER_FLOW_PER_W: f64 = 4.186913366069667e-05;

const HEAT_PUMP_MODES: &[&str] = &["HP On", "HP and ER On", "ER On", "Off"];
const HP_ON: usize = 0;
const HP_AND_ER_ON: usize = 1;
const ER_ON: usize = 2;
const HP_OFF: usize = 3;

/// Degrees Fahrenheit in degrees C, in the order OCHRE's unit conversion
/// computes it, which decides the last digits.
fn f_to_c(fahrenheit: f64) -> f64 {
    (fahrenheit * (5.0 / 9.0) + (233.15 + 200.0 / 9.0)) - 273.15
}

/// OCHRE's HVAC classes, by their names in snake case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HvacKind {
    GenericHeater,
    GenericCooler,
    ElectricFurnace,
    ElectricBoiler,
    ElectricBaseboard,
    GasFurnace,
    GasBoiler,
    AirConditioner,
    RoomAc,
    AshpCooler,
    MshpCooler,
    HeatPumpHeater,
    AshpHeater,
    MshpHeater,
}

impl HvacKind {
    /// OCHRE's equipment name.
    pub fn name(self) -> &'static str {
        match self {
            HvacKind::GenericHeater => "Generic Heater",
            HvacKind::GenericCooler => "Generic Cooler",
            HvacKind::ElectricFurnace => "Electric Furnace",
            HvacKind::ElectricBoiler => "Electric Boiler",
            HvacKind::ElectricBaseboard => "Electric Baseboard",
            HvacKind::GasFurnace => "Gas Furnace",
            HvacKind::GasBoiler => "Gas Boiler",
            HvacKind::AirConditioner => "Air Conditioner",
            HvacKind::RoomAc => "Room AC",
            HvacKind::AshpCooler => "ASHP Cooler",
            HvacKind::MshpCooler => "MSHP Cooler",
            HvacKind::HeatPumpHeater => "Heat Pump Heater",
            HvacKind::AshpHeater => "ASHP Heater",
            HvacKind::MshpHeater => "MSHP Heater",
        }
    }

    pub fn is_heater(self) -> bool {
        !matches!(
            self,
            HvacKind::GenericCooler
                | HvacKind::AirConditioner
                | HvacKind::RoomAc
                | HvacKind::AshpCooler
                | HvacKind::MshpCooler
        )
    }

    fn is_gas(self) -> bool {
        matches!(self, HvacKind::GasFurnace | HvacKind::GasBoiler)
    }

    /// OCHRE's biquadratic table for a `DynamicHVAC` class; none for the
    /// classes that run at their rated capacity and efficiency.
    fn biquadratic_table(self) -> Option<&'static str> {
        match self {
            HvacKind::AirConditioner => Some(include_str!(
                "ochre_defaults/biquadratic_air_conditioner.csv"
            )),
            HvacKind::RoomAc => Some(include_str!("ochre_defaults/biquadratic_room_ac.csv")),
            HvacKind::AshpCooler => {
                Some(include_str!("ochre_defaults/biquadratic_ashp_cooler.csv"))
            }
            HvacKind::MshpCooler => {
                Some(include_str!("ochre_defaults/biquadratic_mshp_cooler.csv"))
            }
            HvacKind::HeatPumpHeater => Some(include_str!(
                "ochre_defaults/biquadratic_heat_pump_heater.csv"
            )),
            HvacKind::AshpHeater => {
                Some(include_str!("ochre_defaults/biquadratic_ashp_heater.csv"))
            }
            HvacKind::MshpHeater => {
                Some(include_str!("ochre_defaults/biquadratic_mshp_heater.csv"))
            }
            _ => None,
        }
    }

    fn is_dynamic(self) -> bool {
        self.biquadratic_table().is_some()
    }

    fn is_heat_pump_heater(self) -> bool {
        matches!(
            self,
            HvacKind::HeatPumpHeater | HvacKind::AshpHeater | HvacKind::MshpHeater
        )
    }

    fn has_backup(self) -> bool {
        matches!(self, HvacKind::AshpHeater | HvacKind::MshpHeater)
    }

    /// Crankcase heater of a cooler: its power in kW and the outdoor
    /// temperature in degrees C below which it runs while the cooler is off.
    fn crankcase(self) -> Option<(f64, f64)> {
        match self {
            HvacKind::AirConditioner | HvacKind::RoomAc | HvacKind::AshpCooler => {
                Some((0.050, f_to_c(55.0)))
            }
            HvacKind::MshpCooler => Some((0.015, f_to_c(32.0))),
            _ => None,
        }
    }
}

/// How a two-speed device chooses its speed: OCHRE's `control_type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TwoSpeedControl {
    /// High speed when the temperature keeps moving away from the setpoint.
    #[default]
    Time,
    /// Low speed in the first step after switching on, then high.
    Time2,
    /// High speed by a second thermostat band.
    Setpoint,
}

fn one() -> f64 {
    1.0
}

fn default_deadband_offset() -> f64 {
    0.2
}

fn five() -> f64 {
    5.0
}

fn default_hp_lockout() -> Option<f64> {
    Some(-17.78)
}

fn default_er_lockout() -> f64 {
    4.44
}

/// The backup resistance element of an air-source heat pump.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BackupSpec {
    /// "Backup Capacity (W)".
    pub capacity_w: f64,
    /// "Backup EIR (-)".
    #[serde(default = "one")]
    pub eir: f64,
    /// "Heat Pump Lockout Temperature (C)": outdoors below it the heat pump
    /// stays off. None for no lockout.
    #[serde(default = "default_hp_lockout")]
    pub heat_pump_lockout_temperature_c: Option<f64>,
    /// "Backup Lockout Temperature (C)": outdoors at or above it the element
    /// stays off under a thermostat.
    #[serde(default = "default_er_lockout")]
    pub lockout_temperature_c: f64,
    /// "Backup Setpoint Offset (C)": how far under the setpoint the element
    /// switches on; by default the deadband times (1.8 less its offset).
    #[serde(default)]
    pub setpoint_offset_c: Option<f64>,
    /// "Backup Lockout Time (minutes)" after the setpoint was raised.
    #[serde(default)]
    pub lockout_time_min: f64,
    /// "Backup Soft Lockout Time (minutes)", during which the element stays
    /// off while the room warms; by default the lockout time.
    #[serde(default)]
    pub soft_lockout_time_min: Option<f64>,
    /// "Minimum Backup On Time (minutes)".
    #[serde(default)]
    pub minimum_on_time_min: f64,
}

/// One heating or cooling device, in OCHRE's property names. It reads the
/// schedule column `HVAC Heating Setpoint (C)` or `HVAC Cooling Setpoint
/// (C)`, the matching `... Deadband (C)` when present, and for an air
/// conditioner or heat pump `Ambient Dry Bulb (C)`; a heat pump heater also
/// `Ambient Humidity Ratio (-)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HvacSpec {
    /// Which of OCHRE's HVAC classes the device is.
    pub device: HvacKind,
    /// "Capacity (W)", one value per speed from the lowest.
    pub capacity_w: Vec<f64>,
    /// "EIR (-)": energy input per unit of capacity, one value per speed.
    pub eir: Vec<f64>,
    /// "SHR (-)" of a cooler, one value or one per speed; 1 when absent.
    #[serde(default)]
    pub shr: Option<Vec<f64>>,
    /// "Rated Auxiliary Power (W)": the fan at the highest speed.
    pub rated_auxiliary_power_w: f64,
    /// "Minimum Capacity (W)" under ideal capacity; below it the device is
    /// off.
    #[serde(default)]
    pub minimum_capacity_w: f64,
    /// "Conditioned Space Fraction (-)".
    #[serde(default = "one")]
    pub conditioned_space_fraction: f64,
    /// "DSE (-)" of the ducts: the share of the heat that reaches the rooms.
    #[serde(default = "one")]
    pub duct_dse: f64,
    /// The zone the ducts lose their heat to; none loses it outdoors.
    #[serde(default)]
    pub duct_zone: Option<ZoneName>,
    /// "Basement Airflow Ratio (-)": the share of the delivered heat that
    /// goes to the foundation zone. OCHRE takes 0.2 for a heater in a house
    /// with a finished basement and 0 otherwise.
    #[serde(default)]
    pub basement_airflow_ratio: f64,
    /// "Deadband Temperature (C)".
    #[serde(default = "one")]
    pub deadband_k: f64,
    /// "Deadband Offset (C)": the share of the deadband beyond the setpoint.
    #[serde(default = "default_deadband_offset")]
    pub deadband_offset: f64,
    /// `use_ideal_capacity`; by default from a time step of five minutes,
    /// and for four speeds.
    #[serde(default)]
    pub use_ideal_capacity: Option<bool>,
    /// "HVAC Heating Minimum On Time" and "... Off Time" in minutes, or the
    /// cooling ones.
    #[serde(default)]
    pub minimum_on_time_min: f64,
    #[serde(default)]
    pub minimum_off_time_min: f64,
    /// `control_type` of a two-speed device.
    #[serde(default)]
    pub two_speed_control: TwoSpeedControl,
    /// "Minimum Low Time (minutes)" and "Minimum High Time (minutes)".
    #[serde(default = "five")]
    pub minimum_low_time_min: f64,
    #[serde(default = "five")]
    pub minimum_high_time_min: f64,
    /// "Startup Capacity Degradation (-)".
    #[serde(default)]
    pub startup_capacity_degradation: f64,
    /// "Disable HVAC Biquadratics": run at rated capacity and efficiency.
    #[serde(default)]
    pub disable_biquadratics: bool,
    /// "Disable HVAC Part Load Factor".
    #[serde(default)]
    pub disable_part_load_factor: bool,
    /// The backup element of an air-source or minisplit heat pump heater.
    #[serde(default)]
    pub backup: Option<BackupSpec>,
    #[serde(default)]
    pub zip: ZipChoice,
}

/// The performance curves of one speed.
#[derive(Clone, Debug)]
struct Biquadratic {
    eir_t: [f64; 6],
    eir_ff: [f64; 3],
    eir_plr: [f64; 3],
    cap_t: [f64; 6],
    cap_ff: [f64; 3],
    min_twb: f64,
    max_twb: f64,
    min_tdb: f64,
    max_tdb: f64,
    min_ff: f64,
    max_ff: f64,
    min_plf: f64,
    max_plf: f64,
}

/// `DynamicHVAC.initialize_biquad_params`: the columns of a table that
/// belong to a number of speeds, in file order.
fn biquadratics(
    table: &str,
    n_speeds: usize,
    no_part_load_factor: bool,
) -> Result<Vec<Biquadratic>, DwellingError> {
    let speed_type = match n_speeds {
        1 => "Single",
        2 => "Double",
        4 => "Variable",
        other => {
            return Err(DwellingError::InvalidRequest(format!(
                "unknown number of speeds ({other}); should be 1, 2 or 4"
            )))
        }
    };
    let mut lines = table.lines().map(|line| line.trim_end_matches('\r'));
    let header: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    let columns: Vec<usize> = (1..header.len())
        .filter(|c| header[*c].split('_').next() == Some(speed_type))
        .collect();
    if columns.len() != n_speeds {
        return Err(DwellingError::InvalidRequest(format!(
            "number of speeds ({n_speeds}) does not match number of biquadratic equations ({})",
            columns.len()
        )));
    }
    let rows: Vec<Vec<&str>> = lines
        .filter(|l| !l.is_empty())
        .map(|l| l.split(',').collect())
        .collect();
    let value = |name: &str, column: usize, default: f64| -> f64 {
        rows.iter()
            .find(|row| row[0] == name)
            .map_or(default, |row| {
                row.get(column)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(f64::NAN)
            })
    };
    Ok(columns
        .iter()
        .map(|&c| {
            let six = |p: &str| {
                ["a", "b", "c", "d", "e", "f"].map(|x| value(&format!("{x}_{p}"), c, f64::NAN))
            };
            let three = |p: &str| ["a", "b", "c"].map(|x| value(&format!("{x}_{p}"), c, f64::NAN));
            Biquadratic {
                eir_t: six("eir_t"),
                eir_ff: three("eir_ff"),
                eir_plr: if no_part_load_factor {
                    [1.0, 0.0, 0.0]
                } else {
                    three("eir_plr")
                },
                cap_t: six("cap_t"),
                cap_ff: three("cap_ff"),
                min_twb: value("min_Twb", c, -100.0),
                max_twb: value("max_Twb", c, 100.0),
                min_tdb: value("min_Tdb", c, -100.0),
                max_tdb: value("max_Tdb", c, 100.0),
                min_ff: value("min_ff", c, 0.0),
                max_ff: value("max_ff", c, 1.0),
                min_plf: value("min_plf", c, 0.7),
                max_plf: value("max_plf", c, 1.0),
            }
        })
        .collect())
}

/// The ratings of a device with more than one speed, relative to its rated
/// capacity: one row of OCHRE's `HVAC Multispeed Parameters.csv`.
#[derive(Clone, Debug, PartialEq)]
pub struct MultispeedRatings {
    /// Capacity of each speed over the rated capacity, from the lowest.
    pub capacity_ratios: Vec<f64>,
    /// Coefficient of performance of each speed.
    pub cops: Vec<f64>,
    /// Sensible heat ratio of each speed; 1 where the table has none.
    pub shrs: Vec<f64>,
}

/// Look a device up in OCHRE's table of multi-speed ratings, as
/// `DynamicHVAC` does for more than one speed: by its class, its rated
/// efficiency as the table writes it ("17.0 SEER", "8.7 HSPF") and its
/// number of speeds.
pub fn multispeed_ratings(
    kind: HvacKind,
    rated_efficiency: &str,
    n_speeds: usize,
) -> Result<MultispeedRatings, DwellingError> {
    let table = include_str!("ochre_defaults/hvac_multispeed_parameters.csv");
    let mut lines = table.lines().map(|line| line.trim_end_matches('\r'));
    let header: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    let speeds = n_speeds.to_string();
    let rows: Vec<Vec<&str>> = lines
        .map(|line| line.split(',').collect::<Vec<_>>())
        .filter(|row| {
            row.len() > 2 && row[0] == kind.name() && row[1] == rated_efficiency && row[2] == speeds
        })
        .collect();
    let [row] = rows.as_slice() else {
        return Err(DwellingError::InvalidRequest(format!(
            "Cannot find multispeed parameters for {n_speeds}-speed {rated_efficiency} {}",
            kind.name()
        )));
    };
    let column = |name: String| -> Vec<f64> {
        (1..=n_speeds)
            .map(|speed| {
                header
                    .iter()
                    .position(|h| *h == format!("{name} {speed}"))
                    .and_then(|c| row.get(c))
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(f64::NAN)
            })
            .collect()
    };
    Ok(MultispeedRatings {
        capacity_ratios: column("Capacity Ratio".to_owned()),
        cops: column("COP".to_owned()),
        shrs: column("SHR".to_owned())
            .into_iter()
            .map(|shr| if shr.is_nan() { 1.0 } else { shr })
            .collect(),
    })
}

impl HvacSpec {
    /// Give a device with more than one speed its capacity, EIR and SHR per
    /// speed from OCHRE's table, as `DynamicHVAC` does: the rated capacity
    /// times each speed's ratio, and the inverse of each speed's COP.
    pub fn set_multispeed(
        &mut self,
        rated_capacity_w: f64,
        rated_efficiency: &str,
        n_speeds: usize,
    ) -> Result<(), DwellingError> {
        let ratings = multispeed_ratings(self.device, rated_efficiency, n_speeds)?;
        self.capacity_w = ratings
            .capacity_ratios
            .iter()
            .map(|ratio| rated_capacity_w * ratio)
            .collect();
        self.eir = ratings.cops.iter().map(|cop| 1.0 / cop).collect();
        self.shr = Some(ratings.shrs);
        Ok(())
    }
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).fold(0.0, |sum, (x, y)| sum + x * y)
}

/// OCHRE's `speed_idx`: an index set by a thermostat, or a fraction set
/// from an ideal capacity. Which of the two it is decides how the
/// efficiency is computed, also where the fraction is a whole number.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Speed {
    Index(usize),
    Fraction(f64),
}

impl Speed {
    fn value(self) -> f64 {
        match self {
            #[allow(clippy::cast_precision_loss)]
            Speed::Index(index) => index as f64,
            Speed::Fraction(fraction) => fraction,
        }
    }
}

/// What a `DynamicHVAC` keeps beyond the base class.
#[derive(Clone, Debug)]
struct Dynamic {
    control: TwoSpeedControl,
    disable_speeds: Vec<bool>,
    time_in_speed_s: f64,
    min_time_in_speed_s: [f64; 2],
    startup_cap_mult: f64,
    c_d: f64,
    /// Microseconds since the heat pump started, as OCHRE's time deltas.
    time_from_start_us: f64,
    biquadratics: Option<Vec<Biquadratic>>,
}

/// The backup element while the heat pump runs.
#[derive(Clone, Debug)]
struct Backup {
    capacity_rated: f64,
    eir_rated: f64,
    capacity: f64,
    ext_capacity: Option<f64>,
    ext_capacity_frac: f64,
    hp_lockout_temp: Option<f64>,
    er_lockout_temp: f64,
    setpoint_offset: f64,
    hard_lockout_s: f64,
    soft_lockout_s: f64,
    lockout_time_s: f64,
    prev_setpoint: f64,
}

/// A heating or cooling device.
#[derive(Clone, Debug)]
pub struct Hvac {
    core: Core,
    kind: HvacKind,
    is_heater: bool,
    hvac_mult: f64,
    step_s: f64,
    n_speeds: usize,
    speed: Speed,
    capacity_list: Vec<f64>,
    /// The capacity of every speed in the step's conditions, under ideal
    /// capacity; kept between steps to save the allocation.
    capacities: Vec<f64>,
    eir_list: Vec<f64>,
    flow_rate_list: Vec<f64>,
    fan_power_list: Vec<f64>,
    ao_list: Option<Vec<f64>>,
    capacity: f64,
    capacity_ideal: f64,
    capacity_max: f64,
    capacity_min: f64,
    space_fraction: f64,
    delivered_heat: f64,
    eir: f64,
    eir_max: f64,
    shr: f64,
    fan_power_per_flow_rate: f64,
    fan_power: f64,
    fan_power_max: f64,
    fan_power_ratio: f64,
    coil_input_db: f64,
    coil_input_wb: f64,
    duct_dse: f64,
    zone_fractions: Vec<(ZoneName, f64)>,
    temp_setpoint: f64,
    temp_deadband: f64,
    deadband_offset: f64,
    temp_indoor_prev: f64,
    mode_prev: usize,
    ext_capacity: Option<f64>,
    ext_capacity_frac: f64,
    sensible_gain: f64,
    latent_gain: f64,
    use_ideal_capacity: bool,
    dynamic: Option<Dynamic>,
    defrost: bool,
    power_defrost: f64,
    defrost_power_mult: f64,
    backup: Option<Backup>,
    /// A gas boiler's curve: whether it condenses, and its outlet
    /// temperature in degrees C.
    boiler: Option<(bool, f64)>,
    pan_heater_on: bool,
    setpoints: Column,
    deadbands: Option<Column>,
    ambient: Option<Column>,
    ambient_humidity_ratio: Option<Column>,
    ambient_pressure: Option<Column>,
    /// The setpoint and deadband of the step, after any control signal.
    step_setpoint: f64,
    step_deadband: Option<f64>,
    row: usize,
    next_row: usize,
    steps: usize,
    voltage: f64,
    warnings: Vec<String>,
}

fn column(
    schedule: &ScheduleTable,
    key: &str,
    steps: usize,
) -> Result<Option<Column>, DwellingError> {
    schedule.for_steps(key, steps)
}

impl Hvac {
    pub fn new(
        spec: &HvacSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        envelope: &Envelope,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let kind = spec.device;
        let name = kind.name();
        let invalid =
            |message: String| DwellingError::InvalidRequest(format!("`{name}`: {message}"));
        let is_heater = kind.is_heater();
        let end_use = if is_heater {
            EndUse::HvacHeating
        } else {
            EndUse::HvacCooling
        };
        let n_speeds = if kind.is_dynamic() {
            spec.capacity_w.len()
        } else {
            1
        };
        if spec.capacity_w.len() != n_speeds || spec.eir.len() != n_speeds || n_speeds == 0 {
            return Err(invalid(format!(
                "number of speeds ({n_speeds}) does not match the capacities ({}) and EIRs ({})",
                spec.capacity_w.len(),
                spec.eir.len()
            )));
        }
        let mut capacity_list = vec![0.0];
        capacity_list.extend(&spec.capacity_w);
        if capacity_list.windows(2).any(|pair| pair[1] <= pair[0]) {
            return Err(invalid(
                "capacities must be positive and rise with the speed".to_owned(),
            ));
        }
        let mut eir_list = vec![spec.eir[0]];
        eir_list.extend(&spec.eir);
        let capacity_max = capacity_list[n_speeds];
        let eir_max = eir_list[n_speeds];

        // OCHRE takes the lowest speed's SHR for "off" where it has a list,
        // and 0 where it has one value.
        let shr_list: Vec<f64> = match spec.shr.as_deref() {
            None => vec![0.0, 1.0],
            Some([shr]) => vec![0.0, *shr],
            Some(list) if list.len() == n_speeds => {
                let mut with_off = vec![list[0]];
                with_off.extend(list);
                with_off
            }
            Some(list) => {
                return Err(invalid(format!(
                    "{} SHRs for {n_speeds} speeds",
                    list.len()
                )));
            }
        };

        let flow_rate_list: Vec<f64> = if kind.is_dynamic() {
            // From the capacity and the supply air temperature, at the
            // indoor conditions of ASHRAE Standard 152.
            let delta_t = if is_heater {
                f_to_c(105.0) - 20.0
            } else {
                let supply_f = (54.0 + (58.0 - 54.0) * (shr_list[n_speeds] - 0.8) / (0.85 - 0.80))
                    .clamp(54.0, 58.0);
                25.5 - f_to_c(supply_f)
            };
            capacity_list
                .iter()
                .map(|cap| cap / 1000.0 / RHO_AIR / CP_AIR / delta_t)
                .collect()
        } else {
            let ratio = if is_heater {
                HEATER_FLOW_PER_W
            } else {
                COOLER_FLOW_PER_W
            };
            capacity_list.iter().map(|cap| ratio * cap).collect()
        };
        let rated_flow_rate = flow_rate_list
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let fan_power_per_flow_rate = spec.rated_auxiliary_power_w / rated_flow_rate;
        let fan_power_list: Vec<f64> = flow_rate_list
            .iter()
            .map(|rate| fan_power_per_flow_rate * rate)
            .collect();
        let fan_power_max = fan_power_list
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);

        let steps = time.steps;
        let setpoint_key = format!("{} Setpoint (C)", end_use.name());
        let setpoints = column(schedule, &setpoint_key, steps)?.ok_or_else(|| {
            DwellingError::Schedule(format!("no column `{setpoint_key}` for {name}"))
        })?;
        let initial_setpoint = setpoints[0];
        let ambient = column(schedule, "Ambient Dry Bulb (C)", steps)?;
        let ambient_humidity_ratio = column(schedule, "Ambient Humidity Ratio (-)", steps)?;
        let ambient_pressure = column(schedule, "Ambient Pressure (kPa)", steps)?;
        let indoor_has_humidity = envelope
            .zone(ZoneName::Indoor)
            .is_some_and(|zone| zone.humidity.is_some());
        let missing = |key: &str| DwellingError::Schedule(format!("no column `{key}` for {name}"));
        if kind.is_dynamic() && ambient.is_none() {
            return Err(missing("Ambient Dry Bulb (C)"));
        }
        if kind.is_heat_pump_heater() || (!is_heater && !indoor_has_humidity) {
            if ambient_humidity_ratio.is_none() {
                return Err(missing("Ambient Humidity Ratio (-)"));
            }
            if ambient_pressure.is_none() {
                return Err(missing("Ambient Pressure (kPa)"));
            }
        }

        // Where the heat goes: the living space, the zone of the ducts, and
        // the foundation.
        let mut duct_dse = spec.duct_dse;
        let mut duct_zone = spec.duct_zone.filter(|zone| envelope.zone(*zone).is_some());
        let mut warnings = Vec::new();
        if duct_dse < 1.0 && duct_zone == Some(ZoneName::Indoor) {
            warnings.push("Ignoring duct DSE because ducts are in Indoor zone.".to_owned());
            duct_dse = 1.0;
            duct_zone = None;
        }
        let has_foundation = envelope.zone(ZoneName::Foundation).is_some();
        let basement_frac = if has_foundation {
            spec.basement_airflow_ratio
        } else {
            0.0
        };
        let mut zone_fractions = vec![(ZoneName::Indoor, duct_dse * (1.0 - basement_frac))];
        if let (true, Some(zone)) = (duct_dse < 1.0, duct_zone) {
            zone_fractions.push((zone, 1.0 - duct_dse));
        }
        if basement_frac > 0.0 {
            match zone_fractions
                .iter_mut()
                .find(|(zone, _)| *zone == ZoneName::Foundation)
            {
                Some(entry) if duct_zone == Some(ZoneName::Foundation) => {
                    entry.1 += duct_dse * basement_frac;
                }
                _ => zone_fractions.push((ZoneName::Foundation, duct_dse * basement_frac)),
            }
        }
        // OCHRE sets a baseboard's efficiency to 1 after the shares above.
        if kind == HvacKind::ElectricBaseboard {
            duct_dse = 1.0;
        }

        let ao_list = if is_heater {
            None
        } else if kind.is_dynamic() {
            let rated_db = f_to_c(80.0);
            let rated_w =
                psychro::hum_ratio_from_t_wet_bulb(rated_db, f_to_c(67.0), 101.3 * 1000.0)?;
            let mut list = Vec::with_capacity(n_speeds + 1);
            for speed in 1..=n_speeds {
                list.push(coil::ao_factor(
                    rated_db,
                    rated_w,
                    101.3,
                    capacity_list[speed] / 1000.0,
                    flow_rate_list[speed],
                    shr_list[speed],
                )?);
            }
            list.insert(0, list[0]);
            Some(list)
        } else {
            Some(vec![10.0; n_speeds + 1])
        };

        let dynamic = if kind.is_dynamic() {
            let biquadratics = match (spec.disable_biquadratics, kind.biquadratic_table()) {
                (false, Some(table)) => Some(biquadratics(
                    table,
                    n_speeds,
                    spec.disable_part_load_factor,
                )?),
                _ => None,
            };
            if eir_max > 0.5 {
                warnings.push(format!("Low EIR: {eir_max} (at full capacity)"));
            }
            Some(Dynamic {
                control: spec.two_speed_control,
                disable_speeds: vec![false; n_speeds],
                time_in_speed_s: 0.0,
                min_time_in_speed_s: [
                    spec.minimum_low_time_min * 60.0,
                    spec.minimum_high_time_min * 60.0,
                ],
                startup_cap_mult: 1.0,
                c_d: spec.startup_capacity_degradation,
                time_from_start_us: 0.0,
                biquadratics,
            })
        } else {
            None
        };

        let backup = match (kind.has_backup(), &spec.backup) {
            (true, Some(backup)) => {
                let soft = backup
                    .soft_lockout_time_min
                    .unwrap_or(backup.lockout_time_min);
                let soft = if soft < backup.lockout_time_min {
                    warnings.push(
                        "Backup Soft Lockout Time is less than Backup Lockout Time. \
                         Setting Backup Soft Lockout Time to Backup Lockout Time."
                            .to_owned(),
                    );
                    backup.lockout_time_min
                } else {
                    soft
                };
                Some(Backup {
                    capacity_rated: backup.capacity_w,
                    eir_rated: backup.eir,
                    capacity: 0.0,
                    ext_capacity: None,
                    ext_capacity_frac: 1.0,
                    hp_lockout_temp: backup.heat_pump_lockout_temperature_c,
                    er_lockout_temp: backup.lockout_temperature_c,
                    setpoint_offset: backup
                        .setpoint_offset_c
                        .unwrap_or(spec.deadband_k * (1.8 - spec.deadband_offset)),
                    hard_lockout_s: backup.lockout_time_min * 60.0,
                    soft_lockout_s: soft * 60.0,
                    lockout_time_s: 0.0,
                    prev_setpoint: initial_setpoint,
                })
            }
            (true, None) => {
                return Err(invalid(
                    "a heat pump heater of this kind needs a `backup`".to_owned(),
                ))
            }
            (false, Some(_)) => {
                return Err(invalid(
                    "only an ASHP or MSHP heater has a `backup`".to_owned(),
                ))
            }
            (false, None) => None,
        };

        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let seconds = |minutes: f64| (minutes * 60.0) as u64;
        let modes = if backup.is_some() {
            HEAT_PUMP_MODES
        } else {
            ON_OFF
        };
        let mut core = Core::new(
            name.to_owned(),
            end_use,
            u64::from(time.step_s),
            modes,
            seconds(spec.minimum_on_time_min),
            seconds(spec.minimum_off_time_min),
            zip_data(spec.zip, name),
            options.zip_assignment,
        );
        if let Some(backup) = &spec.backup {
            core.set_min_time(HP_AND_ER_ON, seconds(backup.minimum_on_time_min));
            core.set_min_time(ER_ON, seconds(backup.minimum_on_time_min));
        }
        let off = if backup.is_some() { HP_OFF } else { OFF };

        Ok(Self {
            core,
            kind,
            is_heater,
            hvac_mult: if is_heater { 1.0 } else { -1.0 },
            step_s: f64::from(time.step_s),
            n_speeds,
            speed: Speed::Index(1),
            capacity: capacity_list[1],
            capacity_ideal: capacity_list[1],
            capacity_max,
            capacity_min: spec.minimum_capacity_w,
            space_fraction: spec.conditioned_space_fraction,
            delivered_heat: 0.0,
            eir: eir_list[1],
            eir_max,
            shr: shr_list[1],
            fan_power_per_flow_rate,
            fan_power: 0.0,
            fan_power_max,
            fan_power_ratio: fan_power_max / (capacity_max * eir_max),
            coil_input_db: initial_setpoint,
            coil_input_wb: initial_setpoint,
            duct_dse,
            zone_fractions,
            temp_setpoint: initial_setpoint,
            temp_deadband: spec.deadband_k,
            deadband_offset: spec.deadband_offset,
            temp_indoor_prev: initial_setpoint,
            mode_prev: off,
            ext_capacity: None,
            ext_capacity_frac: 1.0,
            sensible_gain: 0.0,
            latent_gain: 0.0,
            use_ideal_capacity: spec
                .use_ideal_capacity
                .unwrap_or(time.step_s >= 300 || n_speeds >= 4),
            dynamic,
            defrost: false,
            power_defrost: 0.0,
            defrost_power_mult: 1.0,
            backup,
            boiler: (kind == HvacKind::GasBoiler).then(|| {
                // Condensing above an efficiency of 90 percent.
                let condensing = eir_max < 1.0 / 0.9;
                (condensing, if condensing { 65.56 } else { 82.22 })
            }),
            pan_heater_on: false,
            capacities: Vec::with_capacity(capacity_list.len()),
            capacity_list,
            eir_list,
            flow_rate_list,
            fan_power_list,
            ao_list,
            deadbands: column(schedule, &format!("{} Deadband (C)", end_use.name()), steps)?,
            setpoints,
            ambient,
            ambient_humidity_ratio,
            ambient_pressure,
            step_setpoint: initial_setpoint,
            step_deadband: None,
            row: 0,
            next_row: 0,
            steps,
            voltage: 1.0,
            warnings,
        })
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    pub fn kind(&self) -> HvacKind {
        self.kind
    }

    pub fn end_use(&self) -> EndUse {
        self.core.end_use
    }

    /// Whether the device burns gas; its fan is electric all the same.
    pub fn is_gas(&self) -> bool {
        self.kind.is_gas()
    }

    pub fn use_ideal_capacity(&self) -> bool {
        self.use_ideal_capacity
    }

    /// Capacity in W in the step: heat delivered by a heater, heat removed
    /// by a cooler, the fan aside.
    pub fn capacity_w(&self) -> f64 {
        self.capacity
    }

    /// The capacity that would hold the setpoint, under ideal capacity.
    pub fn ideal_capacity_w(&self) -> f64 {
        self.capacity_ideal
    }

    /// The most the device can deliver in the step's conditions, in W.
    pub fn max_capacity_w(&self) -> f64 {
        self.capacity_max
    }

    /// The backup element's capacity in the step, in W; zero without one.
    pub fn backup_capacity_w(&self) -> f64 {
        self.backup.as_ref().map_or(0.0, |backup| backup.capacity)
    }

    /// Energy input ratio in the step.
    pub fn eir(&self) -> f64 {
        self.eir
    }

    /// Sensible heat ratio in the step; 1 for a heater.
    pub fn shr(&self) -> f64 {
        self.shr
    }

    /// OCHRE's speed index: 0 is off, the number of speeds the highest;
    /// under ideal capacity a fraction between them.
    pub fn speed(&self) -> f64 {
        self.speed.value()
    }

    /// Fan power in W, within the conditioned space fraction.
    pub fn fan_power_w(&self) -> f64 {
        self.fan_power
    }

    /// OCHRE's "HVAC ... Delivered (W)": sensible heat that reaches the
    /// rooms, after duct losses.
    pub fn delivered_w(&self) -> f64 {
        self.delivered_heat.abs() * self.duct_dse
    }

    /// Sensible heat the device and its fan give the zones, in W; negative
    /// for a cooler.
    pub fn sensible_gain_w(&self) -> f64 {
        self.sensible_gain
    }

    /// Latent heat the device gives the zones, in W; negative for a cooler
    /// that dries the air.
    pub fn latent_gain_w(&self) -> f64 {
        self.latent_gain
    }

    pub fn setpoint_c(&self) -> f64 {
        self.temp_setpoint
    }

    pub fn deadband_k(&self) -> f64 {
        self.temp_deadband
    }

    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
    }

    pub fn mode_cycles(&self) -> &[u32] {
        &self.core.mode_cycles
    }

    /// Active power in kW, reactive power in kvar and gas in therms per
    /// hour, as the last `update_model` left them.
    pub(crate) fn power(&self) -> (f64, f64, f64) {
        (
            self.core.electric_kw,
            self.core.reactive_kvar,
            self.core.gas_therms_per_hour,
        )
    }

    pub fn result(&self) -> EquipmentResult {
        self.core.result()
    }

    /// Warnings raised since the last call, oldest first.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// `Simulator.update_inputs`: move to the next time step and read its
    /// schedule.
    pub fn update_inputs(&mut self) -> Result<(), DwellingError> {
        if self.next_row >= self.steps {
            return Err(DwellingError::State(format!(
                "{} is past the last of its {} time steps",
                self.core.name, self.steps
            )));
        }
        self.row = self.next_row;
        self.next_row += 1;
        self.step_setpoint = self.setpoints[self.row];
        self.step_deadband = self.deadbands.as_ref().map(|d| d[self.row]);
        Ok(())
    }

    /// `Equipment.update_model`: decide the mode, compute capacity, power
    /// and heat, and add the heat to the envelope's zones. The envelope must
    /// have had its `update_inputs` for the step. `voltage` is what OCHRE
    /// reads from the device's `current_schedule["Voltage (-)"]`, 1 when
    /// absent; at 0 the device is off. It may run more than once in a time
    /// step, as it does when a dwelling loses its grid.
    pub fn update_model(
        &mut self,
        envelope: &mut Envelope,
        voltage: f64,
        control: Option<&Control>,
    ) -> Result<(), DwellingError> {
        self.voltage = voltage;
        let requested = match control.filter(|c| !c.is_empty()) {
            Some(control) => self.update_external_control(envelope, control)?,
            None => self.update_internal_control(envelope)?,
        };
        self.core.set_mode(requested, self.voltage);
        self.calculate_power_and_heat(envelope)?;
        for (zone, fraction) in &self.zone_fractions {
            if let Some(zone) = envelope.zone_mut(*zone) {
                zone.hvac_sens_gain += self.sensible_gain * fraction;
                zone.hvac_latent_gain += self.latent_gain * fraction;
            }
        }
        self.core.run_zip(self.voltage);
        Ok(())
    }

    /// `HVAC.update_results`: forget the capacities set from outside and
    /// remember the indoor temperature and the mode. OCHRE's dwelling calls
    /// this before its envelope advances, a device that runs alone with an
    /// envelope after; the caller keeps that order.
    pub fn update_results(&mut self, envelope: &Envelope) {
        self.ext_capacity = None;
        self.temp_indoor_prev = envelope.indoor_temperature_c();
        self.mode_prev = self.core.mode;
        if let Some(backup) = &mut self.backup {
            backup.ext_capacity = None;
        }
    }

    fn model_error(&self, message: impl Into<String>) -> DwellingError {
        DwellingError::Model {
            equipment: self.core.name.to_string(),
            message: message.into(),
        }
    }

    fn mode_is(&self, part: &str) -> bool {
        self.core.mode_name().contains(part)
    }

    fn t_ext(&self) -> f64 {
        self.ambient.as_ref().map_or(f64::NAN, |a| a[self.row])
    }

    fn update_external_control(
        &mut self,
        envelope: &mut Envelope,
        control: &Control,
    ) -> Result<Option<usize>, DwellingError> {
        let ideal = self.use_ideal_capacity;
        let needs_ideal = |what: &str| DwellingError::Model {
            equipment: self.core.name.to_string(),
            message: format!("Cannot set {what}. Set `use_ideal_capacity` to True."),
        };
        if let Some(backup) = &mut self.backup {
            if control.max_er_capacity_fraction.is_some() || control.er_capacity_w.is_some() {
                if !ideal {
                    return Err(needs_ideal("ER Capacity"));
                }
                if let Some(fraction) = control.max_er_capacity_fraction {
                    backup.ext_capacity_frac = fraction;
                }
                if let Some(capacity) = control.er_capacity_w {
                    backup.ext_capacity = Some(capacity);
                }
            }
        }
        if let Some(dynamic) = &mut self.dynamic {
            // Any signal sets every speed: those it does not name are free.
            for (index, disabled) in dynamic.disable_speeds.iter_mut().enumerate() {
                *disabled = control
                    .disable_speeds
                    .as_ref()
                    .is_some_and(|speeds| speeds.contains(&(index + 1)));
            }
        }
        if let Some(setpoint) = control.setpoint_c {
            self.step_setpoint = setpoint;
        }
        if let Some(deadband) = control.deadband_k {
            if self.step_deadband.is_some() {
                self.step_deadband = Some(deadband);
            } else {
                self.temp_deadband = deadband;
            }
        }
        if let Some(fraction) = control.max_capacity_fraction {
            if !ideal {
                return Err(needs_ideal("Max Capacity Fraction"));
            }
            self.ext_capacity_frac = fraction;
        }
        if let Some(capacity) = control.capacity_w {
            if !ideal {
                return Err(needs_ideal("Capacity"));
            }
            self.ext_capacity = Some(capacity);
        }
        if let Some(fraction) = control.load_fraction {
            if fraction == 0.0 {
                self.ext_capacity = Some(0.0);
            } else if fraction != 1.0 {
                return Err(self.model_error("can't handle non-integer load fractions"));
            }
        }
        self.update_internal_control(envelope)
    }

    fn update_internal_control(
        &mut self,
        envelope: &mut Envelope,
    ) -> Result<Option<usize>, DwellingError> {
        if self.backup.is_none() {
            return self.base_internal_control(envelope);
        }
        let (mut hp_on, er_on);
        if self.use_ideal_capacity {
            self.update_setpoint(envelope);
            let hp_capacity = self.heat_pump_capacity(envelope)?;
            hp_on = hp_capacity > 0.0;
            er_on = self.er_capacity(hp_capacity) > 0.0;
        } else {
            let hp_mode = self.base_internal_control(envelope)?;
            hp_on = match hp_mode {
                Some(mode) => mode == ON,
                None => self.mode_is("HP"),
            };
            er_on = match self.run_er_thermostat_control(envelope) {
                Some(on) => on,
                None => self.mode_is("ER"),
            };
        }
        // The heat pump stays off when it is very cold outdoors.
        let lockout = self
            .backup
            .as_ref()
            .and_then(|backup| backup.hp_lockout_temp);
        if lockout.is_some_and(|lockout| self.t_ext() < lockout) {
            hp_on = false;
        }
        Ok(Some(match (er_on, hp_on) {
            (true, true) => HP_AND_ER_ON,
            (true, false) => ER_ON,
            (false, true) => HP_ON,
            (false, false) => HP_OFF,
        }))
    }

    /// `HVAC.update_internal_control`, with `On` and `Off` as 0 and 1.
    fn base_internal_control(
        &mut self,
        envelope: &mut Envelope,
    ) -> Result<Option<usize>, DwellingError> {
        self.update_setpoint(envelope);
        if self.use_ideal_capacity {
            // Only to find the mode and the speed; the capacity is computed
            // again with the power.
            self.capacity = self.update_capacity(envelope)?;
            Ok(Some(if self.capacity > 0.0 { ON } else { OFF }))
        } else {
            self.run_thermostat_control(envelope)
        }
    }

    fn update_setpoint(&mut self, envelope: &mut Envelope) {
        if let Some(deadband) = self.step_deadband {
            self.temp_deadband = deadband;
        }
        self.temp_setpoint = self.step_setpoint;
        if self.is_heater {
            envelope.set_heating_setpoint(self.temp_setpoint, self.temp_deadband);
        } else {
            envelope.set_cooling_setpoint(self.temp_setpoint, self.temp_deadband);
        }
    }

    /// `HVAC.run_thermostat_control`: on below the band, off above it (for a
    /// heater), no change inside. Sets the speed where it decides.
    fn base_thermostat(&mut self, envelope: &Envelope, setpoint: f64) -> Option<usize> {
        let turn_on = setpoint - self.hvac_mult * self.temp_deadband * (1.0 - self.deadband_offset);
        let turn_off = setpoint + self.hvac_mult * self.temp_deadband * self.deadband_offset;
        let t_zone = envelope.indoor_temperature_c();
        if self.hvac_mult * (t_zone - turn_on) < 0.0 {
            self.speed = Speed::Index(self.n_speeds);
            Some(ON)
        } else if self.hvac_mult * (t_zone - turn_off) > 0.0 {
            self.speed = Speed::Index(0);
            Some(OFF)
        } else {
            None
        }
    }

    fn run_thermostat_control(
        &mut self,
        envelope: &Envelope,
    ) -> Result<Option<usize>, DwellingError> {
        if self.dynamic.is_none() || self.n_speeds == 1 {
            return Ok(self.base_thermostat(envelope, self.temp_setpoint));
        }
        if self.n_speeds != 2 {
            return Err(self.model_error(format!(
                "incompatible number of speeds for a thermostat: {}",
                self.n_speeds
            )));
        }
        self.run_two_speed_control(envelope)
    }

    fn highest_enabled_speed(&self) -> Result<usize, DwellingError> {
        let disabled = &self
            .dynamic
            .as_ref()
            .expect("a dynamic device")
            .disable_speeds;
        disabled
            .iter()
            .rposition(|disabled| !disabled)
            .map(|index| index + 1)
            .ok_or_else(|| self.model_error("every speed is disabled"))
    }

    fn run_two_speed_control(
        &mut self,
        envelope: &Envelope,
    ) -> Result<Option<usize>, DwellingError> {
        let mode = self.base_thermostat(envelope, self.temp_setpoint);
        let Speed::Index(prev_speed) = self.speed else {
            return Err(self.model_error("a thermostat needs a whole speed"));
        };
        if prev_speed == 0 {
            self.dynamic
                .as_mut()
                .expect("a dynamic device")
                .time_in_speed_s = 0.0;
            return Ok(mode);
        }
        let is_off = self.core.mode_name() == "Off";
        let t_zone = envelope.indoor_temperature_c();
        let control = self.dynamic.as_ref().expect("a dynamic device").control;
        let mut speed = match control {
            TwoSpeedControl::Time => {
                if is_off {
                    1
                } else if self.hvac_mult * (t_zone - self.temp_indoor_prev) < 0.0 {
                    2
                } else {
                    prev_speed
                }
            }
            TwoSpeedControl::Setpoint => {
                let high = self.base_thermostat(
                    envelope,
                    self.temp_setpoint - self.hvac_mult * self.deadband_offset,
                );
                match high {
                    Some(ON) => 2,
                    Some(_) => 1,
                    // The second thermostat may have set the speed.
                    None => match self.speed {
                        Speed::Index(speed) => speed,
                        Speed::Fraction(_) => prev_speed,
                    },
                }
            }
            TwoSpeedControl::Time2 => {
                if is_off {
                    1
                } else {
                    2
                }
            }
        };
        let highest = self.highest_enabled_speed()?;
        let step_s = self.step_s;
        let dynamic = self.dynamic.as_mut().expect("a dynamic device");
        if dynamic.time_in_speed_s < dynamic.min_time_in_speed_s[prev_speed - 1] {
            speed = prev_speed;
        }
        if speed == 0 {
            return Err(self.model_error("the second thermostat switched a running device off"));
        }
        if dynamic.disable_speeds[speed - 1] {
            speed = highest;
        }
        if speed != prev_speed || is_off {
            dynamic.time_in_speed_s = step_s;
        } else {
            dynamic.time_in_speed_s += step_s;
        }
        self.speed = Speed::Index(speed);
        Ok(mode)
    }

    /// `ASHPHeater.run_er_thermostat_control`: whether the backup element
    /// switches on (true), off (false) or stays as it is (none).
    fn run_er_thermostat_control(&mut self, envelope: &Envelope) -> Option<bool> {
        let t_indoor = envelope.indoor_temperature_c();
        let t_ext = self.t_ext();
        let (setpoint, deadband, step_s, t_prev) = (
            self.temp_setpoint,
            self.temp_deadband,
            self.step_s,
            self.temp_indoor_prev,
        );
        let hvac_mult = self.hvac_mult;
        let backup = self.backup.as_mut().expect("a backup element");
        if t_ext >= backup.er_lockout_temp {
            backup.lockout_time_s = 0.0;
            backup.prev_setpoint = setpoint;
            return Some(false);
        }
        if setpoint > backup.prev_setpoint {
            // The heat was turned up: the element waits.
            if backup.lockout_time_s < backup.hard_lockout_s
                || (backup.lockout_time_s < backup.soft_lockout_s && t_indoor >= t_prev)
            {
                backup.lockout_time_s += step_s;
                return Some(false);
            }
            backup.lockout_time_s = 0.0;
        } else if setpoint < backup.prev_setpoint {
            backup.prev_setpoint = setpoint;
            backup.lockout_time_s = 0.0;
            return Some(false);
        }
        let turn_on = setpoint - backup.setpoint_offset;
        let turn_off = turn_on + deadband;
        if hvac_mult * (t_indoor - turn_on) < 0.0 {
            backup.prev_setpoint = setpoint;
            backup.lockout_time_s = 0.0;
            return Some(true);
        }
        if hvac_mult * (t_indoor - turn_off) > 0.0 {
            backup.lockout_time_s = 0.0;
            backup.prev_setpoint = setpoint;
            return Some(false);
        }
        None
    }

    /// `HVAC.solve_ideal_capacity`: the capacity that brings the living
    /// space to the setpoint at the end of the step, with the shares of the
    /// heat that go to other zones, and with the fan's heat and the SHR of
    /// the step before.
    fn solve_ideal_capacity(&self, envelope: &Envelope) -> f64 {
        let h_desired = envelope.solve_for_zone_heat(&self.zone_fractions, self.temp_setpoint);
        if self.is_heater {
            h_desired / (self.shr + self.eir * self.fan_power_ratio)
        } else {
            -h_desired / (self.shr - self.eir * self.fan_power_ratio)
        }
    }

    /// `HVAC.update_capacity`.
    fn base_capacity(&mut self, envelope: &Envelope) -> f64 {
        if !self.use_ideal_capacity {
            return match self.speed {
                Speed::Index(speed) => self.capacity_list[speed],
                Speed::Fraction(_) => f64::NAN,
            };
        }
        self.capacity_ideal = self.solve_ideal_capacity(envelope);
        let mut capacity = self.ext_capacity.unwrap_or(self.capacity_ideal);
        if capacity < self.capacity_min {
            // Under the minimum, or negative: off.
            capacity = 0.0;
        } else if capacity > self.capacity_max * self.ext_capacity_frac {
            capacity = self.capacity_max * self.ext_capacity_frac;
        }
        self.speed = Speed::Fraction(capacity / self.capacity_max);
        capacity
    }

    /// `DynamicHVAC.calculate_biquadratic_param` for capacity (`cap`) or
    /// efficiency at one speed.
    fn biquadratic(&self, cap: bool, speed: usize, part_load_ratio: f64) -> f64 {
        let rated = if cap {
            self.capacity_list[speed]
        } else {
            self.eir_list[speed]
        };
        let Some(curves) = self.dynamic.as_ref().and_then(|d| d.biquadratics.as_ref()) else {
            return rated;
        };
        if speed == 0 {
            return rated;
        }
        let p = &curves[speed - 1];
        // The coil's wet bulb for cooling, its dry bulb for heating.
        let t_in = if self.is_heater {
            self.coil_input_db
        } else {
            self.coil_input_wb
        };
        let t_in = t_in.max(p.min_twb).min(p.max_twb);
        let t_ext = self.t_ext().max(p.min_tdb).min(p.max_tdb);
        let flow_fraction = 1.0_f64.max(p.min_ff).min(p.max_ff);
        let (by_t, by_ff, by_plr) = if cap {
            (&p.cap_t, &p.cap_ff, [1.0, 0.0, 0.0])
        } else {
            (&p.eir_t, &p.eir_ff, p.eir_plr)
        };
        let t_ratio = dot(
            &[
                1.0,
                t_in,
                t_in.powf(2.0),
                t_ext,
                t_ext.powf(2.0),
                t_in * t_ext,
            ],
            by_t,
        );
        let ff_ratio = dot(&[1.0, flow_fraction, flow_fraction.powf(2.0)], by_ff);
        let plf = dot(&[1.0, part_load_ratio, part_load_ratio.powf(2.0)], &by_plr);
        let plf = plf.max(p.min_plf).min(p.max_plf);
        rated * t_ratio * ff_ratio / plf
    }

    /// `DynamicHVAC.calc_startup_capacity_degredation`. OCHRE looks for
    /// "HP" in the mode's name, which only a heat pump with a backup
    /// element has; any other device runs at full capacity from the start.
    fn startup_capacity_multiplier(&mut self) -> f64 {
        let step_us = self.step_s * 1e6;
        let hp_now = self.mode_is("HP");
        let hp_before = self.core_mode_name(self.mode_prev).contains("HP");
        let dynamic = self.dynamic.as_mut().expect("a dynamic device");
        if dynamic.c_d == 0.0 || !hp_now {
            return 1.0;
        }
        // Minutes to full capacity, to the microsecond as a time delta.
        let full_us = ((20.0 * dynamic.c_d + 0.4) * 60.0 * 1e6).round_ties_even();
        if !hp_before {
            dynamic.time_from_start_us = (0.5 * step_us).round_ties_even();
        }
        if dynamic.time_from_start_us > full_us {
            return 1.0;
        }
        let exp_term = -3.79936 * (dynamic.time_from_start_us / full_us);
        let multiplier = (-1.025 * exp_term.exp() + 1.025).clamp(0.0, 1.0);
        dynamic.time_from_start_us += step_us;
        multiplier
    }

    fn core_mode_name(&self, mode: usize) -> &'static str {
        if self.backup.is_some() {
            HEAT_PUMP_MODES[mode]
        } else {
            ON_OFF[mode]
        }
    }

    /// `DynamicHVAC.update_capacity`.
    fn dynamic_capacity(&mut self, envelope: &Envelope) -> Result<f64, DwellingError> {
        let max_speed = self.highest_enabled_speed()?;
        self.capacity_max = self.biquadratic(true, max_speed, 1.0);
        if !self.use_ideal_capacity {
            let Speed::Index(speed) = self.speed else {
                return Err(self.model_error("a thermostat needs a whole speed"));
            };
            let capacity = self.biquadratic(true, speed, 1.0);
            let multiplier = self.startup_capacity_multiplier();
            self.dynamic
                .as_mut()
                .expect("a dynamic device")
                .startup_cap_mult = multiplier;
            return Ok(capacity * multiplier);
        }
        // The capacity of every speed, in a vector kept between steps.
        let mut capacities = std::mem::take(&mut self.capacities);
        capacities.clear();
        capacities.extend((0..=self.n_speeds).map(|speed| self.biquadratic(true, speed, 1.0)));
        if capacities.windows(2).any(|pair| pair[1] <= pair[0]) {
            return Err(self.model_error("capacity does not rise with the speed"));
        }
        let capacity = self.base_capacity(envelope);
        let speed = if capacity <= capacities[1] {
            // Under the lowest speed's capacity: that speed at part load.
            Speed::Fraction(capacity / capacities[1])
        } else if capacity >= capacities[self.n_speeds] {
            Speed::Index(self.n_speeds)
        } else {
            let high = capacities.partition_point(|c| *c < capacity);
            let low = high - 1;
            #[allow(clippy::cast_precision_loss)]
            Speed::Fraction(
                low as f64 + (capacity - capacities[low]) / (capacities[high] - capacities[low]),
            )
        };
        self.speed = speed;
        self.capacities = capacities;
        Ok(capacity)
    }

    /// `HeatPumpHeater.update_capacity`: the dynamic capacity, less what
    /// defrosting takes when it is cold outdoors.
    fn heat_pump_capacity(&mut self, envelope: &Envelope) -> Result<f64, DwellingError> {
        let mut capacity = self.dynamic_capacity(envelope)?;
        let t_ext = self.t_ext();
        let omega_ext = self
            .ambient_humidity_ratio
            .as_ref()
            .map_or(f64::NAN, |w| w[self.row]);
        let pressure = match envelope
            .zone(ZoneName::Indoor)
            .and_then(|zone| zone.humidity.as_ref())
        {
            Some(humidity) => humidity.pressure_pa(),
            None => {
                self.ambient_pressure
                    .as_ref()
                    .map_or(f64::NAN, |p| p[self.row])
                    * 1000.0
            }
        };
        // On demand, reverse cycle defrost of the EnergyPlus reference.
        self.defrost = t_ext < 4.4445;
        if self.defrost {
            let t_coil_out = 0.82 * t_ext - 8.589;
            let omega_sat_coil =
                psychro::hum_ratio_from_t_wet_bulb(t_coil_out, t_coil_out, pressure)?;
            let delta_omega = (omega_ext - omega_sat_coil).max(0.000_001);
            let time_frac = 1.0 / (1.0 + (0.01446 / delta_omega));
            let capacity_mult = 0.875 * (1.0 - time_frac);
            self.defrost_power_mult = 0.954 / 0.875;
            let q_defrost = 0.01 * time_frac * (7.222 - t_ext) * (self.capacity_max / 1.01667);
            self.capacity_max = self.capacity_max * capacity_mult - q_defrost;
            capacity = if self.use_ideal_capacity {
                capacity.min(self.capacity_max * self.ext_capacity_frac)
            } else {
                capacity * capacity_mult - q_defrost
            };
            self.power_defrost = 0.1528 * (capacity / 1.01667) * time_frac;
        } else {
            self.defrost_power_mult = 0.0;
            self.power_defrost = 0.0;
        }
        Ok(capacity)
    }

    /// `ASHPHeater.update_er_capacity`.
    fn er_capacity(&self, hp_capacity: f64) -> f64 {
        let backup = self.backup.as_ref().expect("a backup element");
        if !self.use_ideal_capacity {
            return backup.capacity_rated;
        }
        backup.ext_capacity.unwrap_or_else(|| {
            (self.capacity_ideal - hp_capacity)
                .max(0.0)
                .min(backup.capacity_rated * backup.ext_capacity_frac)
        })
    }

    /// `update_capacity` of the device's class.
    fn update_capacity(&mut self, envelope: &Envelope) -> Result<f64, DwellingError> {
        if self.backup.is_some() {
            let mut hp_capacity = self.heat_pump_capacity(envelope)?;
            if !self.mode_is("HP") {
                hp_capacity = 0.0;
            }
            let er_capacity = if self.mode_is("ER") {
                self.er_capacity(hp_capacity)
            } else {
                0.0
            };
            self.backup.as_mut().expect("a backup element").capacity = er_capacity;
            Ok(hp_capacity + er_capacity)
        } else if self.kind.is_heat_pump_heater() {
            self.heat_pump_capacity(envelope)
        } else if self.dynamic.is_some() {
            self.dynamic_capacity(envelope)
        } else {
            Ok(self.base_capacity(envelope))
        }
    }

    /// `HVAC.update_shr`: the sensible heat ratio of a cooler at the air
    /// that reaches its coil.
    fn update_shr(&mut self, envelope: &Envelope) -> Result<f64, DwellingError> {
        self.coil_input_db = envelope.indoor_temperature_c();
        if self.is_heater {
            return Ok(1.0);
        }
        let humidity = envelope
            .zone(ZoneName::Indoor)
            .and_then(|zone| zone.humidity.as_ref());
        let (w_in, pressure) = match humidity {
            Some(humidity) => (humidity.humidity_ratio(), humidity.pressure_pa()),
            None => (
                self.ambient_humidity_ratio
                    .as_ref()
                    .map_or(f64::NAN, |w| w[self.row]),
                self.ambient_pressure
                    .as_ref()
                    .map_or(f64::NAN, |p| p[self.row])
                    * 1000.0,
            ),
        };
        if w_in == 0.0 {
            return Ok(1.0);
        }
        if self.fan_power_max != 0.0 {
            // The fan warms the air before the coil.
            self.coil_input_db += self.fan_power_per_flow_rate / 1000.0 / RHO_AIR / CP_AIR;
            self.coil_input_wb =
                psychro::t_wet_bulb_from_hum_ratio(self.coil_input_db, w_in, pressure)?;
        } else if let Some(humidity) = humidity {
            self.coil_input_wb = humidity.wet_bulb_c()?;
        } else {
            self.coil_input_wb =
                psychro::t_wet_bulb_from_hum_ratio(self.coil_input_db, w_in, pressure)?;
        }
        let ao = self.ao_list.as_ref().expect("a cooler has coil factors");
        let at = |speed: usize| {
            coil::sensible_heat_ratio(
                self.coil_input_db,
                w_in,
                pressure / 1000.0,
                self.capacity_list[speed] / 1000.0,
                self.flow_rate_list[speed],
                ao[speed],
            )
        };
        let speed = self.speed.value();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let low = speed.floor() as usize;
        let shr_low = at(low)?;
        let frac_high = speed % 1.0;
        if frac_high == 0.0 {
            return Ok(shr_low);
        }
        // Between two speeds: weighted by the fraction.
        Ok((1.0 - frac_high) * shr_low + frac_high * at(low + 1)?)
    }

    /// `update_fan_power` of the device's class.
    fn update_fan_power(&mut self, capacity: f64) -> f64 {
        let fan_power = if self.use_ideal_capacity {
            capacity * self.eir * self.fan_power_ratio
        } else {
            match self.speed {
                Speed::Index(speed) => self.fan_power_list[speed],
                Speed::Fraction(_) => f64::NAN,
            }
        };
        if self.backup.is_none() || !self.use_ideal_capacity || !self.mode_is("ER") {
            return fan_power;
        }
        // With the element on the fan runs at a fixed power; what it gives
        // less than assumed, the element makes up.
        let fixed = if self.mode_is("HP") {
            self.fan_power_max
        } else {
            self.fan_power_max / 2.0
        };
        let lost = (fan_power - fixed) / self.shr;
        self.backup.as_mut().expect("a backup element").capacity += lost;
        self.capacity += lost;
        fixed
    }

    /// `DynamicHVAC.update_eir`.
    fn dynamic_eir(&mut self) -> Result<f64, DwellingError> {
        let max_speed = self.highest_enabled_speed()?;
        self.eir_max = self.biquadratic(false, max_speed, 1.0);
        let startup = 1.0
            / self
                .dynamic
                .as_ref()
                .expect("a dynamic device")
                .startup_cap_mult;
        Ok(match self.speed {
            Speed::Index(speed) => self.biquadratic(false, speed, 1.0) * startup,
            // Under the lowest speed: that speed at part load.
            Speed::Fraction(speed) if speed < 1.0 => self.biquadratic(false, 1, speed) * startup,
            Speed::Fraction(speed) => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let low = speed.floor() as usize;
                let frac_high = speed % 1.0;
                let eir_low = self.biquadratic(false, low, 1.0);
                let eir = if frac_high == 0.0 {
                    eir_low
                } else {
                    eir_low * (1.0 - frac_high) + self.biquadratic(false, low + 1, 1.0) * frac_high
                };
                eir * startup
            }
        })
    }

    /// `HeatPumpHeater.update_eir`: with the power of defrosting.
    fn heat_pump_eir(&mut self) -> Result<f64, DwellingError> {
        let eir = self.dynamic_eir()?;
        Ok(if self.defrost && self.capacity > 0.0 {
            (eir * self.capacity * self.defrost_power_mult + self.power_defrost) / self.capacity
        } else {
            eir
        })
    }

    /// `update_eir` of the device's class.
    fn update_eir(&mut self, envelope: &Envelope) -> Result<f64, DwellingError> {
        if let Some(backup) = &self.backup {
            let (er_capacity, er_eir) = (backup.capacity, backup.eir_rated);
            return match self.core.mode {
                HP_AND_ER_ON => {
                    let hp_eir = self.heat_pump_eir()?;
                    let hp_capacity = self.capacity - er_capacity;
                    Ok((hp_capacity * hp_eir + er_capacity * er_eir) / self.capacity)
                }
                ER_ON => Ok(er_eir),
                _ => self.heat_pump_eir(),
            };
        }
        if self.kind.is_heat_pump_heater() {
            return self.heat_pump_eir();
        }
        if self.dynamic.is_some() {
            return self.dynamic_eir();
        }
        let Some((condensing, t_out)) = self.boiler else {
            return Ok(self.eir_list[self.n_speeds]);
        };
        // A gas boiler's efficiency follows its part load ratio and the
        // water temperatures.
        let plr = self.speed.value();
        let t_in = envelope.indoor_temperature_c();
        let curve = if condensing {
            dot(
                &[1.0, plr, plr.powf(2.0), t_in, t_in.powf(2.0), plr * t_in],
                &[
                    1.058343061,
                    -0.052650153,
                    -0.0087272,
                    -0.001742217,
                    0.00000333715,
                    0.000513723,
                ],
            )
        } else {
            dot(
                &[
                    1.0,
                    plr,
                    plr.powf(2.0),
                    t_out,
                    t_out.powf(2.0),
                    plr * t_out,
                    cube(plr),
                    cube(t_out),
                    plr.powf(2.0) * t_out,
                    plr * t_out.powf(2.0),
                ],
                &[
                    1.111720116,
                    0.078614078,
                    -0.400425756,
                    0.0,
                    -0.000156783,
                    0.009384599,
                    0.234257955,
                    0.00000132927,
                    -0.004446701,
                    -0.0000122498,
                ],
            )
        };
        Ok(self.eir_max / curve)
    }

    /// `calculate_power_and_heat` of the device's class.
    fn calculate_power_and_heat(&mut self, envelope: &Envelope) -> Result<(), DwellingError> {
        let on = self.mode_is("On");
        if !on {
            if let Some(backup) = &mut self.backup {
                backup.capacity = 0.0;
            }
        }
        if on {
            self.shr = self.update_shr(envelope)?;
            self.capacity = self.update_capacity(envelope)?;
            self.fan_power = self.update_fan_power(self.capacity);
            self.eir = self.update_eir(envelope)?;
        } else {
            self.capacity = 0.0;
            self.fan_power = 0.0;
            self.shr = self.update_shr(envelope)?;
            self.eir = self.update_eir(envelope)?;
        }
        // Positive heats, negative cools.
        let heat_gain = self.hvac_mult * self.capacity;
        self.delivered_heat = heat_gain * self.shr + self.fan_power;
        self.sensible_gain = self.delivered_heat;
        self.latent_gain = heat_gain * (1.0 - self.shr);

        let power_kw = heat_gain.abs() / 1000.0 * self.eir;
        if self.kind.is_gas() {
            self.core.gas_therms_per_hour = power_kw * KWH_TO_THERMS;
            self.core.electric_kw = self.fan_power / 1000.0;
        } else {
            self.core.electric_kw = power_kw + self.fan_power / 1000.0;
        }
        // The gains to the envelope stay whole; power and what is reported
        // as delivered are for the conditioned share of the space.
        self.delivered_heat *= self.space_fraction;
        self.core.electric_kw *= self.space_fraction;
        self.fan_power *= self.space_fraction;
        self.core.gas_therms_per_hour *= self.space_fraction;
        self.core.reactive_kvar = 0.0;

        if let Some((crankcase_kw, crankcase_temp)) = self.kind.crankcase() {
            if self.core.mode_name() == "Off" && self.t_ext() < crankcase_temp {
                self.core.electric_kw += crankcase_kw * self.space_fraction;
            }
        }
        if self.kind == HvacKind::MshpHeater {
            // A pan heater of 150 W runs below freezing.
            self.pan_heater_on = self.t_ext() < 0.0;
            if self.pan_heater_on {
                self.core.electric_kw += 0.150 * self.space_fraction;
            }
        }
        Ok(())
    }
}

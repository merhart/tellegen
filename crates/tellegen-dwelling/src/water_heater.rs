//! Water heaters with a tank: heated by two resistance elements, by a heat
//! pump with the elements as backup, or by a gas burner; and water heaters
//! without one.
//!
//! Translated from `WaterHeater`, `ElectricResistanceWaterHeater`,
//! `HeatPumpWaterHeater`, `GasWaterHeater`, `TanklessWaterHeater` and
//! `GasTanklessWaterHeater` of OCHRE 0.9.2 (`ochre/Equipment/WaterHeater.py`,
//! BSD-3-Clause, `licenses/OCHRE-LICENSE`). Duty cycle control from outside
//! (`run_duty_cycle_control`) is not translated; setpoint, deadband, maximum
//! power and load fraction are.

use crate::equipment::{Control, Core, EndUse, EquipmentResult, EquivalentBattery, ON_OFF};
use crate::error::DwellingError;
use crate::model::water::{
    StratifiedWaterModel, TankLoss, WaterInputs, WaterTank, DEFAULT_DEADBAND_K,
    DEFAULT_TEMPERED_DRAW_C,
};
use crate::request::{
    ElectricResistanceWaterHeaterSpec, GasWaterHeaterSpec, HeatPumpWaterHeaterSpec, ModelOptions,
    TanklessWaterHeaterSpec, TimeGrid, WaterTankSpec, ZipChoice,
};
use crate::schedule::{Column, ScheduleTable};
use crate::zip::{ZipData, ZipModel};

const JOULES_PER_KWH: f64 = 3.6e6;

/// OCHRE's default deadband of a resistance water heater in K. The tank
/// model's default, which sets the initial temperature, is
/// [`DEFAULT_DEADBAND_K`].
pub const DEFAULT_WATER_HEATER_DEADBAND_K: f64 = 5.56;
/// OCHRE's default deadband of a heat pump water heater in K.
pub const DEFAULT_HEAT_PUMP_DEADBAND_K: f64 = 8.17;
/// OCHRE's default maximum tank temperature: 140 degrees F in degrees C, to
/// the digit OCHRE's unit conversion returns.
pub const DEFAULT_MAX_TANK_TEMPERATURE_C: f64 = 60.00000000000006;
/// OCHRE's default element capacity in W.
pub const DEFAULT_CAPACITY_W: f64 = 4500.0;

/// The modes of a resistance water heater, in OCHRE's order.
const RESISTANCE_MODES: &[&str] = &["Upper On", "Lower On", "Off"];
/// The modes of a heat pump water heater, in OCHRE's order.
const HEAT_PUMP_MODES: &[&str] = &["Heat Pump On", "Lower On", "Upper On", "Off"];

/// Where each mode sits in a heater's list of modes.
#[derive(Clone, Copy, Debug)]
struct Modes {
    heat_pump: Option<usize>,
    upper: usize,
    lower: usize,
    off: usize,
}

const RESISTANCE: Modes = Modes {
    heat_pump: None,
    upper: 0,
    lower: 1,
    off: 2,
};
/// A gas heater is on or off; its burner counts as the lower element and
/// it has no upper one.
const GAS: Modes = Modes {
    heat_pump: None,
    upper: usize::MAX,
    lower: 0,
    off: 1,
};
const HEAT_PUMP: Modes = Modes {
    heat_pump: Some(0),
    upper: 2,
    lower: 1,
    off: 3,
};

/// At and above this time step, in seconds, OCHRE runs a water heater at
/// ideal capacity unless told otherwise.
const IDEAL_CAPACITY_STEP_S: u32 = 300;
/// At and above this time step, in seconds, an OCHRE dwelling refuses a
/// water heater that is not at ideal capacity.
const MAX_THERMOSTAT_STEP_S: u32 = 900;
/// Outside these surrounding temperatures, in degrees C, a heat pump water
/// heater runs on its elements alone.
const HEAT_PUMP_AMBIENT_C: (f64, f64) = (7.222, 43.333);
/// The heat pump's capacity relative to nominal, as a polynomial in the wet
/// bulb temperature `w` around it and the water temperature `t` at its
/// condenser: `[1, w, w^2, t, t^2, t w]`.
const CAPACITY_COEFFICIENTS: [f64; 6] = [0.563, 0.0437, 0.000039, 0.0055, -0.000148, -0.000145];
/// Its coefficient of performance relative to nominal, likewise.
const COP_COEFFICIENTS: [f64; 6] = [1.1332, 0.063, -0.0000979, -0.00972, -0.0000214, -0.000686];
/// Share of the heat pump's heat each node of a twelve-node tank takes, in
/// 110ths, from the top.
const HEAT_PUMP_NODES_12: [f64; 12] = [
    0.0, 0.0, 0.0, 0.0, 0.0, 5.0, 10.0, 15.0, 20.0, 25.0, 30.0, 5.0,
];

/// OCHRE's `kwh_to_therms`, to the digit its unit conversion returns.
const KWH_TO_THERMS: f64 = 0.034121411564883755;

/// What a gas water heater keeps beyond the base class.
#[derive(Clone, Copy, Debug)]
struct Gas {
    /// Share of the tank's heat loss that warms the surroundings; the rest
    /// leaves through the flue.
    skin_loss_frac: f64,
    /// Whether the heater needs electricity to run.
    is_electric: bool,
}

/// What a tankless water heater keeps beyond the base class.
#[derive(Clone, Copy, Debug)]
struct Tankless {
    /// The heat in W the step's draw takes from water at the setpoint.
    heat_from_draw_w: f64,
    /// Constant electric power of a gas-fired heater, in kW; none for an
    /// electric one.
    gas_parasitic_kw: Option<f64>,
}

/// The heat pump of a heat pump water heater.
#[derive(Clone, Debug)]
struct HeatPump {
    /// Never use the resistance elements.
    hp_only_mode: bool,
    /// The surroundings are too cold or too hot for the heat pump.
    er_only_mode: bool,
    cop_nominal: f64,
    cop: f64,
    capacity_nominal_w: f64,
    capacity_w: f64,
    parasitic_w: f64,
    fan_w: f64,
    shr_nominal: f64,
    /// Share of the heater's heat exchange with its surroundings that does
    /// not reach the zone.
    lost_heat_fraction: f64,
    /// Share of the sensible gain that goes to the interior walls.
    wall_heat_fraction: f64,
    /// Share of the heat pump's heat each tank node takes, from the top; the
    /// same weights give the water temperature at the condenser.
    nodes: Vec<f64>,
    latent_gain_w: f64,
}

/// An electric water heater: resistance elements, or a heat pump with the
/// elements as backup.
#[derive(Clone, Debug)]
pub struct WaterHeater {
    core: Core,
    modes: Modes,
    tank: StratifiedWaterModel,
    step_s: f64,
    use_ideal_capacity: bool,
    /// Tank node the upper element heats, and whose temperature its
    /// thermostat reads.
    upper: usize,
    /// Tank node the lower element heats.
    lower: usize,
    efficiency: f64,
    capacity_rated_w: f64,
    delivered_heat_w: f64,
    sensible_gain_w: f64,
    /// The sensible gain before the tank's losses were added: what OCHRE
    /// gives the zone.
    zone_sensible_gain_w: f64,
    setpoint_c: f64,
    max_temperature_c: f64,
    setpoint_ramp_rate: Option<f64>,
    deadband_k: f64,
    max_power_kw: Option<f64>,
    /// OCHRE's `duty_cycle_by_mode`, by mode.
    duty_cycle: Vec<f64>,
    /// The order of that dictionary's keys, which decides the mode at ideal
    /// capacity: the first mode with a share above zero.
    duty_order: Vec<usize>,
    heat_pump: Option<HeatPump>,
    gas: Option<Gas>,
    tankless: Option<Tankless>,
    /// The heat into each tank node in the step, and the tank's
    /// temperatures after a trial step without and with heat: kept between
    /// steps to save their allocation.
    heats: Vec<f64>,
    off_temperatures: Vec<f64>,
    trial_temperatures: Vec<f64>,
    schedule: Columns,
    /// The step's schedule values, which an external signal may replace.
    scheduled_setpoint: Option<f64>,
    scheduled_deadband: Option<f64>,
    scheduled_max_power: Option<f64>,
    /// The temperature around the heater in the step in progress.
    zone_temperature_c: f64,
    /// The wet bulb temperature around it, for a heat pump.
    wet_bulb_c: f64,
    next_row: usize,
    steps: usize,
    warnings: Vec<String>,
}

/// An electric resistance water heater: a [`WaterHeater`] built from an
/// [`ElectricResistanceWaterHeaterSpec`].
pub type ElectricResistanceWaterHeater = WaterHeater;

/// The schedule columns a water heater and its tank read.
#[derive(Clone, Debug)]
struct Columns {
    water_heating: Option<Column>,
    clothes_washer: Option<Column>,
    dishwasher: Option<Column>,
    mains_temperature: Column,
    zone_temperature: Option<Column>,
    wet_bulb_temperature: Option<Column>,
    setpoint: Option<Column>,
    deadband: Option<Column>,
    max_power: Option<Column>,
}

impl Columns {
    fn new(schedule: &ScheduleTable, steps: usize, name: &str) -> Result<Self, DwellingError> {
        let column = |key: &str| schedule.for_steps(key, steps);
        Ok(Self {
            water_heating: column("Water Heating (L/min)")?,
            clothes_washer: column("Clothes Washer (L/min)")?,
            dishwasher: column("Dishwasher (L/min)")?,
            mains_temperature: column("Mains Temperature (C)")?.ok_or_else(|| {
                DwellingError::Schedule(format!("no column `Mains Temperature (C)` for `{name}`"))
            })?,
            zone_temperature: column("Zone Temperature (C)")?,
            wet_bulb_temperature: column("Zone Wet Bulb Temperature (C)")?,
            setpoint: column("Water Heating Setpoint (C)")?,
            deadband: column("Water Heating Deadband (C)")?,
            max_power: column("Water Heating Max Power (kW)")?,
        })
    }
}

fn at(column: Option<&Column>, row: usize) -> Option<f64> {
    column.map(|values| values[row])
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The tank a heater sits on. `default_nodes` is OCHRE's `water_nodes` for
/// the kind of heater.
fn tank(
    spec: &WaterTankSpec,
    default_nodes: usize,
    setpoint_c: f64,
    deadband_k: Option<f64>,
) -> Result<WaterTank, DwellingError> {
    let loss = match (spec.heat_transfer_coefficient_w_per_m2_k, spec.ua_w_per_k) {
        (Some(u), _) => TankLoss::Coefficient(u),
        (None, Some(ua)) => TankLoss::Ua(ua),
        (None, None) => {
            return Err(DwellingError::InvalidRequest(
                "a water tank needs `ua_w_per_k` or `heat_transfer_coefficient_w_per_m2_k`"
                    .to_owned(),
            ))
        }
    };
    let volume_fractions = match spec.nodes.unwrap_or(default_nodes) {
        0 => {
            return Err(DwellingError::InvalidRequest(
                "a water tank needs at least one node".to_owned(),
            ))
        }
        2 => WaterTank::two_nodes(),
        n => WaterTank::equal_nodes(n),
    };
    Ok(WaterTank {
        volume_l: spec.volume_l,
        height_m: spec.height_m,
        loss,
        volume_fractions,
        // The tank starts a tenth of the deadband below the setpoint, with
        // the tank model's own default deadband when none is given.
        initial_temperature_c: spec.initial_temperature_c.unwrap_or_else(|| {
            WaterTank::initial_temperature_below(
                setpoint_c,
                deadband_k.unwrap_or(DEFAULT_DEADBAND_K),
            )
        }),
        tempered_draw_temperature_c: spec
            .mixed_delivery_temperature_c
            .unwrap_or(DEFAULT_TEMPERED_DRAW_C),
    })
}

pub(crate) fn zip_data(choice: ZipChoice, name: &str) -> Option<ZipData> {
    match choice {
        ZipChoice::Table => ZipModel::for_equipment(name),
        ZipChoice::None => None,
        ZipChoice::Custom(model) => Some(model),
    }
    .map(ZipData::from)
}

impl WaterHeater {
    /// An electric resistance water heater.
    pub fn new(
        spec: &ElectricResistanceWaterHeaterSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        Self::build(spec, 2, time, schedule, options, None, None)
    }

    /// A gas water heater with a tank: OCHRE's `GasWaterHeater`.
    pub fn new_gas(
        spec: &GasWaterHeaterSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let (skin_loss_frac, is_electric) = if spec.energy_factor < 0.7 {
            (0.64, false)
        } else if spec.energy_factor < 0.8 {
            (0.91, true)
        } else {
            (0.96, true)
        };
        let gas = Gas {
            skin_loss_frac,
            is_electric,
        };
        Self::build(
            &spec.as_resistance(),
            2,
            time,
            schedule,
            options,
            Some(gas),
            None,
        )
    }

    /// A water heater without a tank, electric or gas: OCHRE's
    /// `TanklessWaterHeater` and `GasTanklessWaterHeater`.
    pub fn new_tankless(
        spec: &TanklessWaterHeaterSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let tankless = Tankless {
            heat_from_draw_w: 0.0,
            gas_parasitic_kw: spec.gas_parasitic_power_w.map(|power| power / 1000.0),
        };
        Self::build(
            &spec.as_resistance(),
            1,
            time,
            schedule,
            options,
            None,
            Some(tankless),
        )
    }

    fn build(
        spec: &ElectricResistanceWaterHeaterSpec,
        default_nodes: usize,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
        gas: Option<Gas>,
        tankless: Option<Tankless>,
    ) -> Result<Self, DwellingError> {
        let step_s = f64::from(time.step_s);
        let tank = if tankless.is_some() {
            StratifiedWaterModel::ideal(
                spec.setpoint_c,
                spec.tank
                    .mixed_delivery_temperature_c
                    .unwrap_or(DEFAULT_TEMPERED_DRAW_C),
                step_s,
            )?
        } else {
            StratifiedWaterModel::new(
                &tank(&spec.tank, default_nodes, spec.setpoint_c, spec.deadband_k)?,
                step_s,
            )?
        };
        let on_off = gas.is_some() || tankless.is_some();
        let n = tank.n_nodes();
        let use_ideal_capacity = tankless.is_some()
            || spec
                .use_ideal_capacity
                .unwrap_or(time.step_s >= IDEAL_CAPACITY_STEP_S);
        if !use_ideal_capacity && time.step_s >= MAX_THERMOSTAT_STEP_S {
            return Err(DwellingError::InvalidRequest(format!(
                "`{}` cannot run under thermostat control at a time step of {} s; use ideal capacity",
                spec.name, time.step_s
            )));
        }
        // A tank of twelve or more nodes has its elements at nodes 3 and 10.
        let (upper, lower) = if n >= 12 { (2, 9) } else { (0, n - 1) };
        Ok(Self {
            core: Core::new(
                spec.name.clone(),
                EndUse::WaterHeating,
                u64::from(time.step_s),
                if on_off { ON_OFF } else { RESISTANCE_MODES },
                spec.min_on_s,
                spec.min_off_s,
                zip_data(spec.zip, &spec.name),
                options.zip_assignment,
            ),
            modes: if on_off { GAS } else { RESISTANCE },
            tank,
            step_s,
            use_ideal_capacity,
            upper,
            lower,
            efficiency: spec.efficiency,
            capacity_rated_w: spec.capacity_w,
            delivered_heat_w: 0.0,
            sensible_gain_w: 0.0,
            zone_sensible_gain_w: 0.0,
            setpoint_c: spec.setpoint_c,
            max_temperature_c: spec.max_tank_temperature_c,
            setpoint_ramp_rate: spec.max_setpoint_ramp_rate_c_per_min,
            deadband_k: spec.deadband_k.unwrap_or(DEFAULT_WATER_HEATER_DEADBAND_K),
            max_power_kw: spec.max_power_kw,
            duty_cycle: if on_off {
                vec![0.0, 1.0]
            } else {
                vec![0.0, 0.0, 1.0]
            },
            duty_order: if on_off {
                vec![GAS.lower, GAS.off]
            } else {
                vec![RESISTANCE.upper, RESISTANCE.lower, RESISTANCE.off]
            },
            heat_pump: None,
            gas,
            tankless,
            heats: vec![0.0; n],
            off_temperatures: vec![0.0; n],
            trial_temperatures: vec![0.0; n],
            schedule: Columns::new(schedule, time.steps, &spec.name)?,
            scheduled_setpoint: None,
            scheduled_deadband: None,
            scheduled_max_power: None,
            zone_temperature_c: 0.0,
            wet_bulb_c: 0.0,
            next_row: 0,
            steps: time.steps,
            warnings: Vec::new(),
        })
    }

    /// A heat pump water heater.
    pub fn new_heat_pump(
        spec: &HeatPumpWaterHeaterSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let resistance = ElectricResistanceWaterHeaterSpec {
            name: spec.name.clone(),
            tank: spec.tank.clone(),
            setpoint_c: spec.setpoint_c,
            deadband_k: spec.deadband_k,
            capacity_w: spec.capacity_w,
            efficiency: spec.efficiency,
            max_tank_temperature_c: spec.max_tank_temperature_c,
            max_setpoint_ramp_rate_c_per_min: spec.max_setpoint_ramp_rate_c_per_min,
            max_power_kw: spec.max_power_kw,
            use_ideal_capacity: spec.use_ideal_capacity,
            zip: spec.zip,
            min_on_s: spec.min_on_s,
            min_off_s: spec.min_off_s,
        };
        // A heat pump water heater has twelve tank nodes unless told otherwise.
        let mut heater = Self::build(&resistance, 12, time, schedule, options, None, None)?;
        let n = heater.tank.n_nodes();
        let nodes = match n {
            1 => vec![1.0],
            2 => vec![0.0, 1.0],
            12 => HEAT_PUMP_NODES_12
                .iter()
                .map(|share| share / 110.0)
                .collect(),
            _ => {
                return Err(DwellingError::InvalidRequest(format!(
                    "`{}` is not defined for a tank of {n} nodes; use 1, 2 or 12",
                    spec.name
                )))
            }
        };
        heater.core = Core::new(
            spec.name.clone(),
            EndUse::WaterHeating,
            u64::from(time.step_s),
            HEAT_PUMP_MODES,
            spec.min_on_s,
            spec.min_off_s,
            zip_data(spec.zip, &spec.name),
            options.zip_assignment,
        );
        // The heat pump and the off mode have minimum times of their own.
        heater.core.set_min_time(0, spec.heat_pump_min_on_s);
        heater
            .core
            .set_min_time(HEAT_PUMP.off, spec.heat_pump_min_off_s);
        heater.modes = HEAT_PUMP;
        heater.duty_cycle = vec![0.0, 0.0, 0.0, 1.0];
        heater.duty_order = vec![0, HEAT_PUMP.lower, HEAT_PUMP.upper, HEAT_PUMP.off];
        heater.deadband_k = spec.deadband_k.unwrap_or(DEFAULT_HEAT_PUMP_DEADBAND_K);
        if spec.cop < 2.0 {
            heater
                .warnings
                .push(format!("Low Nominal COP: {}", spec.cop));
        }
        let capacity_nominal_w = spec
            .heat_pump_capacity_w
            .unwrap_or(spec.heat_pump_power_w * spec.cop);
        heater.heat_pump = Some(HeatPump {
            hp_only_mode: spec.hp_only_mode,
            er_only_mode: false,
            cop_nominal: spec.cop,
            cop: spec.cop,
            capacity_nominal_w,
            capacity_w: capacity_nominal_w,
            parasitic_w: spec.parasitic_power_w,
            fan_w: spec.fan_power_w,
            shr_nominal: spec.sensible_heat_ratio,
            lost_heat_fraction: 1.0 - spec.interaction_factor,
            wall_heat_fraction: spec.wall_interaction_factor,
            nodes,
            latent_gain_w: 0.0,
        });
        Ok(heater)
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// The tank, for its temperatures and heat flows.
    pub fn tank(&self) -> &StratifiedWaterModel {
        &self.tank
    }

    /// Whether the heater delivers the exact heat the tank needs each step
    /// instead of switching with a thermostat.
    pub fn use_ideal_capacity(&self) -> bool {
        self.use_ideal_capacity
    }

    /// "Water Heating Delivered (W)": heat into the tank.
    pub fn delivered_heat_w(&self) -> f64 {
        self.delivered_heat_w
    }

    /// "Water Heating Total Sensible Heat Gain (W)": what the heater and its
    /// tank give off to their surroundings. Negative for a heat pump, which
    /// takes its heat from them.
    pub fn sensible_gain_w(&self) -> f64 {
        self.sensible_gain_w
    }

    /// Latent heat a heat pump gives its surroundings, in W; negative when it
    /// dries the air.
    pub fn latent_gain_w(&self) -> f64 {
        self.heat_pump.as_ref().map_or(0.0, |hp| hp.latent_gain_w)
    }

    /// What OCHRE's `add_gains_to_zone` gives a zone in the step: sensible
    /// heat in W, latent heat in W, and the share of the sensible heat that
    /// goes to the interior walls. OCHRE adds the gains before the tank
    /// updates, so they do not hold the tank's heat loss of the step, which
    /// `sensible_gain_w` reports.
    pub fn zone_gains_w(&self) -> (f64, f64, f64) {
        let wall = self
            .heat_pump
            .as_ref()
            .map_or(0.0, |hp| hp.wall_heat_fraction);
        (self.zone_sensible_gain_w, self.latent_gain_w(), wall)
    }

    /// "Water Heating Deadband Upper Limit (C)": the setpoint in force.
    pub fn setpoint_c(&self) -> f64 {
        self.setpoint_c
    }

    /// The deadband in force, in K.
    pub fn deadband_k(&self) -> f64 {
        self.deadband_k
    }

    /// The share of the step each mode takes at ideal capacity, in the order
    /// of the heater's modes: "Upper On", "Lower On", "Off" for a resistance
    /// heater and "Heat Pump On", "Lower On", "Upper On", "Off" for a heat
    /// pump one.
    pub fn duty_cycle(&self) -> &[f64] {
        &self.duty_cycle
    }

    /// "Water Heating Heat Pump COP (-)" of the last update.
    pub fn heat_pump_cop(&self) -> Option<f64> {
        self.heat_pump.as_ref().map(|hp| hp.cop)
    }

    /// "Water Heating Heat Pump Max Capacity (W)" of the last update.
    pub fn heat_pump_capacity_w(&self) -> Option<f64> {
        self.heat_pump.as_ref().map(|hp| hp.capacity_w)
    }

    /// Whether the heater burns gas.
    pub fn is_gas(&self) -> bool {
        self.gas.is_some()
            || self
                .tankless
                .is_some_and(|tankless| tankless.gas_parasitic_kw.is_some())
    }

    /// Whether the heater needs electricity; a gas heater with an energy
    /// factor below 0.7 does not, and keeps running without a grid.
    pub fn is_electric(&self) -> bool {
        self.gas.is_none_or(|gas| gas.is_electric)
    }

    /// Seconds the heater has spent in its mode, counted as OCHRE counts them.
    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
    }

    /// `WaterHeater.update_inputs`: read the schedule row of the next time
    /// step and take the water drawn from the tank. The two temperatures
    /// replace the scheduled ones around the tank, as the zone of a dwelling
    /// gives them; a resistance heater has no use for the wet bulb.
    pub fn update_inputs(
        &mut self,
        zone_temperature_c: Option<f64>,
        zone_wet_bulb_c: Option<f64>,
    ) -> Result<(), DwellingError> {
        if self.next_row >= self.steps {
            return Err(DwellingError::State(format!(
                "`{}` is past the last of its {} time steps",
                self.core.name, self.steps
            )));
        }
        let row = self.next_row;
        self.next_row += 1;
        let columns = &self.schedule;
        let missing = |column: &str| {
            DwellingError::Schedule(format!("no column `{column}` for `{}`", self.core.name))
        };
        self.zone_temperature_c = zone_temperature_c
            .or(at(columns.zone_temperature.as_ref(), row))
            .ok_or_else(|| missing("Zone Temperature (C)"))?;
        if self.heat_pump.is_some() {
            self.wet_bulb_c = zone_wet_bulb_c
                .or(at(columns.wet_bulb_temperature.as_ref(), row))
                .ok_or_else(|| missing("Zone Wet Bulb Temperature (C)"))?;
        }
        self.scheduled_setpoint = at(columns.setpoint.as_ref(), row);
        self.scheduled_deadband = at(columns.deadband.as_ref(), row);
        self.scheduled_max_power = at(columns.max_power.as_ref(), row);
        self.tank.update_inputs(&WaterInputs {
            water_heating_l_per_min: at(columns.water_heating.as_ref(), row).unwrap_or(0.0),
            clothes_washer_l_per_min: at(columns.clothes_washer.as_ref(), row).unwrap_or(0.0),
            dishwasher_l_per_min: at(columns.dishwasher.as_ref(), row).unwrap_or(0.0),
            mains_temperature_c: columns.mains_temperature[row],
            zone_temperature_c: self.zone_temperature_c,
        });
        Ok(())
    }

    /// `Equipment.update_model` for a water heater: choose the mode, heat the
    /// tank, then apply the voltage model.
    pub fn update_model(
        &mut self,
        voltage: f64,
        control: Option<&Control>,
    ) -> Result<(), DwellingError> {
        let mode = match control.filter(|c| !c.is_empty()) {
            Some(control) => self.update_external_control(control)?,
            None => self.update_internal_control()?,
        };
        self.core.set_mode(mode, voltage);
        self.calculate_power_and_heat();
        // OCHRE adds the gains to the zone here, before the tank updates.
        self.zone_sensible_gain_w = self.sensible_gain_w;
        self.tank.update_model(Some(&self.heats))?;
        // The tank's losses warm the room as the heater's own do.
        let kept = self
            .heat_pump
            .as_ref()
            .map_or(1.0, |hp| 1.0 - hp.lost_heat_fraction);
        self.sensible_gain_w += self.tank.heat_loss_w() * kept;
        if let Some(gas) = &self.gas {
            // The burner's own losses leave through the flue, and a part of
            // the tank's with them.
            self.sensible_gain_w = self.tank.heat_loss_w() * gas.skin_loss_frac;
        }
        self.core.run_zip(voltage);
        Ok(())
    }

    /// `Simulator.update_results` for the heater and its tank.
    pub fn update_results(&mut self) -> Result<(), DwellingError> {
        if let Some(warning) = self.tank.update_results()? {
            self.warnings.push(warning);
        }
        Ok(())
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

    /// The heater as the last `update_model` left it.
    pub fn result(&self) -> EquipmentResult {
        EquipmentResult {
            storage: Some(self.equivalent_battery()),
            ..self.core.result()
        }
    }

    /// `WaterHeater.make_equivalent_battery_model`: the tank as a battery.
    /// Its energy is the heat in the water above 0 degrees C, taken at the
    /// temperature the lower thermostat reads; its bounds are the two ends of
    /// the deadband; its baseline power is the heat lost and drawn. The
    /// maximum power is that of a resistance element, for a heat pump water
    /// heater too.
    pub fn equivalent_battery(&self) -> EquivalentBattery {
        let capacitance: f64 = self
            .tank
            .rc()
            .capacitances()
            .iter()
            .fold(0.0, |sum, c| sum + c);
        let kwh_per_k = capacitance / JOULES_PER_KWH;
        let temperatures = self.tank.temperatures();
        let tank_temperature = if self.tank.n_nodes() <= 2 {
            temperatures[self.lower]
        } else {
            (temperatures[self.lower] + temperatures[self.lower - 1]) / 2.0
        };
        EquivalentBattery {
            energy_kwh: kwh_per_k * tank_temperature,
            min_energy_kwh: kwh_per_k * (self.setpoint_c - self.deadband_k),
            max_energy_kwh: kwh_per_k * self.setpoint_c,
            max_power_kw: self.capacity_rated_w / self.efficiency / 1000.0,
            efficiency: self.efficiency,
            baseline_power_kw: (self.tank.heat_loss_w() + self.tank.heat_delivered_w()) / 1000.0,
            max_discharge_power_kw: None,
            discharge_efficiency: None,
        }
    }

    /// Warnings raised since the last call, oldest first.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// `WaterHeater.update_external_control`.
    fn update_external_control(
        &mut self,
        control: &Control,
    ) -> Result<Option<usize>, DwellingError> {
        if let Some(mut setpoint) = control.setpoint_c {
            if setpoint > self.max_temperature_c {
                self.warnings.push(format!(
                    "Setpoint cannot exceed {}C. Setting setpoint to maximum value.",
                    self.max_temperature_c
                ));
                setpoint = self.max_temperature_c;
            }
            // A scheduled setpoint is replaced for this step only; without
            // one the new setpoint stays, and it skips the ramp rate.
            if self.scheduled_setpoint.is_some() {
                self.scheduled_setpoint = Some(setpoint);
            } else {
                self.setpoint_c = setpoint;
            }
        }
        if let Some(deadband) = control.deadband_k {
            if self.scheduled_deadband.is_some() {
                self.scheduled_deadband = Some(deadband);
            } else {
                self.deadband_k = deadband;
            }
        }
        if let Some(max_power) = control.max_power_kw {
            if self.scheduled_max_power.is_some() {
                self.scheduled_max_power = Some(max_power);
            } else {
                self.max_power_kw = Some(max_power);
            }
        }
        let load_fraction = control.load_fraction.unwrap_or(1.0);
        if load_fraction == 0.0 {
            return Ok(Some(self.modes.off));
        }
        if load_fraction != 1.0 {
            return Err(DwellingError::Model {
                equipment: self.core.name.to_string(),
                message: "can't handle non-integer load fractions".to_owned(),
            });
        }
        self.update_internal_control()
    }

    /// `WaterHeater.update_setpoint`.
    fn update_setpoint(&mut self) {
        let target = self.scheduled_setpoint.unwrap_or(self.setpoint_c);
        match self.setpoint_ramp_rate {
            Some(rate) if rate != 0.0 && self.setpoint_c != target => {
                let delta = rate * self.step_s / 60.0;
                self.setpoint_c = target
                    .max(self.setpoint_c - delta)
                    .min(self.setpoint_c + delta);
            }
            _ => self.setpoint_c = target,
        }
        if let Some(deadband) = self.scheduled_deadband {
            self.deadband_k = deadband;
        }
        if let Some(max_power) = self.scheduled_max_power {
            self.max_power_kw = Some(max_power);
        }
    }

    /// `WaterHeater.update_internal_control`, with the check of a heat pump's
    /// surroundings that `HeatPumpWaterHeater` puts before it. `None` leaves
    /// the mode as it is.
    fn update_internal_control(&mut self) -> Result<Option<usize>, DwellingError> {
        let ambient = self.zone_temperature_c;
        if let Some(hp) = &mut self.heat_pump {
            hp.er_only_mode = ambient < HEAT_PUMP_AMBIENT_C.0 || ambient > HEAT_PUMP_AMBIENT_C.1;
        }
        self.update_setpoint();
        if self.tankless.is_some() {
            // `TanklessWaterHeater.update_internal_control`: the water is at
            // the setpoint, and the heater makes up what the draw takes.
            self.tank.set_temperature(self.upper, self.setpoint_c);
            let heat = (-self.tank.redraw()[0]).max(0.0);
            if let Some(tankless) = &mut self.tankless {
                tankless.heat_from_draw_w = heat;
            }
            return Ok(Some(if heat > 0.0 {
                self.modes.lower
            } else {
                self.modes.off
            }));
        }
        if !self.use_ideal_capacity {
            return Ok(self.run_thermostat_control(false));
        }
        if self.tank.n_nodes() == 1 {
            // The heat into the one node that brings it to the setpoint, as
            // a share of an element's capacity, given to the first mode.
            let desired = self
                .tank
                .rc()
                .solve_for_inputs(0, &[1], self.setpoint_c, None)
                .max(0.0)
                .min(self.capacity_rated_w);
            let duty = desired / self.capacity_rated_w;
            self.duty_cycle.fill(0.0);
            self.duty_cycle[0] = duty;
            self.duty_cycle[self.modes.off] = 1.0 - duty;
            self.duty_order.clear();
            self.duty_order.extend(0..self.duty_cycle.len());
        } else {
            self.solve_ideal_capacity()?;
        }
        Ok(self
            .duty_order
            .iter()
            .copied()
            .find(|mode| self.duty_cycle[*mode] > 0.0))
    }

    fn set_duty_order(&mut self, order: &[usize]) {
        self.duty_order.clear();
        self.duty_order.extend_from_slice(order);
    }

    /// Heat in W that brings the tank nodes down to `through` from
    /// `temperatures` to `target` within one time step.
    fn heat_to(&self, target: f64, temperatures: &[f64], through: usize) -> f64 {
        let capacitances = self.tank.rc().capacitances();
        (0..=through)
            .map(|i| (target - temperatures[i]) * capacitances[i])
            .sum::<f64>()
            / self.step_s
    }

    /// `solve_ideal_capacity` of the resistance and of the heat pump water
    /// heater: the share of the step each heat source runs.
    fn solve_ideal_capacity(&mut self) -> Result<(), DwellingError> {
        let modes = self.modes;
        if self.gas.is_some() {
            // `WaterHeater.solve_ideal_capacity`: one heat source brings the
            // tank down to it to the setpoint.
            self.tank.update_model(None)?;
            self.off_temperatures
                .copy_from_slice(self.tank.next_temperatures());
            let desired = self.heat_to(self.setpoint_c, &self.off_temperatures, self.lower);
            let duty = (desired / self.capacity_rated_w).clamp(0.0, 1.0);
            self.duty_cycle.copy_from_slice(&[duty, 1.0 - duty]);
            self.set_duty_order(&[modes.lower, modes.off]);
            return Ok(());
        }
        let heat_pump_runs = self.heat_pump.as_ref().is_some_and(|hp| !hp.er_only_mode);
        if !heat_pump_runs {
            // Run the tank with the heater off to see where it would end up,
            // then bring the nodes at and above each element to the setpoint.
            // The upper element comes first.
            self.tank.update_model(None)?;
            self.off_temperatures
                .copy_from_slice(self.tank.next_temperatures());
            let h_upper = self.heat_to(self.setpoint_c, &self.off_temperatures, self.upper);
            let h_lower =
                self.heat_to(self.setpoint_c, &self.off_temperatures, self.lower) - h_upper;
            let d_upper = (h_upper / self.capacity_rated_w).clamp(0.0, 1.0);
            let d_lower = (h_lower / self.capacity_rated_w)
                .max(0.0)
                .min(1.0 - d_upper);
            self.duty_cycle.fill(0.0);
            self.duty_cycle[modes.upper] = d_upper;
            self.duty_cycle[modes.lower] = d_lower;
            self.duty_cycle[modes.off] = 1.0 - d_upper - d_lower;
            self.set_duty_order(&[modes.upper, modes.lower, modes.off]);
            self.duty_order.extend(modes.heat_pump);
            return Ok(());
        }

        let heat_pump_mode = modes.heat_pump.expect("a heat pump runs");
        self.tank.update_model(None)?;
        self.off_temperatures
            .copy_from_slice(self.tank.next_temperatures());
        // The same step with the heat pump on throughout, at the capacity of
        // the step before.
        let mut heats = std::mem::take(&mut self.heats);
        heats.fill(0.0);
        self.add_heat_from_mode(heat_pump_mode, &mut heats, 1.0);
        let trial = self.tank.update_model(Some(&heats));
        self.heats = heats;
        trial?;
        self.trial_temperatures
            .copy_from_slice(self.tank.next_temperatures());
        let mode_then = self.run_thermostat_control(true);

        // Aim a quarter of the deadband below the setpoint, to keep the top
        // of the tank from overheating.
        let target = self.setpoint_c - self.deadband_k / 4.0;
        let hp = self.heat_pump.as_ref().expect("a heat pump runs");
        let (d_heat_pump, d_upper) = if !hp.hp_only_mode && mode_then == Some(modes.upper) {
            let h_upper = self.heat_to(target, &self.trial_temperatures, self.upper);
            let d_upper = (h_upper / self.capacity_rated_w).clamp(0.0, 1.0);
            (1.0 - d_upper, d_upper)
        } else {
            let h_heat_pump = self.heat_to(target, &self.off_temperatures, self.lower);
            ((h_heat_pump / hp.capacity_w).clamp(0.0, 1.0), 0.0)
        };
        self.duty_cycle[heat_pump_mode] = d_heat_pump;
        self.duty_cycle[modes.upper] = d_upper;
        self.duty_cycle[modes.lower] = 0.0;
        self.duty_cycle[modes.off] = 1.0 - d_upper - d_heat_pump;
        self.set_duty_order(&[heat_pump_mode, modes.upper, modes.lower, modes.off]);
        Ok(())
    }

    /// `run_thermostat_control` of the resistance and of the heat pump water
    /// heater. `future` reads the temperatures the last tank update computed
    /// instead of the present ones.
    fn run_thermostat_control(&mut self, future: bool) -> Option<usize> {
        let modes = self.modes;
        if let Some(hp) = &self.heat_pump {
            if hp.er_only_mode {
                // The heat pump stops at once, without its minimum time.
                if Some(self.core.mode) == modes.heat_pump {
                    self.core.mode = modes.off;
                }
            } else {
                let temperatures = if future {
                    self.tank.next_temperatures()
                } else {
                    self.tank.temperatures()
                };
                let t_upper = temperatures[self.upper];
                let t_lower = temperatures[self.lower];
                let t_control = (3.0 / 4.0) * t_upper + (1.0 / 4.0) * t_lower;
                let mode = self.core.mode;
                let element_on = mode == modes.upper || mode == modes.lower;
                if !hp.hp_only_mode {
                    if t_upper < self.setpoint_c - 13.0
                        || (mode == modes.upper && t_upper < self.setpoint_c)
                    {
                        return Some(modes.upper);
                    } else if element_on && t_lower < self.setpoint_c - 15.0 {
                        return Some(modes.lower);
                    }
                }
                return if element_on || t_control < self.setpoint_c - self.deadband_k {
                    modes.heat_pump
                } else if t_control >= self.setpoint_c || t_upper >= self.setpoint_c + 1.0 {
                    Some(modes.off)
                } else {
                    None
                };
            }
        }

        // Deadband control of both elements, the upper one first.
        let temperatures = self.tank.temperatures();
        let t_upper = temperatures[self.upper];
        let t_lower = if self.tank.n_nodes() <= 2 {
            temperatures[self.lower]
        } else {
            (temperatures[self.lower] + temperatures[self.lower - 1]) / 2.0
        };
        let threshold = self.setpoint_c - self.deadband_k;
        if self.gas.is_some() {
            // `WaterHeater.run_thermostat_control`: one thermostat.
            return if t_lower < threshold {
                Some(modes.lower)
            } else if t_lower > self.setpoint_c {
                Some(modes.off)
            } else {
                None
            };
        }
        let upper_on = self.core.mode == modes.upper;
        if t_upper < threshold || (upper_on && t_upper < self.setpoint_c) {
            return Some(modes.upper);
        }
        if t_lower < threshold {
            return Some(modes.lower);
        }
        if upper_on && t_upper > self.setpoint_c {
            return Some(modes.off);
        }
        if t_lower > self.setpoint_c {
            return Some(modes.off);
        }
        None
    }

    /// `add_heat_from_mode`: the heat a mode puts into each tank node when it
    /// runs for the share `duty` of the step.
    fn add_heat_from_mode(&self, mode: usize, heats: &mut [f64], duty: f64) {
        if mode == self.modes.upper {
            heats[self.upper] += self.capacity_rated_w * duty;
        } else if mode == self.modes.lower {
            heats[self.lower] += self.capacity_rated_w * duty;
        } else if Some(mode) == self.modes.heat_pump {
            let hp = self.heat_pump.as_ref().expect("a heat pump mode");
            let capacity = hp.capacity_w * duty;
            for (heat, share) in heats.iter_mut().zip(&hp.nodes) {
                *heat += share * capacity;
            }
        }
    }

    /// `calculate_power_and_heat`: the heat into each tank node in W, with
    /// the electric power it takes.
    fn calculate_power_and_heat(&mut self) {
        let modes = self.modes;
        if let Some(mut tankless) = self.tankless {
            // `TanklessWaterHeater.calculate_power_and_heat`.
            let power_kw = tankless.heat_from_draw_w / self.efficiency / 1000.0;
            if let Some(max_power) = self
                .max_power_kw
                .filter(|max| *max != 0.0 && power_kw > *max)
            {
                tankless.heat_from_draw_w *= max_power / power_kw;
            }
            self.delivered_heat_w = if self.core.mode == modes.off {
                0.0
            } else if tankless.heat_from_draw_w > self.capacity_rated_w {
                // The setpoint is out of reach: the water leaves colder for
                // this step, and the tank reports what that leaves unmet.
                let t_set = self.setpoint_c;
                let t_mains = self.tank.mains_temperature_c();
                let t_outlet = t_mains
                    + (t_set - t_mains) * (self.capacity_rated_w / tankless.heat_from_draw_w);
                self.tank.set_temperature(0, t_outlet);
                self.tank.redraw();
                self.tank.set_temperature(0, t_set);
                self.capacity_rated_w
            } else {
                tankless.heat_from_draw_w
            };
            self.tankless = Some(tankless);
            let power_kw = self.delivered_heat_w / self.efficiency / 1000.0;
            match tankless.gas_parasitic_kw {
                Some(parasitic_kw) => {
                    self.core.gas_therms_per_hour = power_kw * KWH_TO_THERMS;
                    // Constant, also while the burner is off.
                    self.core.electric_kw = parasitic_kw;
                }
                None => self.core.electric_kw = power_kw,
            }
            self.sensible_gain_w = 0.0;
            self.heats[0] = self.delivered_heat_w;
            return;
        }
        let wet_bulb = self.wet_bulb_c;
        // The heat pump's capacity and efficiency follow the air around it
        // and the water at its condenser.
        let condenser = self
            .heat_pump
            .as_ref()
            .map(|hp| dot(&hp.nodes, self.tank.temperatures()));
        if let (Some(hp), Some(t)) = (&mut self.heat_pump, condenser) {
            let terms = [1.0, wet_bulb, wet_bulb * wet_bulb, t, t * t, t * wet_bulb];
            hp.capacity_w = hp.capacity_nominal_w * dot(&CAPACITY_COEFFICIENTS, &terms);
            hp.cop = hp.cop_nominal * dot(&COP_COEFFICIENTS, &terms);
        }

        let mut heats = std::mem::take(&mut self.heats);
        heats.fill(0.0);
        if self.use_ideal_capacity && self.core.mode != modes.off {
            for k in 0..self.duty_order.len() {
                let mode = self.duty_order[k];
                self.add_heat_from_mode(mode, &mut heats, self.duty_cycle[mode]);
            }
        } else {
            self.add_heat_from_mode(self.core.mode, &mut heats, 1.0);
        }
        self.delivered_heat_w = heats.iter().sum();
        let mut power_kw = self.delivered_heat_w / self.efficiency / 1000.0;
        let heat_pump_on = Some(self.core.mode) == modes.heat_pump;
        if let Some(max_power) = self
            .max_power_kw
            .filter(|max| *max != 0.0 && power_kw > *max && !heat_pump_on)
        {
            let ratio = max_power / power_kw;
            for heat in &mut heats {
                *heat *= ratio;
            }
            self.delivered_heat_w *= ratio;
            power_kw = max_power;
        }
        self.heats = heats;
        if self.gas.is_some() {
            // All the burner's losses are vented.
            self.core.gas_therms_per_hour = power_kw * KWH_TO_THERMS;
            self.sensible_gain_w = 0.0;
        } else {
            self.core.electric_kw = power_kw;
            self.sensible_gain_w = power_kw * 1000.0 - self.delivered_heat_w;
        }

        if let (Some(hp), Some(heat_pump_mode)) = (&mut self.heat_pump, modes.heat_pump) {
            // Power and gains of a heat pump water heater, in place of the above.
            let (d_heat_pump, d_elements) = if self.use_ideal_capacity {
                (
                    self.duty_cycle[heat_pump_mode],
                    self.duty_cycle[modes.upper] + self.duty_cycle[modes.lower],
                )
            } else {
                let mode = self.core.mode;
                (
                    f64::from(u8::from(mode == heat_pump_mode)),
                    f64::from(u8::from(mode == modes.upper || mode == modes.lower)),
                )
            };
            let delivered_hp = hp.capacity_w * d_heat_pump;
            let power_hp = delivered_hp / hp.cop;
            let power_other = hp.fan_w * d_heat_pump + hp.parasitic_w * (1.0 - d_heat_pump);
            let delivered_er = self.capacity_rated_w * d_elements;
            let power_er = delivered_er / self.efficiency;
            // Air that is not saturated gives up sensible and latent heat.
            let shr = if self.zone_temperature_c - wet_bulb > 0.1 {
                hp.shr_nominal
            } else {
                1.0
            };
            self.core.electric_kw = (power_hp + power_er + power_other) / 1000.0;
            self.sensible_gain_w =
                (power_hp - delivered_hp) * shr + power_other + (power_er - delivered_er);
            self.sensible_gain_w *= 1.0 - hp.lost_heat_fraction;
            hp.latent_gain_w =
                (1.0 - hp.lost_heat_fraction) * (power_hp - delivered_hp) * (1.0 - shr);
        }
    }
}

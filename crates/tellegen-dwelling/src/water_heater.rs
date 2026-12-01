//! An electric resistance water heater: a stratified tank with an upper and
//! a lower heating element under thermostat control.
//!
//! Translated from `WaterHeater` and `ElectricResistanceWaterHeater` of OCHRE
//! 0.9.2 (`ochre/Equipment/WaterHeater.py`, BSD-3-Clause,
//! `licenses/OCHRE-LICENSE`). Duty cycle control from outside
//! (`run_duty_cycle_control`) is not translated; setpoint, deadband, maximum
//! power and load fraction are.

use crate::equipment::{Control, Core, EndUse, EquipmentResult, EquivalentBattery};
use crate::error::DwellingError;
use crate::model::water::{
    StratifiedWaterModel, TankLoss, WaterInputs, WaterTank, DEFAULT_DEADBAND_K,
    DEFAULT_TEMPERED_DRAW_C,
};
use crate::request::{
    ElectricResistanceWaterHeaterSpec, ModelOptions, TimeGrid, WaterTankSpec, ZipChoice,
};
use crate::schedule::ScheduleTable;
use crate::zip::{ZipData, ZipModel};

const JOULES_PER_KWH: f64 = 3.6e6;

/// The modes of an electric resistance water heater, in OCHRE's order.
const MODES: &[&str] = &["Upper On", "Lower On", "Off"];
const UPPER_ON: usize = 0;
const LOWER_ON: usize = 1;
const OFF: usize = 2;

/// At and above this time step, in seconds, OCHRE runs a water heater at
/// ideal capacity unless told otherwise.
const IDEAL_CAPACITY_STEP_S: u32 = 300;
/// At and above this time step, in seconds, an OCHRE dwelling refuses a
/// water heater that is not at ideal capacity.
const MAX_THERMOSTAT_STEP_S: u32 = 900;

/// An electric resistance water heater.
#[derive(Clone, Debug)]
pub struct ElectricResistanceWaterHeater {
    core: Core,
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
    setpoint_c: f64,
    max_temperature_c: f64,
    setpoint_ramp_rate: Option<f64>,
    deadband_k: f64,
    max_power_kw: Option<f64>,
    /// OCHRE's `duty_cycle_by_mode`, in the order of [`MODES`].
    duty_cycle: [f64; 3],
    schedule: Columns,
    /// The step's schedule values, which an external signal may replace.
    scheduled_setpoint: Option<f64>,
    scheduled_deadband: Option<f64>,
    scheduled_max_power: Option<f64>,
    next_row: usize,
    steps: usize,
    warnings: Vec<String>,
}

/// The schedule columns a water heater and its tank read.
#[derive(Clone, Debug)]
struct Columns {
    water_heating: Option<Vec<f64>>,
    clothes_washer: Option<Vec<f64>>,
    dishwasher: Option<Vec<f64>>,
    mains_temperature: Vec<f64>,
    zone_temperature: Option<Vec<f64>>,
    setpoint: Option<Vec<f64>>,
    deadband: Option<Vec<f64>>,
    max_power: Option<Vec<f64>>,
}

impl Columns {
    fn new(schedule: &ScheduleTable, steps: usize, name: &str) -> Result<Self, DwellingError> {
        let column = |key: &str| -> Result<Option<Vec<f64>>, DwellingError> {
            match schedule.column(key) {
                None => Ok(None),
                Some(values) if values.len() == steps => Ok(Some(values.to_vec())),
                Some(values) => Err(DwellingError::Schedule(format!(
                    "column `{key}` has {} values for {steps} time steps",
                    values.len()
                ))),
            }
        };
        Ok(Self {
            water_heating: column("Water Heating (L/min)")?,
            clothes_washer: column("Clothes Washer (L/min)")?,
            dishwasher: column("Dishwasher (L/min)")?,
            mains_temperature: column("Mains Temperature (C)")?.ok_or_else(|| {
                DwellingError::Schedule(format!("no column `Mains Temperature (C)` for `{name}`"))
            })?,
            zone_temperature: column("Zone Temperature (C)")?,
            setpoint: column("Water Heating Setpoint (C)")?,
            deadband: column("Water Heating Deadband (C)")?,
            max_power: column("Water Heating Max Power (kW)")?,
        })
    }
}

fn at(column: Option<&Vec<f64>>, row: usize) -> Option<f64> {
    column.map(|values| values[row])
}

fn tank(
    spec: &WaterTankSpec,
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
    let volume_fractions = match spec.nodes {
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

impl ElectricResistanceWaterHeater {
    pub fn new(
        spec: &ElectricResistanceWaterHeaterSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let step_s = f64::from(time.step_s);
        let tank = StratifiedWaterModel::new(
            &tank(&spec.tank, spec.setpoint_c, spec.deadband_k)?,
            step_s,
        )?;
        let n = tank.n_nodes();
        let use_ideal_capacity = spec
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
        let zip: Option<ZipData> = match spec.zip {
            ZipChoice::Table => ZipModel::for_equipment(&spec.name),
            ZipChoice::None => None,
            ZipChoice::Custom(model) => Some(model),
        }
        .map(ZipData::from);
        Ok(Self {
            core: Core::new(
                spec.name.clone(),
                EndUse::WaterHeating,
                u64::from(time.step_s),
                MODES,
                spec.min_on_s,
                spec.min_off_s,
                zip,
                options.zip_assignment,
            ),
            tank,
            step_s,
            use_ideal_capacity,
            upper,
            lower,
            efficiency: spec.efficiency,
            capacity_rated_w: spec.capacity_w,
            delivered_heat_w: 0.0,
            sensible_gain_w: 0.0,
            setpoint_c: spec.setpoint_c,
            max_temperature_c: spec.max_tank_temperature_c,
            setpoint_ramp_rate: spec.max_setpoint_ramp_rate_c_per_min,
            deadband_k: spec.deadband_k.unwrap_or(DEFAULT_WATER_HEATER_DEADBAND_K),
            max_power_kw: spec.max_power_kw,
            duty_cycle: [0.0, 0.0, 1.0],
            schedule: Columns::new(schedule, time.steps, &spec.name)?,
            scheduled_setpoint: None,
            scheduled_deadband: None,
            scheduled_max_power: None,
            next_row: 0,
            steps: time.steps,
            warnings: Vec::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// The tank, for its temperatures and heat flows.
    pub fn tank(&self) -> &StratifiedWaterModel {
        &self.tank
    }

    /// Whether the heater delivers the exact heat the tank needs each step
    /// instead of switching its elements with a thermostat.
    pub fn use_ideal_capacity(&self) -> bool {
        self.use_ideal_capacity
    }

    /// "Water Heating Delivered (W)": heat into the tank.
    pub fn delivered_heat_w(&self) -> f64 {
        self.delivered_heat_w
    }

    /// "Water Heating Total Sensible Heat Gain (W)": what the heater and its
    /// tank give off to their surroundings.
    pub fn sensible_gain_w(&self) -> f64 {
        self.sensible_gain_w
    }

    /// "Water Heating Deadband Upper Limit (C)": the setpoint in force.
    pub fn setpoint_c(&self) -> f64 {
        self.setpoint_c
    }

    /// The deadband in force, in K; the thermostat calls below the setpoint
    /// less this.
    pub fn deadband_k(&self) -> f64 {
        self.deadband_k
    }

    /// The share of the step each of "Upper On", "Lower On" and "Off" takes
    /// at ideal capacity.
    pub fn duty_cycle(&self) -> [f64; 3] {
        self.duty_cycle
    }

    /// Seconds the heater has spent in its mode, counted as OCHRE counts them.
    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
    }

    /// `WaterHeater.update_inputs`: read the schedule row of the next time
    /// step and take the water drawn from the tank. `zone_temperature_c`
    /// replaces the scheduled temperature around the tank, as the zone
    /// temperature of a dwelling does.
    pub fn update_inputs(&mut self, zone_temperature_c: Option<f64>) -> Result<(), DwellingError> {
        if self.next_row >= self.steps {
            return Err(DwellingError::State(format!(
                "`{}` is past the last of its {} time steps",
                self.core.name, self.steps
            )));
        }
        let row = self.next_row;
        self.next_row += 1;
        let columns = &self.schedule;
        let zone = zone_temperature_c
            .or(at(columns.zone_temperature.as_ref(), row))
            .ok_or_else(|| {
                DwellingError::Schedule(format!(
                    "no column `Zone Temperature (C)` for `{}`",
                    self.core.name
                ))
            })?;
        self.scheduled_setpoint = at(columns.setpoint.as_ref(), row);
        self.scheduled_deadband = at(columns.deadband.as_ref(), row);
        self.scheduled_max_power = at(columns.max_power.as_ref(), row);
        self.tank.update_inputs(&WaterInputs {
            water_heating_l_per_min: at(columns.water_heating.as_ref(), row).unwrap_or(0.0),
            clothes_washer_l_per_min: at(columns.clothes_washer.as_ref(), row).unwrap_or(0.0),
            dishwasher_l_per_min: at(columns.dishwasher.as_ref(), row).unwrap_or(0.0),
            mains_temperature_c: columns.mains_temperature[row],
            zone_temperature_c: zone,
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
        let heats = self.calculate_power_and_heat();
        self.tank.update_model(Some(&heats))?;
        // The tank's losses warm the room as the heater's own do.
        self.sensible_gain_w += self.tank.heat_loss_w();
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
    /// the deadband; its baseline power is the heat lost and drawn.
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
            return Ok(Some(OFF));
        }
        if load_fraction != 1.0 {
            return Err(DwellingError::Model {
                equipment: self.core.name.clone(),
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

    /// `WaterHeater.update_internal_control`. `None` leaves the mode as it is.
    fn update_internal_control(&mut self) -> Result<Option<usize>, DwellingError> {
        self.update_setpoint();
        if !self.use_ideal_capacity {
            return Ok(self.run_thermostat_control());
        }
        if self.tank.n_nodes() == 1 {
            // The heat into the one node that brings it to the setpoint.
            let desired = self
                .tank
                .rc()
                .solve_for_inputs(0, &[1], self.setpoint_c, None)
                .max(0.0)
                .min(self.capacity_rated_w);
            let duty = desired / self.capacity_rated_w;
            self.duty_cycle = [duty, 0.0, 1.0 - duty];
        } else {
            self.solve_ideal_capacity()?;
        }
        Ok(self.duty_cycle.iter().position(|duty| *duty > 0.0))
    }

    /// `ElectricResistanceWaterHeater.solve_ideal_capacity`: the share of the
    /// step each element runs to bring the nodes at and above it to the
    /// setpoint. The upper element comes first.
    fn solve_ideal_capacity(&mut self) -> Result<(), DwellingError> {
        // Run the tank with the heater off to see where it would end up.
        self.tank.update_model(None)?;
        let off = self.tank.next_temperatures();
        let capacitances = self.tank.rc().capacitances();
        let heat_to_setpoint = |through: usize| -> f64 {
            (0..=through)
                .map(|i| (self.setpoint_c - off[i]) * capacitances[i])
                .sum::<f64>()
                / self.step_s
        };
        let h_upper = heat_to_setpoint(self.upper);
        let h_lower = heat_to_setpoint(self.lower) - h_upper;
        let d_upper = (h_upper / self.capacity_rated_w).clamp(0.0, 1.0);
        let d_lower = (h_lower / self.capacity_rated_w)
            .max(0.0)
            .min(1.0 - d_upper);
        self.duty_cycle = [d_upper, d_lower, 1.0 - d_upper - d_lower];
        Ok(())
    }

    /// `ElectricResistanceWaterHeater.run_thermostat_control`: deadband
    /// control of both elements, the upper one first.
    fn run_thermostat_control(&self) -> Option<usize> {
        let temperatures = self.tank.temperatures();
        let t_upper = temperatures[self.upper];
        let t_lower = if self.tank.n_nodes() <= 2 {
            temperatures[self.lower]
        } else {
            (temperatures[self.lower] + temperatures[self.lower - 1]) / 2.0
        };
        let threshold = self.setpoint_c - self.deadband_k;
        let upper_on = self.core.mode == UPPER_ON;
        if t_upper < threshold || (upper_on && t_upper < self.setpoint_c) {
            return Some(UPPER_ON);
        }
        if t_lower < threshold {
            return Some(LOWER_ON);
        }
        if upper_on && t_upper > self.setpoint_c {
            return Some(OFF);
        }
        if t_lower > self.setpoint_c {
            return Some(OFF);
        }
        None
    }

    /// `WaterHeater.calculate_power_and_heat`: the heat into each tank node
    /// in W, with the electric power it takes.
    fn calculate_power_and_heat(&mut self) -> Vec<f64> {
        let mut heats = vec![0.0; self.tank.n_nodes()];
        if self.use_ideal_capacity && self.core.mode != OFF {
            heats[self.upper] += self.capacity_rated_w * self.duty_cycle[UPPER_ON];
            heats[self.lower] += self.capacity_rated_w * self.duty_cycle[LOWER_ON];
        } else if self.core.mode == UPPER_ON {
            heats[self.upper] += self.capacity_rated_w;
        } else if self.core.mode == LOWER_ON {
            heats[self.lower] += self.capacity_rated_w;
        }
        self.delivered_heat_w = heats.iter().sum();
        let mut power_kw = self.delivered_heat_w / self.efficiency / 1000.0;
        if let Some(max_power) = self
            .max_power_kw
            .filter(|max| *max != 0.0 && power_kw > *max)
        {
            let ratio = max_power / power_kw;
            for heat in &mut heats {
                *heat *= ratio;
            }
            self.delivered_heat_w *= ratio;
            power_kw = max_power;
        }
        self.core.electric_kw = power_kw;
        self.sensible_gain_w = power_kw * 1000.0 - self.delivered_heat_w;
        heats
    }
}

/// OCHRE's default water heater deadband in K. The tank model's default,
/// which sets the initial temperature, is [`DEFAULT_DEADBAND_K`].
pub const DEFAULT_WATER_HEATER_DEADBAND_K: f64 = 5.56;
/// OCHRE's default maximum tank temperature: 140 degrees F in degrees C, to
/// the digit OCHRE's unit conversion returns.
pub const DEFAULT_MAX_TANK_TEMPERATURE_C: f64 = 60.00000000000006;
/// OCHRE's default element capacity in W.
pub const DEFAULT_CAPACITY_W: f64 = 4500.0;

//! An electric vehicle that charges while parked at home.
//!
//! Translated from `EventBasedLoad` and `ElectricVehicle` of OCHRE 0.9.2
//! (`ochre/Equipment/EventBasedLoad.py`, `ochre/Equipment/EV.py`,
//! BSD-3-Clause, `licenses/OCHRE-LICENSE`). The parking events come from the
//! caller, as OCHRE's `event_schedule` argument takes them. OCHRE's own
//! sampling of events from EVI-Pro charging data is not translated, so the
//! model draws no random numbers.

use crate::equipment::{
    Control, Core, EndUse, EquipmentResult, EquivalentBattery, OFF, ON, ON_OFF,
};
use crate::error::DwellingError;
use crate::request::{
    ChargingLevel, ElectricVehicleSpec, ModelOptions, TimeGrid, VehicleType, ZipChoice,
};
use crate::zip::{ZipData, ZipModel};

/// OCHRE's `EV_FUEL_ECONOMY`: miles per kWh for a sedan, from EVI-Pro.
const FUEL_ECONOMY_MILES_PER_KWH: f64 = 1.0 / 325.0 * 1000.0;
/// OCHRE's `EV_EFFICIENCY`: charging efficiency.
const EFFICIENCY: f64 = 0.9;
/// OCHRE's `EV_MAX_POWER`: AC charging power in kW for PHEV20, PHEV50,
/// BEV100 and BEV250.
const LEVEL_1_KW: [f64; 4] = [1.4, 1.4, 1.4, 1.4];
const LEVEL_2_KW: [f64; 4] = [3.6, 3.6, 7.2, 11.5];
/// Stands for OCHRE's `pd.Timestamp.max`: a step no run reaches.
const NEVER: i64 = i64::MAX;

/// One parking event on the time grid.
#[derive(Clone, Copy, Debug)]
struct Event {
    /// The step at which the vehicle arrives.
    start: i64,
    /// The step at which it leaves.
    end: i64,
    /// Hours parked, from the times as given; OCHRE does not recompute it.
    hours: f64,
    start_soc: f64,
    /// The state of charge the vehicle reaches if it charges at full power.
    end_soc: f64,
}

/// A time in seconds as a step number, rounded to the nearest step with ties
/// to the even one, as `pandas.Series.dt.round` rounds.
fn round_to_step(seconds: i64, step_s: i64) -> i64 {
    let floor = seconds.div_euclid(step_s);
    let twice_remainder = 2 * seconds.rem_euclid(step_s);
    if twice_remainder > step_s || (twice_remainder == step_s && floor % 2 != 0) {
        floor + 1
    } else {
        floor
    }
}

/// An electric vehicle.
#[derive(Clone, Debug)]
pub struct ElectricVehicle {
    core: Core,
    step_s: f64,
    hours_per_step: f64,
    capacity_kwh: f64,
    max_power_kw: f64,
    max_power_ctrl: f64,
    soc: f64,
    next_soc: f64,
    soc_max_ctrl: f64,
    unmet_load_kwh: f64,
    events: Vec<Event>,
    event_index: usize,
    event_start: i64,
    event_end: i64,
    in_event: bool,
    p_setpoint: f64,
    losses_kw: f64,
    /// The time step in progress.
    step: i64,
    next_step: usize,
    steps: usize,
    warnings: Vec<String>,
}

impl ElectricVehicle {
    pub fn new(
        spec: &ElectricVehicleSpec,
        time: &TimeGrid,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let invalid =
            |message: String| DwellingError::InvalidRequest(format!("`{}`: {message}", spec.name));
        let (capacity_kwh, range_miles) = match (spec.capacity_kwh, spec.range_miles) {
            (Some(capacity), _) => (capacity, capacity * FUEL_ECONOMY_MILES_PER_KWH),
            (None, Some(range)) => (range / FUEL_ECONOMY_MILES_PER_KWH, range),
            (None, None) => {
                return Err(invalid("needs `capacity_kwh` or `range_miles`".to_owned()))
            }
        };
        // OCHRE's vehicle number, which picks the default charging power.
        let vehicle = match spec.vehicle_type {
            VehicleType::Phev => usize::from(range_miles >= 35.0),
            VehicleType::Bev => 2 + usize::from(range_miles >= 175.0),
        };
        let max_power_kw = spec.max_power_kw.unwrap_or(match spec.charging_level {
            ChargingLevel::Level1 => LEVEL_1_KW[vehicle],
            ChargingLevel::Level2 => LEVEL_2_KW[vehicle],
        });

        let step_s = i64::from(time.step_s);
        let end_of_run = i64::try_from(time.steps).unwrap_or(NEVER);
        let mut events = Vec::with_capacity(spec.events.len().max(1));
        for event in &spec.events {
            let start = round_to_step(event.start_s, step_s);
            let end = round_to_step(event.end_s, step_s);
            if end < start {
                return Err(invalid(format!(
                    "an event ends at {} s, before it starts at {} s",
                    event.end_s, event.start_s
                )));
            }
            if events
                .last()
                .is_some_and(|previous: &Event| start < previous.end)
            {
                return Err(invalid(format!(
                    "the event at {} s starts before the one before it ends",
                    event.start_s
                )));
            }
            #[allow(clippy::cast_precision_loss)]
            let hours = ((end - start) * step_s) as f64 / 3600.0;
            let end_soc =
                (event.start_soc + max_power_kw * EFFICIENCY * hours / capacity_kwh).min(1.0);
            events.push(Event {
                start,
                end,
                hours,
                start_soc: event.start_soc,
                end_soc,
            });
        }
        if events.is_empty() {
            // Without events OCHRE adds one at the end of the run, which
            // never starts.
            events.push(Event {
                start: end_of_run,
                end: end_of_run,
                hours: 0.0,
                start_soc: f64::NAN,
                end_soc: f64::NAN,
            });
        }

        let zip: Option<ZipData> = match spec.zip {
            ZipChoice::Table => ZipModel::for_equipment(&spec.name),
            ZipChoice::None => None,
            ZipChoice::Custom(model) => Some(model),
        }
        .map(ZipData::from);
        let mut vehicle = Self {
            core: Core::new(
                spec.name.clone(),
                EndUse::Ev,
                u64::from(time.step_s),
                ON_OFF,
                spec.min_on_s,
                spec.min_off_s,
                zip,
                options.zip_assignment,
            ),
            step_s: f64::from(time.step_s),
            hours_per_step: f64::from(time.step_s) / 3600.0,
            capacity_kwh,
            max_power_kw,
            max_power_ctrl: max_power_kw,
            soc: 1.0,
            next_soc: 1.0,
            soc_max_ctrl: 1.0,
            unmet_load_kwh: 0.0,
            events,
            event_index: 0,
            event_start: 0,
            event_end: 0,
            in_event: false,
            p_setpoint: 0.0,
            losses_kw: 0.0,
            step: 0,
            next_step: 0,
            steps: time.steps,
            warnings: Vec::new(),
        };
        // `EventBasedLoad.reset_time`: begin with the first event that has
        // not ended, already parked if it started before the run.
        vehicle.event_index = vehicle.events.iter().position(|e| e.end > 0).unwrap_or(0);
        vehicle.load_event_times();
        if vehicle.event_start < 0 {
            vehicle.start_event();
        }
        Ok(vehicle)
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// "EV SOC (-)" at the start of the time step in progress, which is what
    /// OCHRE reports for the step. It keeps its last value while the vehicle
    /// is away.
    pub fn soc(&self) -> f64 {
        self.soc
    }

    /// "EV Unmet Load (kWh)": charge an event could not make up for, set for
    /// the one step in which the event before it ends.
    pub fn unmet_load_kwh(&self) -> f64 {
        self.unmet_load_kwh
    }

    /// "EV Parked".
    pub fn parked(&self) -> bool {
        self.in_event
    }

    /// The charging power the vehicle may draw, in kW, after control.
    pub fn charging_power_limit_kw(&self) -> f64 {
        self.max_power_ctrl
    }

    /// Battery capacity in kWh.
    pub fn capacity_kwh(&self) -> f64 {
        self.capacity_kwh
    }

    /// Charging losses in kW.
    pub fn losses_kw(&self) -> f64 {
        self.losses_kw
    }

    /// Seconds the vehicle has spent in its mode, counted as OCHRE counts them.
    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
    }

    /// `Simulator.update_inputs`: move to the next time step.
    pub fn update_inputs(&mut self) -> Result<(), DwellingError> {
        if self.next_step >= self.steps {
            return Err(DwellingError::State(format!(
                "`{}` is past the last of its {} time steps",
                self.core.name, self.steps
            )));
        }
        self.step = i64::try_from(self.next_step).unwrap_or(NEVER);
        self.next_step += 1;
        Ok(())
    }

    /// `Equipment.update_model` for a vehicle.
    pub fn update_model(
        &mut self,
        voltage: f64,
        control: Option<&Control>,
    ) -> Result<(), DwellingError> {
        let mode = match control.filter(|c| !c.is_empty()) {
            Some(control) => self.update_external_control(control)?,
            None => self.update_internal_control(),
        };
        self.core.set_mode(Some(mode), voltage);
        self.calculate_power_and_heat()?;
        self.core.run_zip(voltage);
        Ok(())
    }

    /// `ElectricVehicle.update_results`: the next state of charge becomes the
    /// state of charge.
    pub fn update_results(&mut self) {
        self.soc = self.next_soc;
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

    /// The vehicle as the last `update_model` left it.
    pub fn result(&self) -> EquipmentResult {
        EquipmentResult {
            storage: Some(self.equivalent_battery()),
            ..self.core.result()
        }
    }

    /// `ElectricVehicle.make_equivalent_battery_model`: the vehicle as a
    /// battery. In the step it arrives, the baseline power is the power that
    /// would drain a full battery to the arrival state of charge in one step:
    /// the driving since it left, seen all at once.
    pub fn equivalent_battery(&self) -> EquivalentBattery {
        let baseline_power_kw = if self.step == self.event_start {
            let start_soc = self.events[self.event_index].start_soc;
            (1.0 - start_soc) * self.capacity_kwh / self.step_s * 3600.0
        } else {
            0.0
        };
        EquivalentBattery {
            energy_kwh: self.soc * self.capacity_kwh,
            min_energy_kwh: 0.0,
            max_energy_kwh: self.capacity_kwh,
            max_power_kw: self.max_power_kw,
            efficiency: EFFICIENCY,
            baseline_power_kw,
            max_discharge_power_kw: None,
            discharge_efficiency: None,
        }
    }

    /// Warnings raised since the last call, oldest first.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    fn load_event_times(&mut self) {
        self.event_start = self.events[self.event_index].start;
        self.event_end = self.events[self.event_index].end;
    }

    /// `ElectricVehicle.start_event`: the vehicle arrives with the event's
    /// state of charge.
    fn start_event(&mut self) {
        self.in_event = true;
        self.soc = self.events[self.event_index].start_soc;
    }

    /// `ElectricVehicle.end_event`: the vehicle leaves. Charge it did not
    /// get, against what full power would have given, is taken off the state
    /// of charge it next arrives with.
    fn end_event(&mut self) {
        let soc_reduction = self.events[self.event_index].end_soc - self.soc;
        self.in_event = false;
        self.p_setpoint = 0.0;
        self.event_index += 1;
        if self.event_index == self.events.len() {
            // No more events: stay on the last one and move it out of reach.
            self.event_index -= 1;
            self.events[self.event_index].start = NEVER;
            self.events[self.event_index].end = NEVER;
        }
        self.load_event_times();

        let next = &mut self.events[self.event_index];
        let next_start_soc = next.start_soc - soc_reduction;
        if next_start_soc < 0.0 {
            self.unmet_load_kwh = -next_start_soc * self.capacity_kwh;
            next.start_soc = 0.0;
        } else {
            next.start_soc = next_start_soc.min(1.0);
        }
        let end_soc =
            next.start_soc + self.max_power_kw * EFFICIENCY * next.hours / self.capacity_kwh;
        next.end_soc = end_soc.clamp(0.0, 1.0);
    }

    /// `ElectricVehicle.update_external_control` and
    /// `EventBasedLoad.update_external_control`.
    fn update_external_control(&mut self, control: &Control) -> Result<usize, DwellingError> {
        // A power setpoint, a maximum power or a rate of charge, in that
        // order of precedence, becomes the charging power from now on.
        let setpoint = control.p_setpoint_kw.or(control.max_power_kw).or(control
            .soc_rate_per_hour
            .map(|rate| rate * self.capacity_kwh / EFFICIENCY));
        if let Some(setpoint) = setpoint {
            self.max_power_ctrl = setpoint.max(0.0);
        }
        if let Some(max_soc) = control.max_soc {
            self.soc_max_ctrl = max_soc;
        }

        if let Some(delay) = control.delay_steps.filter(|steps| *steps > 0) {
            if self.core.mode == ON {
                self.warnings
                    .push("Ignoring delay signal, event has already started.".to_owned());
            } else {
                let mut delay = i64::from(delay);
                if self.event_start.saturating_add(delay) > self.event_end {
                    self.warnings
                        .push("Event is delayed beyond event end time. Ignoring event.".to_owned());
                    delay = self.event_end - self.event_start;
                }
                self.event_start = self.event_start.saturating_add(delay);
            }
        }

        let mode = self.update_internal_control();
        if let Some(setpoint) = control.p_setpoint_kw {
            self.p_setpoint = setpoint;
        }
        let load_fraction = control.load_fraction.unwrap_or(1.0);
        if load_fraction == 0.0 {
            return Ok(OFF);
        }
        if load_fraction != 1.0 {
            return Err(self.model_error("can't handle non-integer load fractions".to_owned()));
        }
        Ok(mode)
    }

    /// `ElectricVehicle.update_internal_control` with
    /// `EventBasedLoad.update_internal_control`.
    fn update_internal_control(&mut self) -> usize {
        self.unmet_load_kwh = 0.0;
        let mode = if self.step < self.event_start {
            OFF
        } else if self.step < self.event_end {
            if !self.in_event {
                self.start_event();
            }
            ON
        } else {
            self.end_event();
            OFF
        };
        self.p_setpoint = if self.in_event {
            self.max_power_ctrl
        } else {
            0.0
        };
        mode
    }

    /// `ElectricVehicle.calculate_power_and_heat`.
    fn calculate_power_and_heat(&mut self) -> Result<(), DwellingError> {
        if self.core.mode == OFF {
            self.core.electric_kw = 0.0;
            return Ok(());
        }
        // Charge at the setpoint, or at what fills the battery to its
        // maximum state of charge in this step if that is less.
        let soc_max_power =
            (self.soc_max_ctrl - self.soc) * self.capacity_kwh / self.hours_per_step / EFFICIENCY;
        let ac_power = self.p_setpoint.max(0.0).min(soc_max_power);
        self.core.electric_kw = ac_power;
        let dc_power = ac_power * EFFICIENCY;
        self.next_soc = self.soc + dc_power * self.hours_per_step / self.capacity_kwh;
        if !(-0.001..=1.001).contains(&self.next_soc) {
            return Err(self.model_error(format!(
                "state of charge of {} is out of range",
                self.next_soc
            )));
        }
        self.losses_kw = ac_power - dc_power;
        if self.losses_kw < 0.0 {
            // OCHRE stops here too: a maximum state of charge below the
            // present one asks the vehicle to discharge.
            return Err(self.model_error(format!(
                "a maximum state of charge of {} is below the state of charge of {}",
                self.soc_max_ctrl, self.soc
            )));
        }
        Ok(())
    }

    fn model_error(&self, message: String) -> DwellingError {
        DwellingError::Model {
            equipment: self.core.name.to_string(),
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::round_to_step;

    #[test]
    fn times_round_to_the_nearest_step_with_ties_to_the_even_one() {
        assert_eq!(round_to_step(37 * 60, 900), 2);
        // 3:22:30 lies halfway between steps 13 and 14.
        assert_eq!(round_to_step(3 * 3600 + 22 * 60 + 30, 900), 14);
        // 3:07:30 lies halfway between steps 12 and 13.
        assert_eq!(round_to_step(3 * 3600 + 7 * 60 + 30, 900), 12);
        assert_eq!(round_to_step(-450, 900), 0);
        assert_eq!(round_to_step(-451, 900), -1);
    }
}

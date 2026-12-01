//! An appliance that runs in events: a washing machine, a dryer, a
//! dishwasher, a cooking range. Each run draws a constant power, and a
//! controller can put its start off.
//!
//! Translated from `EventBasedLoad` of OCHRE 0.9.2
//! (`ochre/Equipment/EventBasedLoad.py`, BSD-3-Clause,
//! `licenses/OCHRE-LICENSE`) for events read from the appliance's power
//! schedule, which is how an OCHRE dwelling builds them. Nothing is sampled.

use crate::equipment::{Control, Core, EndUse, EquipmentResult, OFF, ON, ON_OFF};
use crate::error::DwellingError;
use crate::request::{EventLoadSpec, ModelOptions, TimeGrid, ZipChoice};
use crate::schedule::ScheduleTable;
use crate::zip::{ZipData, ZipModel};

/// Stands for OCHRE's `pd.Timestamp.max`: a step no run reaches.
const NEVER: i64 = i64::MAX;

/// One run of the appliance on the time grid.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Event {
    start: i64,
    end: i64,
    /// Mean scheduled power over the run, in kW.
    power: f64,
}

/// `EventBasedLoad.extract_events`: the runs in a schedule. A run is a
/// stretch of steps in which the appliance draws electric or gas power, and
/// its power is the mean electric power over that stretch.
fn extract_events(power_kw: &[f64], gas: Option<&[f64]>) -> Vec<Event> {
    let on = |i: usize| power_kw[i] + gas.map_or(0.0, |g| g[i]) > 0.0;
    let mut events = Vec::new();
    let mut i = 0;
    while i < power_kw.len() {
        if !on(i) {
            i += 1;
            continue;
        }
        let start = i;
        // pandas sums a group with Kahan's compensated summation.
        let (mut sum, mut compensation) = (0.0_f64, 0.0_f64);
        while i < power_kw.len() && on(i) {
            let term = power_kw[i] - compensation;
            let next = sum + term;
            compensation = (next - sum) - term;
            sum = next;
            i += 1;
        }
        #[allow(clippy::cast_precision_loss)]
        let power = sum / (i - start) as f64;
        events.push(Event {
            start: i64::try_from(start).unwrap_or(NEVER),
            end: i64::try_from(i).unwrap_or(NEVER),
            power,
        });
    }
    events
}

/// An appliance that runs in events.
#[derive(Clone, Debug)]
pub struct EventLoad {
    core: Core,
    events: Vec<Event>,
    event_index: usize,
    /// Start of the event in turn, in steps; a delay moves it.
    event_start: i64,
    /// End of the event in turn; a delay moves it with the start.
    event_end: i64,
    in_event: bool,
    p_setpoint: f64,
    step: i64,
    next_step: usize,
    steps: usize,
    sensible_gain_fraction: f64,
    latent_gain_fraction: f64,
    sensible_gain_w: f64,
    latent_gain_w: f64,
    warnings: Vec<String>,
}

impl EventLoad {
    pub fn new(
        spec: &EventLoadSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let column = |unit: &str| -> Result<Option<&[f64]>, DwellingError> {
            let key = format!("{} ({unit})", spec.name);
            match schedule.column(&key) {
                Some(values) if values.len() != time.steps => {
                    Err(DwellingError::Schedule(format!(
                        "column `{key}` has {} values for {} time steps",
                        values.len(),
                        time.steps
                    )))
                }
                other => Ok(other),
            }
        };
        let power_kw = column("kW")?.ok_or_else(|| {
            DwellingError::Schedule(format!(
                "no column `{0} (kW)` for event-based load `{0}`",
                spec.name
            ))
        })?;
        let mut events = extract_events(power_kw, column("therms/hour")?);
        if events.is_empty() {
            // Without events OCHRE adds one at the end of the run, which
            // never starts.
            let end = i64::try_from(time.steps).unwrap_or(NEVER);
            events.push(Event {
                start: end,
                end,
                power: 0.0,
            });
        }
        let zip: Option<ZipData> = match spec.zip {
            ZipChoice::Table => ZipModel::for_equipment(&spec.name),
            ZipChoice::None => None,
            ZipChoice::Custom(model) => Some(model),
        }
        .map(ZipData::from);
        Ok(Self {
            core: Core::new(
                spec.name.clone(),
                EndUse::Other,
                u64::from(time.step_s),
                ON_OFF,
                spec.min_on_s,
                spec.min_off_s,
                zip,
                options.zip_assignment,
            ),
            event_start: events[0].start,
            event_end: events[0].end,
            events,
            event_index: 0,
            in_event: false,
            p_setpoint: 0.0,
            step: 0,
            next_step: 0,
            steps: time.steps,
            sensible_gain_fraction: spec.sensible_gain_fraction,
            latent_gain_fraction: spec.latent_gain_fraction,
            sensible_gain_w: 0.0,
            latent_gain_w: 0.0,
            warnings: Vec::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// Whether a run is under way.
    pub fn in_event(&self) -> bool {
        self.in_event
    }

    /// The run in turn, as (start step, end step, power in kW): the one under
    /// way, or the next to come with any delay applied. `None` once every
    /// run has passed.
    pub fn pending_event(&self) -> Option<(i64, i64, f64)> {
        (self.event_start != NEVER).then(|| {
            let power = if self.in_event {
                self.p_setpoint
            } else {
                self.events[self.event_index].power
            };
            (self.event_start, self.event_end, power)
        })
    }

    /// Seconds the appliance has spent in its mode, counted as OCHRE counts them.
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

    /// `Equipment.update_model` for an event-based load.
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
        self.core.electric_kw = if self.core.mode == ON {
            self.p_setpoint
        } else {
            0.0
        };
        // `Equipment.calculate_power_and_heat`: a share of the power is heat
        // for the zone. A gas appliance reports no gas, so none counts.
        let total_power_w = self.core.electric_kw * 1000.0;
        self.sensible_gain_w = total_power_w * self.sensible_gain_fraction;
        self.latent_gain_w = total_power_w * self.latent_gain_fraction;
        self.core.run_zip(voltage);
        Ok(())
    }

    /// The appliance as the last `update_model` left it.
    /// Sensible and latent heat in W the appliance gives its zone, as the
    /// last `update_model` left them.
    pub fn gains_w(&self) -> (f64, f64) {
        (self.sensible_gain_w, self.latent_gain_w)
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

    /// `EventBasedLoad.end_event`: move on to the next run.
    fn end_event(&mut self) {
        self.in_event = false;
        self.p_setpoint = 0.0;
        self.event_index += 1;
        if self.event_index == self.events.len() {
            // No more runs: stay on the last one and move it out of reach.
            self.event_index -= 1;
            self.events[self.event_index].start = NEVER;
            self.events[self.event_index].end = NEVER;
        }
        self.event_start = self.events[self.event_index].start;
        self.event_end = self.events[self.event_index].end;
    }

    /// `EventBasedLoad.update_external_control`: a delay moves the run in
    /// turn, start and end alike, unless it is already under way.
    fn update_external_control(&mut self, control: &Control) -> Result<usize, DwellingError> {
        if let Some(delay) = control.delay_steps.filter(|steps| *steps > 0) {
            if self.core.mode == ON {
                self.warnings
                    .push("Ignoring delay signal, event has already started.".to_owned());
            } else {
                self.event_end = self.event_end.saturating_add(i64::from(delay));
                self.event_start = self.event_start.saturating_add(i64::from(delay));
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
            return Err(DwellingError::Model {
                equipment: self.core.name.to_string(),
                message: "can't handle non-integer load fractions".to_owned(),
            });
        }
        Ok(mode)
    }

    /// `EventBasedLoad.update_internal_control`.
    fn update_internal_control(&mut self) -> usize {
        if self.step < self.event_start {
            OFF
        } else if self.step < self.event_end {
            if !self.in_event {
                self.in_event = true;
                self.p_setpoint = self.events[self.event_index].power;
            }
            ON
        } else {
            self.end_event();
            OFF
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_are_stretches_of_power_with_their_mean() {
        let events = extract_events(&[0.0, 1.0, 2.0, 0.0, 0.0, 0.5], None);
        assert_eq!(
            events,
            [
                Event {
                    start: 1,
                    end: 3,
                    power: 1.5
                },
                Event {
                    start: 5,
                    end: 6,
                    power: 0.5
                },
            ]
        );
    }

    #[test]
    fn gas_keeps_a_run_going_but_only_electric_power_counts() {
        let events = extract_events(&[1.0, 0.0, 0.0], Some(&[0.0, 0.2, 0.0]));
        assert_eq!(
            events,
            [Event {
                start: 0,
                end: 2,
                power: 0.5
            }]
        );
    }
}

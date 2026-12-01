//! What a strategy is shown before each time step.

use std::sync::Arc;

use serde::Serialize;
use tellegen_dwelling::{Device, Dwelling, EndUse, EquivalentBattery, StepResult};

use crate::scenario::{at, Scenario};

/// The run of an event-based appliance that is under way or next to come.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PendingRun {
    pub start_step: i64,
    pub end_step: i64,
    pub power_kw: f64,
}

/// One device as a strategy sees it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DeviceObservation {
    /// The name a control signal addresses the device by, shared with the
    /// device; `&*name` is the `str`.
    pub name: Arc<str>,
    /// The end use, by which a control signal can address it too.
    pub end_use: EndUse,
    /// Electric power in the step before, in kW; negative when generating.
    pub electric_kw: f64,
    /// Mode in the step before.
    pub mode: &'static str,
    /// The device as a battery, as it stands now, when it stores energy.
    pub storage: Option<EquivalentBattery>,
    /// For an electric vehicle: whether it was parked in the step before.
    pub parked: Option<bool>,
    /// For an event-based appliance: its run under way or next to come.
    pub pending_run: Option<PendingRun>,
}

/// What a strategy is given before it decides for a time step.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Observation {
    /// The time step to decide for, counted from zero.
    pub step: usize,
    /// The number of time steps in the run.
    pub steps: usize,
    /// Length of a time step in seconds.
    pub step_s: u32,
    /// Seconds from midnight to the start of this step.
    pub second_of_day: u32,
    /// Price of energy taken from the grid in this step, per kWh.
    pub import_price: f64,
    /// Price paid for energy fed in during this step, per kWh.
    pub export_price: f64,
    /// Import prices of the steps after this one, as far as the scenario
    /// lets a strategy see.
    pub import_price_ahead: Vec<f64>,
    /// Export prices likewise.
    pub export_price_ahead: Vec<f64>,
    /// Per-unit voltage at the meter in this step; 0 is a dead grid.
    pub voltage_pu: f64,
    /// Power at the meter in the step before, in kW; negative when feeding in.
    pub meter_kw: f64,
    /// Power of the devices that store no energy in the step before, in kW.
    pub inflexible_kw: f64,
    /// Temperature of the living space now, in degrees C, for a dwelling
    /// with an envelope.
    pub indoor_temperature_c: Option<f64>,
    pub devices: Vec<DeviceObservation>,
}

impl Observation {
    /// The observation for the dwelling's next step. `last` is the result of
    /// the step before, absent at the start of a run.
    pub(crate) fn new(scenario: &Scenario, dwelling: &Dwelling, last: Option<&StepResult>) -> Self {
        let time = dwelling.time();
        let step = dwelling.next_step();
        let signals = &scenario.signals;
        let ahead = |series: &[f64]| -> Vec<f64> {
            let end = (step + 1 + signals.price_horizon_steps).min(time.steps);
            (step + 1..end).map(|i| at(series, i, 0.0)).collect()
        };
        let devices = dwelling
            .equipment()
            .iter()
            .enumerate()
            .map(|(i, device)| {
                // The storage view of the present state, after the step
                // before; power and mode as that step left them.
                let now = device.result();
                let before = last.map(|result| &result.equipment[i]);
                DeviceObservation {
                    name: now.name,
                    end_use: now.end_use,
                    electric_kw: before.map_or(0.0, |r| r.electric_kw),
                    mode: before.map_or(now.mode, |r| r.mode),
                    storage: now.storage,
                    parked: match device {
                        Device::ElectricVehicle(vehicle) => Some(vehicle.parked()),
                        _ => None,
                    },
                    pending_run: match device {
                        Device::EventBased(load) => {
                            load.pending_event()
                                .map(|(start_step, end_step, power_kw)| PendingRun {
                                    start_step,
                                    end_step,
                                    power_kw,
                                })
                        }
                        _ => None,
                    },
                }
            })
            .collect();
        #[allow(clippy::cast_possible_truncation)]
        let second_of_day = ((u64::from(time.start_second_of_day)
            + step as u64 * u64::from(time.step_s))
            % 86_400) as u32;
        Self {
            step,
            steps: time.steps,
            step_s: time.step_s,
            second_of_day,
            import_price: at(&signals.import_price, step, 0.0),
            export_price: at(&signals.export_price, step, 0.0),
            import_price_ahead: ahead(&signals.import_price),
            export_price_ahead: ahead(&signals.export_price),
            voltage_pu: at(&signals.voltage_pu, step, 1.0),
            meter_kw: last.map_or(0.0, |result| result.electric_kw),
            inflexible_kw: last.map_or(0.0, StepResult::inflexible_electric_kw),
            indoor_temperature_c: dwelling
                .envelope()
                .map(tellegen_dwelling::envelope::Envelope::indoor_temperature_c),
            devices,
        }
    }
}

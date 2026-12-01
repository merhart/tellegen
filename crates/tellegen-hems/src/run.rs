//! Running a strategy on a scenario.

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;
use tellegen_dwelling::{Control, Dwelling, DwellingError, StepInputs};

use crate::metrics::{Metrics, Tally};
use crate::observe::Observation;
use crate::scenario::{at, Scenario};

/// What a strategy returns for a time step: control signals by device name
/// or by end-use name, in the terms of `tellegen_dwelling::Control`. An empty
/// action leaves every device to its own control.
pub type Action = BTreeMap<String, Control>;

/// A home energy management strategy.
pub trait Controller {
    /// Decide for the time step the observation describes. An error stops
    /// the run and is reported with the step.
    fn decide(&mut self, observation: &Observation) -> Result<Action, String>;
}

/// The strategy that does nothing: every device runs its own control. It is
/// the baseline every other strategy is compared with.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoControl;

impl Controller for NoControl {
    fn decide(&mut self, _: &Observation) -> Result<Action, String> {
        Ok(Action::new())
    }
}

impl<F> Controller for F
where
    F: FnMut(&Observation) -> Result<Action, String>,
{
    fn decide(&mut self, observation: &Observation) -> Result<Action, String> {
        self(observation)
    }
}

/// Why a run stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum BenchError {
    /// The scenario could not be read or is inconsistent.
    Scenario(String),
    /// The dwelling could not be built.
    Dwelling(DwellingError),
    /// The strategy failed, or returned something the bench cannot use.
    Controller { step: usize, message: String },
    /// A device model stopped the run.
    Step { step: usize, error: DwellingError },
}

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BenchError::Scenario(m) => write!(f, "scenario: {m}"),
            BenchError::Dwelling(e) => write!(f, "dwelling: {e}"),
            BenchError::Controller { step, message } => {
                write!(f, "strategy at step {step}: {message}")
            }
            BenchError::Step { step, error } => write!(f, "step {step}: {error}"),
        }
    }
}

impl std::error::Error for BenchError {}

impl BenchError {
    /// The machine readable code a host switches on.
    pub fn code(&self) -> &'static str {
        match self {
            BenchError::Scenario(_) => "scenario",
            BenchError::Dwelling(_) => "dwelling",
            BenchError::Controller { .. } => "controller",
            BenchError::Step { .. } => "step",
        }
    }
}

/// One run: its metrics and the power at the meter in every step.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RunResult {
    pub metrics: Metrics,
    /// Power at the meter per time step, in kW; negative when feeding in.
    pub meter_kw: Vec<f64>,
}

/// A strategy's run beside the uncontrolled one on the same scenario.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Comparison {
    pub scenario: String,
    /// The dwelling left to its devices' own control.
    pub baseline: RunResult,
    /// The dwelling under the strategy.
    pub controlled: RunResult,
}

/// Run `controller` on `scenario`.
pub fn run(scenario: &Scenario, controller: &mut dyn Controller) -> Result<RunResult, BenchError> {
    scenario.validate()?;
    let mut dwelling =
        Dwelling::new(&scenario.dwelling, &scenario.schedule).map_err(BenchError::Dwelling)?;
    // A signal has to name a device or an end use of this dwelling.
    let addresses: Vec<String> = dwelling
        .equipment()
        .iter()
        .flat_map(|device| [device.name().to_owned(), device.end_use().name().to_owned()])
        .collect();
    let signals = &scenario.signals;
    let steps = dwelling.time().steps;
    let mut tally = Tally::new(&dwelling);
    // Comfort is measured against the setpoints of the schedule.
    let setpoint = |column: &str, step: usize| -> Option<f64> {
        scenario
            .schedule
            .column(column)
            .and_then(|values| values.get(step).copied())
    };
    let mut meter_kw = Vec::with_capacity(steps);
    let mut last = None;
    for step in 0..steps {
        let observation = Observation::new(scenario, &dwelling, last.as_ref());
        let action = controller
            .decide(&observation)
            .map_err(|message| BenchError::Controller { step, message })?;
        if let Some(unknown) = action.keys().find(|key| !addresses.contains(key)) {
            return Err(BenchError::Controller {
                step,
                message: format!("`{unknown}` is neither a device nor an end use of this dwelling"),
            });
        }
        let inputs = StepInputs {
            voltage_pu: signals.voltage_pu.get(step).copied(),
            indoor_temperature_c: signals.indoor_temperature_c.get(step).copied(),
            indoor_wet_bulb_temperature_c: signals.indoor_wet_bulb_temperature_c.get(step).copied(),
            control: action,
        };
        let result = dwelling
            .step(&inputs)
            .map_err(|error| BenchError::Step { step, error })?;
        tally.add(
            &result,
            &dwelling,
            at(&signals.import_price, step, 0.0),
            at(&signals.export_price, step, 0.0),
            setpoint("HVAC Heating Setpoint (C)", step),
            setpoint("HVAC Cooling Setpoint (C)", step),
        );
        meter_kw.push(result.electric_kw);
        last = Some(result);
    }
    Ok(RunResult {
        metrics: tally.finish(&dwelling),
        meter_kw,
    })
}

/// Run `controller` on `scenario`, and the uncontrolled dwelling beside it.
pub fn compare(
    scenario: &Scenario,
    controller: &mut dyn Controller,
) -> Result<Comparison, BenchError> {
    Ok(Comparison {
        scenario: scenario.name.clone(),
        baseline: run(scenario, &mut NoControl)?,
        controlled: run(scenario, controller)?,
    })
}

/// [`compare`] for a strategy outside Rust. `scenario` is the JSON of a
/// [`Scenario`]; `decide` takes the JSON of an [`Observation`] and returns the
/// JSON of an action, an object of control signals by device or end-use name.
/// The result is the JSON of a [`Comparison`].
pub fn run_json(
    scenario: &str,
    decide: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<String, BenchError> {
    let scenario = Scenario::from_json(scenario)?;
    let mut controller = |observation: &Observation| -> Result<Action, String> {
        let text = serde_json::to_string(observation).map_err(|e| e.to_string())?;
        let action = decide(&text)?;
        serde_json::from_str(&action).map_err(|e| format!("action is not valid: {e}"))
    };
    let comparison = compare(&scenario, &mut controller)?;
    serde_json::to_string(&comparison).map_err(|e| BenchError::Scenario(e.to_string()))
}

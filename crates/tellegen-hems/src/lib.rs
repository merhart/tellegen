//! A test bench for home energy management strategies.
//!
//! A [`Scenario`] holds a dwelling, its schedules and the signals a strategy
//! reacts to. [`run`] steps the dwelling and asks a [`Controller`] for one
//! decision per time step; [`compare`] also runs the dwelling uncontrolled.
//! The bench, not the strategy, computes the [`Metrics`].
//!
//! The strategy is outside this crate and replaceable. In Rust it implements
//! [`Controller`]. From any other language it is a function from the JSON of
//! an [`Observation`] to the JSON of an action, given to [`run_json`]; that is
//! how a JavaScript or WebAssembly module plugs in.
//!
//! # What a strategy sees and when
//!
//! Before each time step the strategy gets an [`Observation`]: the clock, the
//! prices of the step and as far ahead as the scenario allows, the voltage,
//! and every device with its storage view as it stands now. Meter and device
//! power are those of the step before; the strategy does not see the load of
//! the step it decides for, as a real controller does not. What it returns
//! takes effect in that step.
//!
//! The dwelling models are `tellegen-dwelling`'s translations of OCHRE, with
//! their behavior and control signals as documented there.

mod metrics;
mod observe;
mod run;
mod scenario;

pub use metrics::Metrics;
pub use observe::{DeviceObservation, Observation, PendingRun};
pub use run::{
    compare, run, run_json, Action, BenchError, Comparison, Controller, NoControl, RunResult,
};
pub use scenario::{Scenario, Signals};

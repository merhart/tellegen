//! Residential dwelling load models, stepped in time.
//!
//! A [`Dwelling`] holds the devices behind one meter and advances them one
//! time step at a time. Each step takes the per-unit voltage at the meter and
//! optional control signals, and returns the active and reactive power the
//! dwelling draws, so a power flow can use it as a load that changes with
//! time and a controller can steer it.
//!
//! The library has no clock, no filesystem access and no randomness. Where
//! OCHRE samples, as for a vehicle's parking events, the caller gives the
//! outcome. The same
//! description and schedule table give the same result on one build and
//! platform. Native and WebAssembly values can differ in the last bits, since
//! the platform math libraries round `acos` and `tan` differently.
//!
//! # Provenance
//!
//! The models are translations of OCHRE 0.9.2, the Object-oriented
//! Controllable High-resolution Residential Energy Model
//! (<https://github.com/NREL/OCHRE>, BSD-3-Clause, Copyright (c) 2020 Alliance
//! for Sustainable Energy, LLC; `licenses/OCHRE-LICENSE`), cited per module.
//! OCHRE is not a dependency. It supplies the reference files under
//! `tests/data/ochre`, which `validation/dwelling/make_reference.py` writes
//! from OCHRE runs and the tests compare at every time step.
//!
//! Translated so far: the equipment base (modes, minimum on and off times,
//! the ZIP voltage model), scheduled loads and lighting, the dwelling's
//! update with its handling of a dead grid and of control signals, and the
//! state-space and RC network models ([`model`]) that battery temperature
//! and the envelope are built from, the stratified water tank
//! ([`model::StratifiedWaterModel`]), the electric resistance, heat pump,
//! gas and tankless water heaters with their thermostat and ideal-capacity
//! control, the gas generator and fuel cell, the battery with
//! self-consumption, state of charge limits and capacity fade, the electric
//! vehicle that charges during parking events the caller gives, the PV
//! system behind its inverter, with its power given, and the appliances
//! that run in events read from their schedule. The building envelope
//! ([`envelope`]) and the heating and cooling equipment ([`hvac`]) are
//! translated too; a [`Dwelling`] with an envelope in its description is a
//! whole house, compared with the dwellings OCHRE builds from its sample
//! building files.
//!
//! # For a controller
//!
//! Each step returns, beside every device's power, the devices that store
//! energy as batteries ([`EquivalentBattery`], OCHRE's equivalent battery
//! model) and the power of the rest ([`StepResult::storage`],
//! [`StepResult::inflexible_electric_kw`]). Control goes back as [`Control`]
//! signals by device or end-use name. The crate holds no control strategy.
//!
//! # Where the default follows OCHRE and where you can leave it
//!
//! [`ModelOptions::default`] reproduces OCHRE 0.9.2, including two behaviors a
//! study of voltage dependence has to know about:
//!
//! - The voltage given to a dwelling does not reach its devices
//!   ([`VoltageInput::DwellingOnly`]). Power is independent of voltage, except
//!   that a dead grid switches electric devices off.
//! - Where the ZIP equations do run, real power is scaled with the reactive
//!   coefficients and reactive power with the real ones
//!   ([`ZipAssignment::AsOchre`]).
//!
//! [`VoltageInput::Equipment`] and [`ZipAssignment::Corrected`] change these.
//! Results with either are no longer OCHRE's; [`ModelOptions::is_ochre`] says
//! which kind a run is.
//!
//! # Units
//!
//! Inputs and results keep OCHRE's names and units (kW, kvar, therms/hour)
//! so they can be laid beside OCHRE's output. [`StepResult::power_w`] and
//! [`StepResult::reactive_var`] give the meter power in the watts and var of
//! a PowerIO distribution load.
//!
//! ```
//! use tellegen_dwelling::{Dwelling, DwellingSpec, ScheduleTable, StepInputs};
//!
//! let spec = DwellingSpec::from_json(
//!     r#"{
//!         "time": { "step_s": 60, "steps": 3 },
//!         "equipment": [{ "kind": "scheduled", "name": "MELs" }]
//!     }"#,
//! )?;
//! let mut schedule = ScheduleTable::new();
//! schedule.insert("MELs (kW)", vec![0.2, 0.0, 0.5]);
//!
//! let mut dwelling = Dwelling::new(&spec, &schedule)?;
//! let first = dwelling.step(&StepInputs::default())?;
//! assert_eq!(first.power_w(), 200.0);
//! // MELs have a power factor of 0.8 in OCHRE's ZIP table.
//! assert!((first.reactive_var() - 150.0).abs() < 1e-9);
//! # Ok::<(), tellegen_dwelling::DwellingError>(())
//! ```

pub mod battery;
pub mod dwelling;
pub mod envelope;
pub mod equipment;
pub mod error;
pub mod ev;
pub mod event_load;
pub mod generator;
pub mod hvac;
pub mod model;
pub mod pv;
pub mod request;
pub mod schedule;
pub mod scheduled;
pub mod water_heater;
pub mod zip;

pub use battery::Battery;
pub use dwelling::{Device, Dwelling, StepInputs, StepResult, Warning};
pub use equipment::{Control, EndUse, EquipmentResult, EquivalentBattery, InverterPriority};
pub use error::DwellingError;
pub use ev::ElectricVehicle;
pub use event_load::EventLoad;
pub use generator::{GasGenerator, GasGeneratorSpec, GeneratorEfficiency};
pub use hvac::{
    multispeed_ratings, BackupSpec, Hvac, HvacKind, HvacSpec, MultispeedRatings, TwoSpeedControl,
};
pub use pv::Pv;
pub use request::{
    BatteryEfficiency, BatterySpec, ChargingLevel, DwellingSpec, ElectricResistanceWaterHeaterSpec,
    ElectricVehicleSpec, EquipmentSpec, EventLoadSpec, GasWaterHeaterSpec, HeatPumpWaterHeaterSpec,
    ModelOptions, ParkingEvent, PvSpec, ScheduledLoadSpec, TanklessWaterHeaterSpec, TimeGrid,
    VehicleType, VoltageInput, WaterTankSpec, ZipChoice,
};
pub use schedule::ScheduleTable;
pub use scheduled::ScheduledLoad;
pub use water_heater::{ElectricResistanceWaterHeater, WaterHeater};
pub use zip::{ZipAssignment, ZipModel};

/// The OCHRE release the models are translated from and compared with.
pub const OCHRE_VERSION: &str = "0.9.2";

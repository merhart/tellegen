//! A dwelling: the devices behind one meter, stepped together.
//!
//! Translated from `Dwelling` of OCHRE 0.9.2 (`ochre/Dwelling.py`,
//! BSD-3-Clause, `licenses/OCHRE-LICENSE`): `update_inputs`, `update_model`,
//! `start_sub_update`, `finish_sub_update` and `generate_results`. The
//! envelope, and with it the zone temperatures a dwelling hands to its
//! equipment, is not translated yet.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::battery::Battery;
use crate::equipment::{Control, EndUse, EquipmentResult};
use crate::error::DwellingError;
use crate::ev::ElectricVehicle;
use crate::event_load::EventLoad;
use crate::pv::Pv;
use crate::request::{DwellingSpec, EquipmentSpec, ModelOptions, TimeGrid, VoltageInput};
use crate::schedule::ScheduleTable;
use crate::scheduled::ScheduledLoad;
use crate::water_heater::WaterHeater;

/// Below this net power, in kW, a dwelling without a grid counts as balanced.
const ISLAND_BALANCE_KW: f64 = 0.001;

/// One device of a dwelling.
#[derive(Clone, Debug)]
pub enum Device {
    Scheduled(Box<ScheduledLoad>),
    WaterHeater(Box<WaterHeater>),
    Battery(Box<Battery>),
    ElectricVehicle(Box<ElectricVehicle>),
    Pv(Box<Pv>),
    EventBased(Box<EventLoad>),
}

impl Device {
    fn new(
        spec: &EquipmentSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        match spec {
            EquipmentSpec::Scheduled(spec) => ScheduledLoad::new(spec, time, schedule, options)
                .map(|load| Device::Scheduled(Box::new(load))),
            EquipmentSpec::ElectricResistanceWaterHeater(spec) => {
                WaterHeater::new(spec, time, schedule, options)
                    .map(|heater| Device::WaterHeater(Box::new(heater)))
            }
            EquipmentSpec::HeatPumpWaterHeater(spec) => {
                WaterHeater::new_heat_pump(spec, time, schedule, options)
                    .map(|heater| Device::WaterHeater(Box::new(heater)))
            }
            EquipmentSpec::Battery(spec) => Battery::new(spec, time, schedule, options)
                .map(|battery| Device::Battery(Box::new(battery))),
            EquipmentSpec::ElectricVehicle(spec) => ElectricVehicle::new(spec, time, options)
                .map(|vehicle| Device::ElectricVehicle(Box::new(vehicle))),
            EquipmentSpec::Pv(spec) => {
                Pv::new(spec, time, schedule, options).map(|pv| Device::Pv(Box::new(pv)))
            }
            EquipmentSpec::EventBased(spec) => EventLoad::new(spec, time, schedule, options)
                .map(|load| Device::EventBased(Box::new(load))),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Device::Scheduled(d) => d.name(),
            Device::WaterHeater(d) => d.name(),
            Device::Battery(d) => d.name(),
            Device::ElectricVehicle(d) => d.name(),
            Device::Pv(d) => d.name(),
            Device::EventBased(d) => d.name(),
        }
    }

    pub fn end_use(&self) -> EndUse {
        match self {
            Device::Scheduled(d) => d.end_use(),
            Device::WaterHeater(_) => EndUse::WaterHeating,
            Device::Battery(_) => EndUse::Battery,
            Device::ElectricVehicle(_) => EndUse::Ev,
            Device::Pv(_) => EndUse::Pv,
            Device::EventBased(_) => EndUse::Other,
        }
    }

    pub fn is_electric(&self) -> bool {
        match self {
            Device::Scheduled(d) => d.is_electric(),
            Device::WaterHeater(_)
            | Device::Battery(_)
            | Device::ElectricVehicle(_)
            | Device::Pv(_)
            | Device::EventBased(_) => true,
        }
    }

    pub fn is_gas(&self) -> bool {
        match self {
            Device::Scheduled(d) => d.is_gas(),
            Device::WaterHeater(_)
            | Device::Battery(_)
            | Device::ElectricVehicle(_)
            | Device::Pv(_)
            | Device::EventBased(_) => false,
        }
    }

    /// The device as its last update left it.
    pub fn result(&self) -> EquipmentResult {
        match self {
            Device::Scheduled(d) => d.result(),
            Device::WaterHeater(d) => d.result(),
            Device::Battery(d) => d.result(),
            Device::ElectricVehicle(d) => d.result(),
            Device::Pv(d) => d.result(),
            Device::EventBased(d) => d.result(),
        }
    }

    fn update_inputs(
        &mut self,
        indoor_temperature_c: Option<f64>,
        indoor_wet_bulb_c: Option<f64>,
    ) -> Result<(), DwellingError> {
        match self {
            Device::Scheduled(d) => d.update_inputs(),
            Device::WaterHeater(d) => d.update_inputs(indoor_temperature_c, indoor_wet_bulb_c),
            Device::Battery(d) => d.update_inputs(None, None),
            Device::ElectricVehicle(d) => d.update_inputs(),
            Device::Pv(d) => d.update_inputs(),
            Device::EventBased(d) => d.update_inputs(),
        }
    }

    /// `Simulator.update_results` for the device.
    fn update_results(&mut self) -> Result<(), DwellingError> {
        match self {
            Device::Scheduled(_) | Device::Pv(_) | Device::EventBased(_) => Ok(()),
            Device::WaterHeater(d) => d.update_results(),
            Device::Battery(d) => {
                d.update_results();
                Ok(())
            }
            Device::ElectricVehicle(d) => {
                d.update_results();
                Ok(())
            }
        }
    }

    fn update_model(
        &mut self,
        voltage: f64,
        control: Option<&Control>,
    ) -> Result<(), DwellingError> {
        match self {
            Device::Scheduled(d) => d.update_model(voltage, control),
            Device::WaterHeater(d) => d.update_model(voltage, control),
            Device::Battery(d) => d.update_model(voltage, control),
            Device::ElectricVehicle(d) => d.update_model(voltage, control),
            Device::Pv(d) => d.update_model(voltage, control),
            Device::EventBased(d) => d.update_model(voltage, control),
        }
    }

    fn take_warnings(&mut self) -> Vec<String> {
        match self {
            Device::Scheduled(d) => d.take_warnings(),
            Device::WaterHeater(d) => d.take_warnings(),
            Device::Battery(d) => d.take_warnings(),
            Device::ElectricVehicle(d) => d.take_warnings(),
            Device::Pv(d) => d.take_warnings(),
            Device::EventBased(d) => d.take_warnings(),
        }
    }
}

/// What a host gives a dwelling for one time step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepInputs {
    /// Per-unit voltage at the meter, OCHRE's "Voltage (-)"; 1 when absent.
    /// Zero is a dead grid.
    pub voltage_pu: Option<f64>,
    /// OCHRE's "Indoor Temperature (C)": the air around the devices indoors,
    /// which an OCHRE dwelling takes from its envelope. Until the envelope is
    /// translated the host gives it here, or leaves it out and each device
    /// reads the schedule column `Zone Temperature (C)`.
    pub indoor_temperature_c: Option<f64>,
    /// OCHRE's "Indoor Wet Bulb Temperature (C)", which a heat pump water
    /// heater needs; given the same way, or read from the schedule column
    /// `Zone Wet Bulb Temperature (C)`.
    pub indoor_wet_bulb_temperature_c: Option<f64>,
    /// Control signals by device name or by end-use name ("Lighting",
    /// "Other"). A device takes the signal under its own name, else the one
    /// under its end use.
    pub control: BTreeMap<String, Control>,
}

/// A device model reported something a user should see but could continue.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Warning {
    pub equipment: String,
    pub message: String,
}

/// A dwelling at the end of a time step.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StepResult {
    /// The time step, counted from zero.
    pub step: usize,
    /// OCHRE's "Grid Voltage (-)".
    pub voltage_pu: f64,
    /// OCHRE's "Total Electric Power (kW)".
    pub electric_kw: f64,
    /// OCHRE's "Total Reactive Power (kVAR)".
    pub reactive_kvar: f64,
    /// OCHRE's "Total Gas Power (therms/hour)".
    pub gas_therms_per_hour: f64,
    /// Every device, in the dwelling's order.
    pub equipment: Vec<EquipmentResult>,
    pub warnings: Vec<Warning>,
}

impl StepResult {
    /// Active power drawn at the meter in watts, the unit of a PowerIO
    /// distribution load.
    pub fn power_w(&self) -> f64 {
        self.electric_kw * 1000.0
    }

    /// Reactive power drawn at the meter in var.
    pub fn reactive_var(&self) -> f64 {
        self.reactive_kvar * 1000.0
    }

    fn end_use_sum(&self, end_use: EndUse, value: impl Fn(&EquipmentResult) -> f64) -> f64 {
        self.equipment
            .iter()
            .filter(|e| e.end_use == end_use)
            .fold(0.0, |sum, e| sum + value(e))
    }

    /// The devices that store energy, each as a battery: what a controller
    /// can shift.
    pub fn storage(&self) -> impl Iterator<Item = (&str, &crate::equipment::EquivalentBattery)> {
        self.equipment
            .iter()
            .filter_map(|e| e.storage.as_ref().map(|storage| (e.name.as_str(), storage)))
    }

    /// The electric power of the devices that store no energy, in kW: what a
    /// controller has to take as given.
    pub fn inflexible_electric_kw(&self) -> f64 {
        self.equipment
            .iter()
            .filter(|e| e.storage.is_none())
            .fold(0.0, |sum, e| sum + e.electric_kw)
    }

    /// OCHRE's "<end use> Electric Power (kW)", summed in the dwelling's order.
    pub fn end_use_electric_kw(&self, end_use: EndUse) -> f64 {
        self.end_use_sum(end_use, |e| e.electric_kw)
    }

    /// OCHRE's "<end use> Reactive Power (kVAR)".
    pub fn end_use_reactive_kvar(&self, end_use: EndUse) -> f64 {
        self.end_use_sum(end_use, |e| e.reactive_kvar)
    }

    /// OCHRE's "<end use> Gas Power (therms/hour)".
    pub fn end_use_gas_therms_per_hour(&self, end_use: EndUse) -> f64 {
        self.end_use_sum(end_use, |e| e.gas_therms_per_hour)
    }
}

/// The devices behind one meter, advanced one time step at a time.
#[derive(Clone, Debug)]
pub struct Dwelling {
    name: String,
    time: TimeGrid,
    options: ModelOptions,
    equipment: Vec<Device>,
    /// The next time step to run.
    step: usize,
    voltage: f64,
    /// What each device reads as `current_schedule["Voltage (-)"]` this step.
    device_voltage: Vec<f64>,
    total_p_kw: f64,
    total_q_kvar: f64,
    total_gas_therms_per_hour: f64,
}

impl Dwelling {
    /// Build a dwelling from its description and the schedule table that
    /// holds a column for every scheduled quantity.
    pub fn new(spec: &DwellingSpec, schedule: &ScheduleTable) -> Result<Self, DwellingError> {
        spec.validate()?;
        let mut equipment = spec
            .equipment
            .iter()
            .map(|e| Device::new(e, &spec.time, schedule, &spec.options))
            .collect::<Result<Vec<_>, _>>()?;
        // A battery follows the dwelling's power, so it updates after
        // everything else; the order is otherwise as given.
        equipment.sort_by_key(|device| matches!(device, Device::Battery(_)));
        Ok(Self {
            name: spec.name.clone(),
            time: spec.time,
            options: spec.options,
            device_voltage: vec![1.0; equipment.len()],
            equipment,
            step: 0,
            voltage: 1.0,
            total_p_kw: 0.0,
            total_q_kvar: 0.0,
            total_gas_therms_per_hour: 0.0,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn time(&self) -> TimeGrid {
        self.time
    }

    pub fn options(&self) -> ModelOptions {
        self.options
    }

    pub fn equipment(&self) -> &[Device] {
        &self.equipment
    }

    /// The next time step to run; equal to `time().steps` when the run is over.
    pub fn next_step(&self) -> usize {
        self.step
    }

    /// Advance one time step: OCHRE's `Simulator.update`.
    pub fn step(&mut self, inputs: &StepInputs) -> Result<StepResult, DwellingError> {
        if self.step >= self.time.steps {
            return Err(DwellingError::State(format!(
                "`{}` has run all {} time steps",
                self.name, self.time.steps
            )));
        }
        self.update_inputs(
            inputs.voltage_pu,
            inputs.indoor_temperature_c,
            inputs.indoor_wet_bulb_temperature_c,
        )?;
        self.update_model(&inputs.control)?;
        self.update_results()
    }

    /// `Dwelling.update_inputs`.
    fn update_inputs(
        &mut self,
        voltage_pu: Option<f64>,
        indoor_temperature_c: Option<f64>,
        indoor_wet_bulb_c: Option<f64>,
    ) -> Result<(), DwellingError> {
        self.voltage = voltage_pu.unwrap_or(1.0);
        if self.voltage.is_nan() || self.voltage < 0.0 {
            return Err(DwellingError::InvalidRequest(format!(
                "voltage for `{}` at step {} is {}",
                self.name, self.step, self.voltage
            )));
        }
        // With a dead grid OCHRE first assumes a home generator holds 1 p.u.
        let schedule_voltage = if self.voltage == 0.0 {
            1.0
        } else {
            self.voltage
        };
        let device_voltage = match self.options.voltage_input {
            VoltageInput::DwellingOnly => 1.0,
            VoltageInput::Equipment => schedule_voltage,
        };
        self.device_voltage.fill(device_voltage);
        self.reset_totals();
        for device in &mut self.equipment {
            device.update_inputs(indoor_temperature_c, indoor_wet_bulb_c)?;
        }
        Ok(())
    }

    /// `Dwelling.update_model`.
    fn update_model(&mut self, control: &BTreeMap<String, Control>) -> Result<(), DwellingError> {
        // A signal under an end-use name goes to each device of that end use
        // that has no signal under its own name.
        let mut signals = control.clone();
        for (key, signal) in control {
            for device in &self.equipment {
                if device.end_use().name() == key && !signals.contains_key(device.name()) {
                    signals.insert(device.name().to_owned(), signal.clone());
                }
            }
        }
        self.update_devices(&signals)?;

        if self.voltage > 0.0 || self.total_p_kw.abs() < ISLAND_BALANCE_KW {
            return Ok(());
        }
        // The grid is down and the dwelling cannot balance itself: switch
        // every electric device off and run the models again. Gas-fired
        // devices keep running.
        self.reset_totals();
        for (device, voltage) in self.equipment.iter().zip(&mut self.device_voltage) {
            if device.is_electric() {
                *voltage = 0.0;
            }
        }
        self.update_devices(&signals)
    }

    /// `Simulator.update_model` with `Dwelling.finish_sub_update`.
    fn update_devices(&mut self, signals: &BTreeMap<String, Control>) -> Result<(), DwellingError> {
        let mut pv_power_kw = 0.0;
        for (device, voltage) in self.equipment.iter_mut().zip(&self.device_voltage) {
            if let Device::Battery(battery) = device {
                // `Dwelling.start_sub_update`: the power of the devices
                // updated so far, and that of the PV systems among them.
                battery.set_dwelling_power(self.total_p_kw, pv_power_kw);
            }
            device.update_model(*voltage, signals.get(device.name()))?;
            let result = device.result();
            if matches!(device, Device::Pv(_)) {
                pv_power_kw += result.electric_kw;
            }
            self.total_p_kw += result.electric_kw;
            self.total_q_kvar += result.reactive_kvar;
            self.total_gas_therms_per_hour += result.gas_therms_per_hour;
        }
        Ok(())
    }

    /// `Dwelling.generate_results` and the end of `Simulator.update_results`.
    fn update_results(&mut self) -> Result<StepResult, DwellingError> {
        let mut warnings = Vec::new();
        let mut equipment_results = Vec::with_capacity(self.equipment.len());
        for device in &mut self.equipment {
            // As in OCHRE, a device reports before it advances, so a stored
            // energy in its result is the one at the start of the step.
            equipment_results.push(device.result());
            device.update_results()?;
            let equipment = device.name().to_owned();
            warnings.extend(device.take_warnings().into_iter().map(|message| Warning {
                equipment: equipment.clone(),
                message,
            }));
        }
        let result = StepResult {
            step: self.step,
            voltage_pu: self.voltage,
            electric_kw: self.total_p_kw,
            reactive_kvar: self.total_q_kvar,
            gas_therms_per_hour: self.total_gas_therms_per_hour,
            equipment: equipment_results,
            warnings,
        };
        self.step += 1;
        Ok(result)
    }

    fn reset_totals(&mut self) {
        self.total_p_kw = 0.0;
        self.total_q_kvar = 0.0;
        self.total_gas_therms_per_hour = 0.0;
    }
}

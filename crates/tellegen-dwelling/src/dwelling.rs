//! A dwelling: the devices behind one meter, stepped together.
//!
//! Translated from `Dwelling` of OCHRE 0.9.2 (`ochre/Dwelling.py`,
//! BSD-3-Clause, `licenses/OCHRE-LICENSE`): `update_inputs`, `update_model`,
//! `start_sub_update`, `finish_sub_update` and `generate_results`. A
//! dwelling may hold an envelope: then its devices give their heat to the
//! envelope's zones, the water heater stands in the living space, and
//! heating and cooling equipment acts on it. OCHRE's initialization run
//! before the first time step is not translated.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::battery::Battery;
use crate::envelope::Envelope;
use crate::equipment::{Control, EndUse, EquipmentResult};
use crate::error::DwellingError;
use crate::ev::ElectricVehicle;
use crate::event_load::EventLoad;
use crate::generator::GasGenerator;
use crate::hvac::Hvac;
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
    Hvac(Box<Hvac>),
    Generator(Box<GasGenerator>),
}

impl Device {
    fn new(
        spec: &EquipmentSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
        envelope: Option<&Envelope>,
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
            EquipmentSpec::GasWaterHeater(spec) => {
                WaterHeater::new_gas(spec, time, schedule, options)
                    .map(|heater| Device::WaterHeater(Box::new(heater)))
            }
            EquipmentSpec::TanklessWaterHeater(spec) => {
                WaterHeater::new_tankless(spec, time, schedule, options)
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
            EquipmentSpec::GasGenerator(spec) => GasGenerator::new(spec, time, options)
                .map(|generator| Device::Generator(Box::new(generator))),
            EquipmentSpec::Hvac(spec) => {
                let envelope = envelope.ok_or_else(|| {
                    DwellingError::InvalidRequest(format!(
                        "`{}` needs a dwelling with an envelope",
                        spec.device.name()
                    ))
                })?;
                Hvac::new(spec, time, schedule, envelope, options)
                    .map(|hvac| Device::Hvac(Box::new(hvac)))
            }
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
            Device::Hvac(d) => d.name(),
            Device::Generator(d) => d.name(),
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
            Device::Hvac(d) => d.end_use(),
            Device::Generator(_) => EndUse::GasGenerator,
        }
    }

    pub fn is_electric(&self) -> bool {
        match self {
            Device::Scheduled(d) => d.is_electric(),
            Device::WaterHeater(d) => d.is_electric(),
            Device::Battery(_)
            | Device::ElectricVehicle(_)
            | Device::Pv(_)
            | Device::EventBased(_)
            | Device::Hvac(_)
            | Device::Generator(_) => true,
        }
    }

    pub fn is_gas(&self) -> bool {
        match self {
            Device::Scheduled(d) => d.is_gas(),
            Device::WaterHeater(d) => d.is_gas(),
            Device::Hvac(d) => d.is_gas(),
            Device::Generator(_) => true,
            Device::Battery(_)
            | Device::ElectricVehicle(_)
            | Device::Pv(_)
            | Device::EventBased(_) => false,
        }
    }

    /// Active power in kW, reactive power in kvar and gas in therms per
    /// hour, as the last update left them.
    fn power(&self) -> (f64, f64, f64) {
        match self {
            Device::Scheduled(d) => d.power(),
            Device::WaterHeater(d) => d.power(),
            Device::Battery(d) => d.power(),
            Device::ElectricVehicle(d) => d.power(),
            Device::Pv(d) => d.power(),
            Device::EventBased(d) => d.power(),
            Device::Hvac(d) => d.power(),
            Device::Generator(d) => d.power(),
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
            Device::Hvac(d) => d.result(),
            Device::Generator(d) => d.result(),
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
            Device::Hvac(d) => d.update_inputs(),
            Device::Generator(d) => d.update_inputs(None),
        }
    }

    /// `Simulator.update_results` for the device. Heating and cooling
    /// equipment remembers the indoor temperature before the envelope
    /// advances.
    fn update_results(&mut self, envelope: Option<&Envelope>) -> Result<(), DwellingError> {
        match self {
            Device::Hvac(d) => {
                if let Some(envelope) = envelope {
                    d.update_results(envelope);
                }
                Ok(())
            }
            Device::Scheduled(_) | Device::Pv(_) | Device::EventBased(_) | Device::Generator(_) => {
                Ok(())
            }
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

    /// `Equipment.update_model` for the device, with `add_gains_to_zone`
    /// where the dwelling has an envelope. OCHRE puts every device of a
    /// dwelling in the living space, whatever its name; batteries, vehicles
    /// and PV systems give no heat.
    fn update_model(
        &mut self,
        voltage: f64,
        control: Option<&Control>,
        envelope: Option<&mut Envelope>,
    ) -> Result<(), DwellingError> {
        let (sensible, latent, wall) = match self {
            Device::Scheduled(d) => {
                d.update_model(voltage, control)?;
                let (sensible, latent) = d.gains_w();
                (sensible, latent, 0.0)
            }
            Device::EventBased(d) => {
                d.update_model(voltage, control)?;
                let (sensible, latent) = d.gains_w();
                (sensible, latent, 0.0)
            }
            Device::WaterHeater(d) => {
                d.update_model(voltage, control)?;
                d.zone_gains_w()
            }
            Device::Battery(d) => return d.update_model(voltage, control),
            Device::ElectricVehicle(d) => return d.update_model(voltage, control),
            Device::Pv(d) => return d.update_model(voltage, control),
            Device::Generator(d) => return d.update_model(voltage, control),
            Device::Hvac(d) => {
                let envelope = envelope.ok_or_else(|| {
                    DwellingError::State(format!("`{}` has no envelope", d.name()))
                })?;
                return d.update_model(envelope, voltage, control);
            }
        };
        if let Some(envelope) = envelope {
            envelope.add_indoor_gains(sensible, latent, wall);
        }
        Ok(())
    }

    fn take_warnings(&mut self) -> Vec<String> {
        match self {
            Device::Scheduled(d) => d.take_warnings(),
            Device::WaterHeater(d) => d.take_warnings(),
            Device::Battery(d) => d.take_warnings(),
            Device::ElectricVehicle(d) => d.take_warnings(),
            Device::Pv(d) => d.take_warnings(),
            Device::EventBased(d) => d.take_warnings(),
            Device::Hvac(d) => d.take_warnings(),
            Device::Generator(d) => d.take_warnings(),
        }
    }
}

/// What a host gives a dwelling for one time step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepInputs {
    /// Per-unit voltage at the meter, OCHRE's "Voltage (-)"; 1 when absent.
    /// Zero is a dead grid.
    pub voltage_pu: Option<f64>,
    /// OCHRE's "Indoor Temperature (C)": the air around the devices indoors.
    /// A dwelling with an envelope takes it from there and ignores this
    /// one. Without an envelope the host gives it here, or leaves it out
    /// and each device reads the schedule column `Zone Temperature (C)`.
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
    /// OCHRE's "Temperature - Indoor (C)" at the end of the step, for a
    /// dwelling with an envelope.
    pub indoor_temperature_c: Option<f64>,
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
            .filter_map(|e| e.storage.as_ref().map(|storage| (&*e.name, storage)))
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
    envelope: Option<Envelope>,
    /// Whether a device reads the wet bulb temperature around it.
    needs_wet_bulb: bool,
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
        let envelope = spec
            .envelope
            .as_ref()
            .map(|envelope| Envelope::new(envelope, &spec.time, schedule))
            .transpose()?;
        let mut equipment = spec
            .equipment
            .iter()
            .map(|e| Device::new(e, &spec.time, schedule, &spec.options, envelope.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        // Heating and cooling with ideal capacity updates after the other
        // devices, and batteries and generators, which follow the dwelling's
        // power, after everything else; the order is otherwise as given.
        equipment.sort_by_key(|device| match device {
            Device::Battery(_) | Device::Generator(_) => 2,
            Device::Hvac(hvac) if hvac.use_ideal_capacity() => 1,
            _ => 0,
        });
        Ok(Self {
            name: spec.name.clone(),
            time: spec.time,
            options: spec.options,
            device_voltage: vec![1.0; equipment.len()],
            needs_wet_bulb: equipment.iter().any(
                |device| matches!(device, Device::WaterHeater(heater) if heater.heat_pump_cop().is_some()),
            ),
            equipment,
            envelope,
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

    /// The building around the devices, when the dwelling has one.
    pub fn envelope(&self) -> Option<&Envelope> {
        self.envelope.as_ref()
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
        // `Dwelling.update_inputs` hands the zone's temperatures to the
        // devices that use them.
        let (indoor_temperature_c, indoor_wet_bulb_c) = match &self.envelope {
            Some(envelope) => (
                Some(envelope.indoor_temperature_c()),
                // Only a heat pump water heater reads the wet bulb, and the
                // envelope works it out when asked.
                if self.needs_wet_bulb {
                    envelope.indoor_wet_bulb_c()?
                } else {
                    None
                },
            ),
            None => (indoor_temperature_c, indoor_wet_bulb_c),
        };
        for device in &mut self.equipment {
            device.update_inputs(indoor_temperature_c, indoor_wet_bulb_c)?;
        }
        // The envelope is the last of OCHRE's sub-simulators.
        if let Some(envelope) = &mut self.envelope {
            envelope.update_inputs()?;
        }
        Ok(())
    }

    /// `Dwelling.update_model`.
    fn update_model(&mut self, control: &BTreeMap<String, Control>) -> Result<(), DwellingError> {
        self.update_devices(control)?;

        if self.voltage > 0.0 || self.total_p_kw.abs() < ISLAND_BALANCE_KW {
            return Ok(());
        }
        // The grid is down and the dwelling cannot balance itself: switch
        // every electric device off and run the models again. Gas-fired
        // devices keep running.
        self.reset_totals();
        if let Some(envelope) = &mut self.envelope {
            envelope.reset_equipment_gains();
        }
        for (device, voltage) in self.equipment.iter().zip(&mut self.device_voltage) {
            if device.is_electric() {
                *voltage = 0.0;
            }
        }
        self.update_devices(control)
    }

    /// `Simulator.update_model` with `Dwelling.finish_sub_update`. A device
    /// takes the signal under its own name; without one, the signal under
    /// the name of its end use.
    fn update_devices(&mut self, signals: &BTreeMap<String, Control>) -> Result<(), DwellingError> {
        let mut pv_power_kw = 0.0;
        for (device, voltage) in self.equipment.iter_mut().zip(&self.device_voltage) {
            if let Device::Battery(battery) = device {
                // `Dwelling.start_sub_update`: the power of the devices
                // updated so far, and that of the PV systems among them.
                battery.set_dwelling_power(self.total_p_kw, pv_power_kw);
            }
            if let Device::Generator(generator) = device {
                generator.set_dwelling_power(self.total_p_kw);
            }
            let signal = if signals.is_empty() {
                None
            } else {
                signals
                    .get(device.name())
                    .or_else(|| signals.get(device.end_use().name()))
            };
            device.update_model(*voltage, signal, self.envelope.as_mut())?;
            let (electric_kw, reactive_kvar, gas_therms_per_hour) = device.power();
            if matches!(device, Device::Pv(_)) {
                pv_power_kw += electric_kw;
            }
            self.total_p_kw += electric_kw;
            self.total_q_kvar += reactive_kvar;
            self.total_gas_therms_per_hour += gas_therms_per_hour;
        }
        if let Some(envelope) = &mut self.envelope {
            envelope.update_model();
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
            device.update_results(self.envelope.as_ref())?;
            let raised = device.take_warnings();
            if !raised.is_empty() {
                let equipment = device.name().to_owned();
                warnings.extend(raised.into_iter().map(|message| Warning {
                    equipment: equipment.clone(),
                    message,
                }));
            }
        }
        if let Some(envelope) = &mut self.envelope {
            envelope.update_results()?;
            warnings.extend(envelope.take_warnings().into_iter().map(|message| Warning {
                equipment: "Envelope".to_owned(),
                message,
            }));
        }
        let result = StepResult {
            step: self.step,
            indoor_temperature_c: self.envelope.as_ref().map(Envelope::indoor_temperature_c),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A host may step dwellings on worker threads and read them from
    /// others; shared schedule columns and names must not take that away.
    #[test]
    fn a_dwelling_can_be_sent_to_and_shared_between_threads() {
        fn sent_and_shared<T: Send + Sync>() {}
        sent_and_shared::<Dwelling>();
        sent_and_shared::<StepResult>();
        sent_and_shared::<ScheduleTable>();
    }
}

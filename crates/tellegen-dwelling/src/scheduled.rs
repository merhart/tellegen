//! A device whose power follows a schedule: plug loads, lighting,
//! refrigerators, pumps.
//!
//! Translated from `ScheduledLoad` and `LightingLoad` of OCHRE 0.9.2
//! (`ochre/Equipment/ScheduledLoad.py`, BSD-3-Clause, `licenses/OCHRE-LICENSE`)
//! and from `ScheduledEV` (`ochre/Equipment/EV.py`), which is a scheduled
//! load counted under the end use "EV".

use crate::equipment::{Control, Core, EndUse, EquipmentResult, OFF, ON, ON_OFF};
use crate::error::DwellingError;
use crate::request::{ModelOptions, ScheduledLoadSpec, TimeGrid, ZipChoice};
use crate::schedule::ScheduleTable;
use crate::zip::{ZipData, ZipModel};

/// Above this electric power OCHRE warns, in kW.
const HIGH_ELECTRIC_KW: f64 = 20.0;
/// Above this electric power OCHRE stops, in kW.
const MAX_ELECTRIC_KW: f64 = 40.0;
/// Above this gas power OCHRE warns, in therms/hour.
/// OCHRE's `kwh_to_therms`, to the digit its unit conversion returns.
const KWH_TO_THERMS: f64 = 0.034121411564883755;
const HIGH_GAS_THERMS_PER_HOUR: f64 = 0.5;
/// Above this gas power OCHRE stops, in therms/hour.
const MAX_GAS_THERMS_PER_HOUR: f64 = 1.0;

/// A scheduled load. Its power comes from the schedule columns
/// `<name> (kW)` and `<name> (therms/hour)`; either may be absent, and the
/// device is electric or gas-fired according to which exist.
#[derive(Clone, Debug)]
pub struct ScheduledLoad {
    core: Core,
    power_kw: Option<Vec<f64>>,
    gas_therms_per_hour: Option<Vec<f64>>,
    /// OCHRE's `p_set_point`. It keeps its value between steps, so a "P
    /// Setpoint" given to a device without an electric schedule stays.
    p_set_point: f64,
    /// OCHRE's `gas_set_point`, kept between steps the same way.
    gas_set_point: f64,
    /// The schedule row of the step in progress.
    row: usize,
    /// The row the next `update_inputs` reads; each call moves it on, as
    /// OCHRE's schedule iterator does.
    next_row: usize,
    steps: usize,
    sensible_gain_fraction: f64,
    latent_gain_fraction: f64,
    sensible_gain_w: f64,
    latent_gain_w: f64,
    warnings: Vec<String>,
}

impl ScheduledLoad {
    pub fn new(
        spec: &ScheduledLoadSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let column = |unit: &str| -> Result<Option<Vec<f64>>, DwellingError> {
            let key = format!("{} ({unit})", spec.name);
            match schedule.column(&key) {
                None => Ok(None),
                Some(values) if values.len() == time.steps => Ok(Some(values.to_vec())),
                Some(values) => Err(DwellingError::Schedule(format!(
                    "column `{key}` has {} values for {} time steps",
                    values.len(),
                    time.steps
                ))),
            }
        };
        let power_kw = column("kW")?;
        let gas_therms_per_hour = column("therms/hour")?;
        if power_kw.is_none() && gas_therms_per_hour.is_none() {
            return Err(DwellingError::Schedule(format!(
                "no column `{0} (kW)` or `{0} (therms/hour)` for scheduled load `{0}`",
                spec.name
            )));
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
                spec.end_use,
                u64::from(time.step_s),
                ON_OFF,
                spec.min_on_s,
                spec.min_off_s,
                zip,
                options.zip_assignment,
            ),
            power_kw,
            gas_therms_per_hour,
            p_set_point: 0.0,
            gas_set_point: 0.0,
            row: 0,
            next_row: 0,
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

    pub fn end_use(&self) -> EndUse {
        self.core.end_use
    }

    /// Whether the device has an electric schedule.
    pub fn is_electric(&self) -> bool {
        self.power_kw.is_some()
    }

    /// Whether the device has a gas schedule.
    pub fn is_gas(&self) -> bool {
        self.gas_therms_per_hour.is_some()
    }

    /// Seconds the device has spent in its mode, counted as OCHRE counts them.
    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
    }

    /// How often the device entered the named mode ("On" or "Off").
    pub fn mode_cycles(&self, mode: &str) -> Option<u32> {
        ON_OFF
            .iter()
            .position(|m| *m == mode)
            .map(|i| self.core.mode_cycles[i])
    }

    /// `Simulator.update_inputs`: read the schedule row of the next time step.
    pub fn update_inputs(&mut self) -> Result<(), DwellingError> {
        if self.next_row >= self.steps {
            return Err(DwellingError::State(format!(
                "`{}` is past the last of its {} time steps",
                self.core.name, self.steps
            )));
        }
        self.row = self.next_row;
        self.next_row += 1;
        Ok(())
    }

    /// `Equipment.update_model`: choose the mode, then the power, then apply
    /// the voltage model. `voltage` is what OCHRE reads from the device's
    /// `current_schedule["Voltage (-)"]`, 1 when absent. It may run more than
    /// once in a time step, as it does when a dwelling loses its grid.
    pub fn update_model(
        &mut self,
        voltage: f64,
        control: Option<&Control>,
    ) -> Result<(), DwellingError> {
        let mode = match control.filter(|c| !c.is_empty()) {
            Some(control) => self.update_external_control(control)?,
            None => self.update_internal_control()?,
        };
        self.core.set_mode(Some(mode), voltage);
        self.calculate_power();
        // `Equipment.calculate_power_and_heat`: a share of the power, before
        // the voltage model, is heat for the zone.
        let total_power_w =
            (self.core.electric_kw + self.core.gas_therms_per_hour / KWH_TO_THERMS) * 1000.0;
        self.sensible_gain_w = total_power_w * self.sensible_gain_fraction;
        self.latent_gain_w = total_power_w * self.latent_gain_fraction;
        self.core.run_zip(voltage);
        Ok(())
    }

    /// Sensible and latent heat in W the device gives its zone, as the last
    /// `update_model` left them.
    pub fn gains_w(&self) -> (f64, f64) {
        (self.sensible_gain_w, self.latent_gain_w)
    }

    /// The device as the last `update_model` left it.
    pub fn result(&self) -> EquipmentResult {
        self.core.result()
    }

    /// Warnings raised since the last call, oldest first.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    fn update_internal_control(&mut self) -> Result<usize, DwellingError> {
        if let Some(power) = &self.power_kw {
            self.p_set_point = power[self.row];
            if self.p_set_point.abs() > HIGH_ELECTRIC_KW {
                self.warnings.push(format!(
                    "High electric power warning: {} kW.",
                    self.p_set_point
                ));
                if self.p_set_point.abs() > MAX_ELECTRIC_KW {
                    return Err(self.model_error(format!(
                        "electric power is too large: {} kW.",
                        self.p_set_point
                    )));
                }
            }
        }
        if let Some(gas) = &self.gas_therms_per_hour {
            self.gas_set_point = gas[self.row];
            if self.gas_set_point.abs() > HIGH_GAS_THERMS_PER_HOUR {
                self.warnings.push(format!(
                    "High gas power warning: {} therms/hour.",
                    self.gas_set_point
                ));
                if self.gas_set_point.abs() > MAX_GAS_THERMS_PER_HOUR {
                    return Err(self.model_error(format!(
                        "gas power is too large: {} therms/hour.",
                        self.gas_set_point
                    )));
                }
            }
        }
        Ok(self.mode_for_set_points())
    }

    fn update_external_control(&mut self, control: &Control) -> Result<usize, DwellingError> {
        self.update_internal_control()?;
        if let Some(load_fraction) = control.load_fraction {
            self.p_set_point *= load_fraction;
            self.gas_set_point *= load_fraction;
        }
        if let Some(p_set_point) = control.p_setpoint_kw {
            self.p_set_point = p_set_point;
        }
        if let Some(gas_set_point) = control.gas_setpoint_therms_per_hour {
            self.gas_set_point = gas_set_point;
        }
        Ok(self.mode_for_set_points())
    }

    fn mode_for_set_points(&self) -> usize {
        if self.p_set_point + self.gas_set_point != 0.0 {
            ON
        } else {
            OFF
        }
    }

    fn calculate_power(&mut self) {
        let on = self.core.mode == ON;
        self.core.electric_kw = if on && self.is_electric() {
            self.p_set_point
        } else {
            0.0
        };
        self.core.gas_therms_per_hour = if on && self.is_gas() {
            self.gas_set_point
        } else {
            0.0
        };
    }

    fn model_error(&self, message: String) -> DwellingError {
        DwellingError::Model {
            equipment: self.core.name.clone(),
            message,
        }
    }
}

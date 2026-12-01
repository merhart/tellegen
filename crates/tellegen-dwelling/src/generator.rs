//! A gas generator or fuel cell: it follows the dwelling's net power or a
//! setpoint from outside, and burns gas for what it generates.
//!
//! Translated from `Generator`, `GasGenerator` and `GasFuelCell` of OCHRE
//! 0.9.2 (`ochre/Equipment/Generator.py`, BSD-3-Clause,
//! `licenses/OCHRE-LICENSE`). The defaults are those of OCHRE's
//! `Gas Generator/default_parameters.csv` and `efficiency_curve.csv`.

use serde::{Deserialize, Serialize};

use crate::equipment::{Control, Core, EndUse, EquipmentResult, OFF, ON, ON_OFF};
use crate::error::DwellingError;
use crate::request::{ModelOptions, TimeGrid, ZipChoice};
use crate::water_heater::zip_data;

/// OCHRE's `kwh_to_therms`, to the digit its unit conversion returns.
const KWH_TO_THERMS: f64 = 0.034121411564883755;

/// How a generator's efficiency follows its power: OCHRE's
/// `efficiency_type`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum GeneratorEfficiency {
    /// The rated efficiency at every power.
    #[default]
    Constant,
    /// The rated efficiency times a ratio interpolated between points of
    /// (power over capacity, efficiency ratio), which must cover 0 to 1.
    /// OCHRE's fuel cell uses `[(0, 0), (0.5, 1), (1, 1)]`.
    Curve(Vec<(f64, f64)>),
    /// OCHRE's "quadratic" type. OCHRE caps the result at 0.001 where it
    /// means to keep it above, so a generator of this type burns a thousand
    /// times the gas its curve gives; the crate does as OCHRE does.
    Quadratic,
}

impl GeneratorEfficiency {
    /// OCHRE's `efficiency_curve.csv`.
    pub fn default_curve() -> Self {
        GeneratorEfficiency::Curve(vec![(0.0, 0.0), (0.5, 1.0), (1.0, 1.0)])
    }
}

fn default_name() -> String {
    "Gas Generator".to_owned()
}

fn default_capacity_kw() -> f64 {
    6.0
}

fn default_efficiency() -> f64 {
    0.95
}

fn default_ramp_rate() -> Option<f64> {
    Some(0.1)
}

/// A gas generator, in the names of OCHRE's parameter file. With the name
/// "Gas Fuel Cell" and [`GeneratorEfficiency::default_curve`] it is OCHRE's
/// `GasFuelCell`. It has no schedule. OCHRE's code reads the columns
/// `Gas Generator Electric Power (kW)` and `Gas Generator Max Import` and
/// `Export Limit (kW)`, but OCHRE passes a generator only `net_power`, so
/// they never arrive: a generator runs in self-consumption or by a
/// `p_setpoint_kw` signal, and its limits come from here or from signals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GasGeneratorSpec {
    /// The equipment name, which selects the ZIP table row.
    #[serde(default = "default_name")]
    pub name: String,
    /// `capacity`: the most it generates, in kW.
    #[serde(default = "default_capacity_kw")]
    pub capacity_kw: f64,
    /// `capacity_min`: the least it generates while it runs, in kW.
    #[serde(default)]
    pub capacity_min_kw: Option<f64>,
    /// `ramp_rate`: how fast its generation may rise, in kW per minute.
    #[serde(default = "default_ramp_rate")]
    pub ramp_rate_kw_per_min: Option<f64>,
    /// `efficiency`: electricity per heat of the gas burned, at rating.
    #[serde(default = "default_efficiency")]
    pub efficiency: f64,
    #[serde(default)]
    pub efficiency_type: GeneratorEfficiency,
    /// `self_consumption_mode`: follow the dwelling's net power instead of
    /// the schedule.
    #[serde(default)]
    pub self_consumption_mode: bool,
    /// `import_limit` and `export_limit` of the dwelling in kW, for
    /// self-consumption.
    #[serde(default)]
    pub import_limit_kw: f64,
    #[serde(default)]
    pub export_limit_kw: f64,
    #[serde(default)]
    pub zip: ZipChoice,
    /// OCHRE's "Gas Generator Minimum On Time", in seconds.
    #[serde(default)]
    pub min_on_s: u64,
    /// OCHRE's "Gas Generator Minimum Off Time", in seconds.
    #[serde(default)]
    pub min_off_s: u64,
}

impl Default for GasGeneratorSpec {
    fn default() -> Self {
        Self {
            name: default_name(),
            capacity_kw: default_capacity_kw(),
            capacity_min_kw: None,
            ramp_rate_kw_per_min: default_ramp_rate(),
            efficiency: default_efficiency(),
            efficiency_type: GeneratorEfficiency::Constant,
            self_consumption_mode: false,
            import_limit_kw: 0.0,
            export_limit_kw: 0.0,
            zip: ZipChoice::Table,
            min_on_s: 0,
            min_off_s: 0,
        }
    }
}

impl GasGeneratorSpec {
    /// OCHRE's `GasFuelCell` with its defaults.
    pub fn fuel_cell() -> Self {
        Self {
            name: "Gas Fuel Cell".to_owned(),
            efficiency_type: GeneratorEfficiency::default_curve(),
            ..Self::default()
        }
    }
}

/// A gas generator or fuel cell.
#[derive(Clone, Debug)]
pub struct GasGenerator {
    core: Core,
    step_s: f64,
    capacity: f64,
    capacity_min: Option<f64>,
    ramp_rate: Option<f64>,
    efficiency_rated: f64,
    efficiency_type: GeneratorEfficiency,
    self_consumption_mode: bool,
    import_limit: f64,
    export_limit: f64,
    power_setpoint: f64,
    power_input: f64,
    efficiency: f64,
    sensible_gain_w: f64,
    /// OCHRE's `net_power`: the dwelling's power without the generator.
    net_power: Option<f64>,
    next_row: usize,
    steps: usize,
    warnings: Vec<String>,
}

impl GasGenerator {
    pub fn new(
        spec: &GasGeneratorSpec,
        time: &TimeGrid,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let invalid =
            |message: String| DwellingError::InvalidRequest(format!("`{}`: {message}", spec.name));
        if let GeneratorEfficiency::Curve(points) = &spec.efficiency_type {
            let rising = points.windows(2).all(|pair| pair[0].0 < pair[1].0);
            let covers = points.first().is_some_and(|p| p.0 <= 0.0)
                && points.last().is_some_and(|p| p.0 >= 1.0);
            if points.len() < 2 || !rising || !covers {
                return Err(invalid(
                    "an efficiency curve needs points with rising capacity ratios from 0 to 1"
                        .to_owned(),
                ));
            }
        }
        Ok(Self {
            core: Core::new(
                spec.name.clone(),
                EndUse::GasGenerator,
                u64::from(time.step_s),
                ON_OFF,
                spec.min_on_s,
                spec.min_off_s,
                zip_data(spec.zip, &spec.name),
                options.zip_assignment,
            ),
            step_s: f64::from(time.step_s),
            capacity: spec.capacity_kw,
            capacity_min: spec.capacity_min_kw,
            ramp_rate: spec.ramp_rate_kw_per_min,
            efficiency_rated: spec.efficiency,
            efficiency_type: spec.efficiency_type.clone(),
            self_consumption_mode: spec.self_consumption_mode,
            import_limit: spec.import_limit_kw,
            export_limit: spec.export_limit_kw,
            power_setpoint: 0.0,
            power_input: 0.0,
            efficiency: 0.0,
            sensible_gain_w: 0.0,
            net_power: None,
            next_row: 0,
            steps: time.steps,
            warnings: Vec::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// OCHRE's "Gas Generator Setpoint (kW)": the power asked of it,
    /// negative to generate.
    pub fn power_setpoint_kw(&self) -> f64 {
        self.power_setpoint
    }

    /// OCHRE's "Gas Generator Efficiency (-)" in the step; 0 while off.
    pub fn efficiency(&self) -> f64 {
        self.efficiency
    }

    /// The heat of the gas burned, in kW, as a negative power.
    pub fn power_input_kw(&self) -> f64 {
        self.power_input
    }

    /// The generator's losses in W. OCHRE gives a generator no zone, so
    /// they warm nothing.
    pub fn sensible_gain_w(&self) -> f64 {
        self.sensible_gain_w
    }

    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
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

    /// `Simulator.update_inputs`: move to the next time step. `net_power_kw`
    /// is OCHRE's schedule input `net_power`, the dwelling's power without
    /// the generator, when the host knows it already.
    pub fn update_inputs(&mut self, net_power_kw: Option<f64>) -> Result<(), DwellingError> {
        if self.next_row >= self.steps {
            return Err(DwellingError::State(format!(
                "`{}` is past the last of its {} time steps",
                self.core.name, self.steps
            )));
        }
        self.next_row += 1;
        self.net_power = net_power_kw;
        Ok(())
    }

    /// `Dwelling.start_sub_update`: the dwelling's power without the
    /// generator, kept for the step once given.
    pub fn set_dwelling_power(&mut self, net_power_kw: f64) {
        self.net_power.get_or_insert(net_power_kw);
    }

    /// `Equipment.update_model` for a generator. It may run more than once
    /// in a time step, as it does when a dwelling loses its grid.
    pub fn update_model(
        &mut self,
        voltage: f64,
        control: Option<&Control>,
    ) -> Result<(), DwellingError> {
        let mode = match control.filter(|c| !c.is_empty()) {
            Some(control) => self.update_external_control(control),
            None => self.update_internal_control(),
        };
        self.core.set_mode(Some(mode), voltage);
        self.calculate_power_and_heat()?;
        self.core.run_zip(voltage);
        Ok(())
    }

    fn update_external_control(&mut self, control: &Control) -> usize {
        if let Some(mode) = control.self_consumption_mode {
            self.self_consumption_mode = mode;
        }
        if let Some(limit) = control.max_import_limit_kw {
            self.import_limit = limit;
        }
        if let Some(limit) = control.max_export_limit_kw {
            self.export_limit = limit;
        }
        // A setpoint overrides self-consumption.
        if let Some(setpoint) = control.p_setpoint_kw {
            self.power_setpoint = setpoint;
            return if setpoint != 0.0 { ON } else { OFF };
        }
        self.update_internal_control()
    }

    fn update_internal_control(&mut self) -> usize {
        if self.self_consumption_mode {
            match self.net_power {
                Some(net_power) => {
                    let desired = net_power.min(self.import_limit).max(-self.export_limit);
                    self.power_setpoint = desired - net_power;
                }
                None => {
                    self.warnings
                        .push("Cannot run Self-Consumption control without net power".to_owned());
                    self.power_setpoint = 0.0;
                }
            }
        } else {
            // OCHRE reads a power schedule here, but a generator's schedule
            // never holds one: it is left to rest.
            self.power_setpoint = 0.0;
        }
        if self.power_setpoint != 0.0 {
            ON
        } else {
            OFF
        }
    }

    /// `Generator.get_power_limits`: the most it may generate, as a negative
    /// power, held back by the ramp rate from the power of the step before;
    /// and the least, which is zero or its minimum operating power.
    fn power_limits(&self) -> (f64, f64) {
        let mut min_power = -self.capacity;
        if let Some(ramp_rate) = self.ramp_rate {
            if self.core.electric_kw <= 0.0 {
                let minutes = self.step_s / 60.0;
                min_power = min_power.max(self.core.electric_kw - ramp_rate * minutes);
            }
        }
        let mut max_power = self.capacity_min.map_or(0.0, |minimum| -minimum);
        if max_power < min_power {
            // Rare: take the power closest to zero.
            if max_power.abs() < min_power.abs() {
                min_power = max_power;
            } else {
                max_power = min_power;
            }
        }
        (min_power, max_power)
    }

    /// `Generator.calculate_efficiency` at the generator's power.
    fn calculate_efficiency(&self) -> Result<f64, DwellingError> {
        let electric_kw = self.core.electric_kw;
        if electric_kw == 0.0 {
            return Ok(0.0);
        }
        let capacity_ratio = electric_kw.abs() / self.capacity;
        Ok(match &self.efficiency_type {
            GeneratorEfficiency::Constant => self.efficiency_rated,
            GeneratorEfficiency::Curve(points) => {
                // Linear between the points, as SciPy's `interp1d`.
                let above = points
                    .partition_point(|point| point.0 < capacity_ratio)
                    .max(1);
                let (Some(low), Some(high)) = (points.get(above - 1), points.get(above)) else {
                    return Err(DwellingError::Model {
                        equipment: self.core.name.to_string(),
                        message: format!(
                            "a capacity ratio of {capacity_ratio} is beyond the efficiency curve"
                        ),
                    });
                };
                let slope = (high.1 - low.1) / (high.0 - low.0);
                self.efficiency_rated * (slope * (capacity_ratio - low.0) + low.1)
            }
            GeneratorEfficiency::Quadratic => {
                let efficiency = self.efficiency_rated
                    * (-0.5 * capacity_ratio.powf(2.0) + 1.5 * capacity_ratio);
                // As OCHRE has it.
                efficiency.min(0.001)
            }
        })
    }

    fn calculate_power_and_heat(&mut self) -> Result<(), DwellingError> {
        if self.core.mode == OFF {
            self.core.electric_kw = 0.0;
        } else {
            let (min_power, max_power) = self.power_limits();
            self.core.electric_kw = self.power_setpoint.max(min_power).min(max_power);
        }
        self.efficiency = self.calculate_efficiency()?;
        if !(0.0..=1.0).contains(&self.efficiency) {
            return Err(DwellingError::Model {
                equipment: self.core.name.to_string(),
                message: format!("an efficiency of {} is out of range", self.efficiency),
            });
        }
        self.power_input = if self.core.electric_kw < 0.0 {
            self.core.electric_kw / self.efficiency
        } else {
            self.core.electric_kw * self.efficiency
        };
        self.core.gas_therms_per_hour = -self.power_input * KWH_TO_THERMS;
        self.core.reactive_kvar = 0.0;
        // The losses, which would be heat for a zone.
        self.sensible_gain_w = (self.core.electric_kw - self.power_input) * 1000.0;
        Ok(())
    }
}

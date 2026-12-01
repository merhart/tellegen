//! A home battery: charge and discharge by schedule, by self-consumption of
//! the dwelling's net power or by an external setpoint, with a state of
//! charge, an efficiency that depends on power, and capacity fade.
//!
//! Translated from `Generator` and `Battery` of OCHRE 0.9.2
//! (`ochre/Equipment/Generator.py`, `ochre/Equipment/Battery.py`,
//! BSD-3-Clause, `licenses/OCHRE-LICENSE`). The cycle counting of the
//! degradation step is a translation of `extract_cycles` of the `rainflow`
//! package 3.3.0 (<https://github.com/iamlikeme/rainflow>, MIT, Copyright (c)
//! 2018 Piotr Janiszewski; `licenses/rainflow-LICENSE`), which implements
//! ASTM E1049-85. Gas generators and the
//! curve and quadratic efficiency types are not translated.

use crate::equipment::{
    Control, Core, EndUse, EquipmentResult, EquivalentBattery, OFF, ON, ON_OFF,
};
use crate::error::DwellingError;
use crate::model::rc::RcModel;
use crate::request::{BatteryEfficiency, BatterySpec, ModelOptions, TimeGrid, ZipChoice};
use crate::schedule::ScheduleTable;
use crate::zip::{ZipData, ZipModel};

/// Open-circuit cell voltage and negative-electrode potential by state of
/// charge: OCHRE's `Battery/degradation_curves.csv`, columns `SOC`, `V_oc`,
/// `U_neg`.
const CURVES: [(f64, f64, f64); 11] = [
    (0.0, 3.0, 1.2868),
    (0.1, 3.4679, 0.242),
    (0.2, 3.5394, 0.1818),
    (0.3, 3.595, 0.1488),
    (0.4, 3.6453, 0.1297),
    (0.5, 3.6876, 0.123),
    (0.6, 3.7469, 0.1181),
    (0.7, 3.84, 0.1061),
    (0.8, 3.9521, 0.0925),
    (0.9, 4.0668, 0.0876),
    (1.0, 4.1934, 0.0859),
];

const KELVIN: f64 = 273.15;
const SECONDS_PER_DAY: u64 = 86_400;

/// Linear interpolation over [`CURVES`] as `scipy.interpolate.interp1d`
/// computes it, held at the end values outside the table.
fn curve(soc: f64, value: impl Fn(&(f64, f64, f64)) -> f64) -> f64 {
    let last = CURVES.len() - 1;
    if soc < CURVES[0].0 {
        return value(&CURVES[0]);
    }
    if soc > CURVES[last].0 {
        return value(&CURVES[last]);
    }
    // `searchsorted` from the left, clipped so both neighbors exist.
    let hi = CURVES
        .iter()
        .position(|row| row.0 >= soc)
        .unwrap_or(last)
        .clamp(1, last);
    let lo = hi - 1;
    let slope = (value(&CURVES[hi]) - value(&CURVES[lo])) / (CURVES[hi].0 - CURVES[lo].0);
    slope * (soc - CURVES[lo].0) + value(&CURVES[lo])
}

fn v_oc(soc: f64) -> f64 {
    curve(soc, |row| row.1)
}

fn u_neg(soc: f64) -> f64 {
    curve(soc, |row| row.2)
}

/// One counted cycle: range, count (1 or 0.5) and the indices it spans.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cycle {
    pub range: f64,
    pub count: f64,
    pub start: usize,
    pub end: usize,
}

/// `rainflow.reversals`: the points where the series turns, with its first
/// and last point.
fn reversals(series: &[f64]) -> Vec<(usize, f64)> {
    let mut points = Vec::new();
    if series.len() < 2 {
        return points;
    }
    let mut x = series[1];
    let mut d_last = x - series[0];
    points.push((0, series[0]));
    let mut last_index = None;
    let mut x_next = x;
    for (index, value) in series.iter().enumerate().skip(2) {
        // The package numbers the remaining points from 1.
        let index = index - 1;
        x_next = *value;
        last_index = Some(index);
        if x_next == x {
            continue;
        }
        let d_next = x_next - x;
        if d_last * d_next < 0.0 {
            points.push((index, x));
        }
        x = x_next;
        d_last = d_next;
    }
    match last_index {
        None => points.push((1, x)),
        Some(index) => points.push((index + 1, x_next)),
    }
    points
}

/// `rainflow.extract_cycles`.
pub(crate) fn extract_cycles(series: &[f64]) -> Vec<Cycle> {
    let cycle = |a: (usize, f64), b: (usize, f64), count: f64| Cycle {
        range: (a.1 - b.1).abs(),
        count,
        start: a.0,
        end: b.0,
    };
    let mut cycles = Vec::new();
    let mut points: Vec<(usize, f64)> = Vec::new();
    for point in reversals(series) {
        points.push(point);
        while points.len() >= 3 {
            let n = points.len();
            let x = (points[n - 1].1 - points[n - 2].1).abs();
            let y = (points[n - 2].1 - points[n - 3].1).abs();
            if x < y {
                break;
            }
            if n == 3 {
                // Y holds the starting point: half a cycle.
                cycles.push(cycle(points[0], points[1], 0.5));
                points.remove(0);
            } else {
                cycles.push(cycle(points[n - 3], points[n - 2], 1.0));
                let last = points[n - 1];
                points.truncate(n - 3);
                points.push(last);
            }
        }
    }
    while points.len() > 1 {
        cycles.push(cycle(points[0], points[1], 0.5));
        points.remove(0);
    }
    cycles
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let n = values.len() as f64;
    values.sum::<f64>() / n
}

/// The schedule columns a battery reads.
#[derive(Clone, Debug)]
struct Columns {
    power: Option<Vec<f64>>,
    soc: Option<Vec<f64>>,
    min_soc: Option<Vec<f64>>,
    max_soc: Option<Vec<f64>>,
    import_limit: Option<Vec<f64>>,
    export_limit: Option<Vec<f64>>,
}

/// The schedule values of the step in progress, which a control signal may
/// replace.
#[derive(Clone, Copy, Debug, Default)]
struct Row {
    power: Option<f64>,
    soc: Option<f64>,
    min_soc: Option<f64>,
    max_soc: Option<f64>,
    import_limit: Option<f64>,
    export_limit: Option<f64>,
    /// OCHRE's `net_power`: the dwelling's power without the battery.
    net_power: Option<f64>,
    /// OCHRE's `pv_power`.
    pv_power: Option<f64>,
}

/// A battery.
#[derive(Clone, Debug)]
pub struct Battery {
    core: Core,
    step_s: u64,
    start_second_of_day: u64,
    time_res_hours: f64,
    /// Maximum charge and discharge power in kW.
    capacity_kw: f64,
    capacity_rated_kwh: f64,
    /// The capacity now: nominal, scaled with temperature.
    capacity_kwh: f64,
    /// The rated capacity less what degradation has taken.
    capacity_nominal_kwh: f64,
    soc: f64,
    next_soc: f64,
    soc_max: f64,
    soc_min: f64,
    soc_max_ctrl: f64,
    soc_min_ctrl: f64,
    /// Self-discharge per hour.
    discharge_rate: f64,
    efficiency_type: BatteryEfficiency,
    efficiency_rated: f64,
    efficiency_charge: f64,
    efficiency_inverter: f64,
    efficiency: f64,
    n_series: f64,
    r_internal: f64,
    self_consumption_mode: bool,
    charge_solar_only: bool,
    import_limit: f64,
    export_limit: f64,
    power_setpoint: f64,
    power_input: f64,
    sensible_gain_w: f64,
    thermal: Option<RcModel>,
    degradation: Option<[f64; 3]>,
    /// State of charge and temperature at every model update since the last
    /// degradation step.
    degradation_data: Vec<(f64, f64)>,
    schedule: Columns,
    row: Row,
    /// The time step in progress.
    step: usize,
    next_step: usize,
    steps: usize,
    warnings: Vec<String>,
}

impl Battery {
    pub fn new(
        spec: &BatterySpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let column = |key: &str| -> Result<Option<Vec<f64>>, DwellingError> {
            match schedule.column(key) {
                None => Ok(None),
                Some(values) if values.len() == time.steps => Ok(Some(values.to_vec())),
                Some(values) => Err(DwellingError::Schedule(format!(
                    "column `{key}` has {} values for {} time steps",
                    values.len(),
                    time.steps
                ))),
            }
        };
        let step_s = f64::from(time.step_s);
        // Pack voltage and resistance from the number of cells in series and
        // in parallel; the count need not be whole.
        let capacity_cell = spec.ah_cell * spec.v_cell / 1000.0;
        let n_cells = spec.capacity_kwh / capacity_cell;
        let n_series = spec.initial_voltage_v / spec.v_cell;
        let n_parallel = n_cells / n_series;
        let r_internal = spec.r_cell_ohm * n_series / n_parallel;

        let thermal = match spec.thermal_model_initial_temperature_c {
            Some(initial) => {
                let mut model = RcModel::new(
                    &crate::model::rc::RcParameters {
                        capacitances: vec![("BATT".to_owned(), spec.thermal_c_j_per_k)],
                        resistances: vec![(
                            "BATT".to_owned(),
                            "AMB".to_owned(),
                            spec.thermal_r_k_per_w,
                        )],
                        external_nodes: vec!["AMB".to_owned()],
                        ..crate::model::rc::RcParameters::default()
                    },
                    step_s,
                )?;
                model.state_space_mut().set_states(&[initial]);
                Some(model)
            }
            None => None,
        };
        let zip: Option<ZipData> = match spec.zip {
            ZipChoice::Table => ZipModel::for_equipment(&spec.name),
            ZipChoice::None => None,
            ZipChoice::Custom(model) => Some(model),
        }
        .map(ZipData::from);
        Ok(Self {
            core: Core::new(
                spec.name.clone(),
                EndUse::Battery,
                u64::from(time.step_s),
                ON_OFF,
                spec.min_on_s,
                spec.min_off_s,
                zip,
                options.zip_assignment,
            ),
            step_s: u64::from(time.step_s),
            start_second_of_day: u64::from(time.start_second_of_day),
            time_res_hours: step_s / 3600.0,
            capacity_kw: spec.capacity_kw,
            capacity_rated_kwh: spec.capacity_kwh,
            capacity_kwh: spec.capacity_kwh,
            capacity_nominal_kwh: spec.capacity_kwh,
            soc: spec.soc_init,
            next_soc: spec.soc_init,
            soc_max: spec.soc_max,
            soc_min: spec.soc_min,
            soc_max_ctrl: spec.soc_max,
            soc_min_ctrl: spec.soc_min,
            discharge_rate: spec.discharge_pct_per_day / 100.0 / 24.0,
            efficiency_type: spec.efficiency_type,
            efficiency_rated: spec.efficiency,
            efficiency_charge: spec.efficiency_charge,
            efficiency_inverter: spec.efficiency_inverter,
            efficiency: 0.0,
            n_series,
            r_internal,
            self_consumption_mode: spec.self_consumption_mode,
            charge_solar_only: spec.charge_solar_only,
            import_limit: spec.import_limit_kw,
            export_limit: spec.export_limit_kw,
            power_setpoint: 0.0,
            power_input: 0.0,
            sensible_gain_w: 0.0,
            thermal,
            degradation: spec.enable_degradation.then_some([0.0; 3]),
            degradation_data: Vec::new(),
            schedule: Columns {
                power: column("Battery Electric Power (kW)")?,
                soc: column("Battery SOC (-)")?,
                min_soc: column("Battery Min SOC (-)")?,
                max_soc: column("Battery Max SOC (-)")?,
                import_limit: column("Battery Max Import Limit (kW)")?,
                export_limit: column("Battery Max Export Limit (kW)")?,
            },
            row: Row::default(),
            step: 0,
            next_step: 0,
            steps: time.steps,
            warnings: Vec::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// "Battery SOC (-)" at the start of the time step in progress, which is
    /// what OCHRE reports for the step.
    pub fn soc(&self) -> f64 {
        self.soc
    }

    /// The state of charge the last `update_model` computed for the end of
    /// the step.
    pub fn next_soc(&self) -> f64 {
        self.next_soc
    }

    /// "Battery Setpoint (kW)": the power asked of the battery, positive when
    /// charging.
    pub fn power_setpoint_kw(&self) -> f64 {
        self.power_setpoint
    }

    /// "Battery Efficiency (-)" of the last update.
    pub fn efficiency(&self) -> f64 {
        self.efficiency
    }

    /// Power into the cells in kW, after losses; negative when discharging.
    pub fn power_input_kw(&self) -> f64 {
        self.power_input
    }

    /// The battery's losses in W.
    pub fn sensible_gain_w(&self) -> f64 {
        self.sensible_gain_w
    }

    /// "Battery Actual Capacity (kWh)".
    pub fn capacity_kwh(&self) -> f64 {
        self.capacity_kwh
    }

    /// "Battery Nominal Capacity (kWh)".
    pub fn capacity_nominal_kwh(&self) -> f64 {
        self.capacity_nominal_kwh
    }

    /// "Battery Degradation State Q1" to "Q3", when degradation is modeled.
    pub fn degradation_states(&self) -> Option<[f64; 3]> {
        self.degradation
    }

    /// "Battery Temperature (C)", when the thermal model is enabled.
    pub fn temperature_c(&self) -> Option<f64> {
        self.thermal.as_ref().map(|m| m.state_space().states()[0])
    }

    /// Seconds the battery has spent in its mode, counted as OCHRE counts them.
    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
    }

    /// `Battery.update_inputs`: read the schedule row of the next time step.
    /// `net_power_kw` and `pv_power_kw` are OCHRE's `net_power` and
    /// `pv_power` schedule inputs; a dwelling leaves them out and gives its
    /// own with [`Battery::set_dwelling_power`].
    pub fn update_inputs(
        &mut self,
        net_power_kw: Option<f64>,
        pv_power_kw: Option<f64>,
    ) -> Result<(), DwellingError> {
        if self.next_step >= self.steps {
            return Err(DwellingError::State(format!(
                "`{}` is past the last of its {} time steps",
                self.core.name, self.steps
            )));
        }
        self.step = self.next_step;
        self.next_step += 1;
        let at = |column: &Option<Vec<f64>>| column.as_ref().map(|values| values[self.step]);
        self.row = Row {
            power: at(&self.schedule.power),
            soc: at(&self.schedule.soc),
            min_soc: at(&self.schedule.min_soc),
            max_soc: at(&self.schedule.max_soc),
            import_limit: at(&self.schedule.import_limit),
            export_limit: at(&self.schedule.export_limit),
            net_power: net_power_kw,
            pv_power: pv_power_kw,
        };
        Ok(())
    }

    /// `Dwelling.start_sub_update`: the dwelling's power without the battery
    /// and its PV power, kept for the step once given.
    pub fn set_dwelling_power(&mut self, net_power_kw: f64, pv_power_kw: f64) {
        self.row.net_power.get_or_insert(net_power_kw);
        self.row.pv_power.get_or_insert(pv_power_kw);
    }

    /// `Equipment.update_model` for a battery.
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
        // OCHRE hands the thermal model its inputs under names it does not
        // look up, so the model runs with an ambient temperature and a heat
        // input of zero.
        if let Some(thermal) = &mut self.thermal {
            thermal.state_space_mut().update_model(&[]);
        }
        self.core.run_zip(voltage);
        Ok(())
    }

    /// `Battery.update_results`: the next state of charge becomes the state
    /// of charge.
    pub fn update_results(&mut self) {
        if let Some(thermal) = &mut self.thermal {
            thermal.state_space_mut().update_results();
        }
        self.soc = self.next_soc;
    }

    /// The battery as the last `update_model` left it.
    pub fn result(&self) -> EquipmentResult {
        EquipmentResult {
            storage: Some(self.equivalent_battery()),
            ..self.core.result()
        }
    }

    /// `Battery.make_equivalent_battery_model`: the battery in the common
    /// terms of a flexible device. The power limits account for the energy
    /// left to the state of charge limits in one time step.
    pub fn equivalent_battery(&self) -> EquivalentBattery {
        let (max_discharge, max_charge) = self.power_limits();
        EquivalentBattery {
            energy_kwh: self.soc * self.capacity_kwh,
            min_energy_kwh: 0.0,
            max_energy_kwh: self.capacity_kwh,
            max_power_kw: max_charge,
            efficiency: self.calculate_efficiency(max_charge, true),
            baseline_power_kw: self.discharge_rate * self.capacity_kwh,
            max_discharge_power_kw: Some(max_discharge),
            discharge_efficiency: Some(self.calculate_efficiency(max_discharge, true)),
        }
    }

    /// Warnings raised since the last call, oldest first.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    fn mode_for_setpoint(&self) -> usize {
        if self.power_setpoint == 0.0 {
            OFF
        } else {
            ON
        }
    }

    /// `Battery.update_external_control` and `Generator.update_external_control`.
    fn update_external_control(&mut self, control: &Control) -> usize {
        if let Some(min_soc) = control.min_soc {
            if self.row.min_soc.is_some() {
                self.row.min_soc = Some(min_soc);
            } else {
                self.soc_min_ctrl = min_soc;
            }
        }
        if let Some(max_soc) = control.max_soc {
            if self.row.max_soc.is_some() {
                self.row.max_soc = Some(max_soc);
            } else {
                self.soc_max_ctrl = max_soc;
            }
        }
        // A power setpoint overrides a state of charge target.
        if let (Some(soc), None) = (control.soc, control.p_setpoint_kw) {
            self.power_setpoint = self.setpoint_from_soc(soc);
            return self.mode_for_setpoint();
        }
        if let Some(mode) = control.self_consumption_mode {
            self.self_consumption_mode = mode;
        }
        if let Some(limit) = control.max_import_limit_kw {
            if self.row.import_limit.is_some() {
                self.row.import_limit = Some(limit);
            } else {
                self.import_limit = limit;
            }
        }
        if let Some(limit) = control.max_export_limit_kw {
            if self.row.export_limit.is_some() {
                self.row.export_limit = Some(limit);
            } else {
                self.export_limit = limit;
            }
        }
        // A power setpoint also overrides self-consumption; the state of
        // charge and power limits still apply when the power is computed.
        if let Some(setpoint) = control.p_setpoint_kw {
            if self.row.power.is_some() {
                self.row.power = Some(setpoint);
            }
            self.power_setpoint = setpoint;
            return self.mode_for_setpoint();
        }
        self.update_internal_control()
    }

    /// `Battery.get_setpoint_from_soc`: the AC power that reaches a state of
    /// charge by the end of the step.
    fn setpoint_from_soc(&self, soc: f64) -> f64 {
        let power_dc = (soc - self.soc) * self.capacity_kwh / self.time_res_hours;
        let efficiency = self.calculate_efficiency(power_dc, false);
        if power_dc > 0.0 {
            power_dc / efficiency
        } else {
            power_dc * efficiency
        }
    }

    /// `Generator.update_internal_control` and `Battery.update_internal_control`.
    fn update_internal_control(&mut self) -> usize {
        if let Some(limit) = self.row.import_limit {
            self.import_limit = limit;
        }
        if let Some(limit) = self.row.export_limit {
            self.export_limit = limit;
        }
        if self.self_consumption_mode {
            if let Some(net_power) = self.row.net_power {
                // Bring the dwelling's net power inside its import and
                // export limits.
                let desired = net_power.min(self.import_limit).max(-self.export_limit);
                self.power_setpoint = desired - net_power;
            } else {
                self.warnings
                    .push("Cannot run Self-Consumption control without net power".to_owned());
                self.power_setpoint = 0.0;
            }
        } else {
            self.power_setpoint = self.row.power.unwrap_or(0.0);
        }

        if let Some(min_soc) = self.row.min_soc {
            self.soc_min_ctrl = min_soc;
        }
        if let Some(max_soc) = self.row.max_soc {
            self.soc_max_ctrl = max_soc;
        }
        if self.self_consumption_mode {
            if self.power_setpoint > 0.0 {
                let max_power = self.setpoint_from_soc(self.soc_max_ctrl);
                self.power_setpoint = self.power_setpoint.min(max_power);
            } else if self.power_setpoint < 0.0 {
                let min_power = self.setpoint_from_soc(self.soc_min_ctrl);
                self.power_setpoint = self.power_setpoint.max(min_power);
            }
        } else if let (Some(soc), None) = (self.row.soc, self.row.power) {
            // A state of charge schedule, when there is no power schedule.
            self.power_setpoint = self.setpoint_from_soc(soc);
        }

        if self.charge_solar_only && self.power_setpoint > 0.0 {
            if let Some(pv_power) = self.row.pv_power {
                self.power_setpoint = self.power_setpoint.min(-pv_power);
            } else {
                self.warnings
                    .push("Cannot charge without PV power defined".to_owned());
                self.power_setpoint = 0.0;
            }
        }

        if self.power_setpoint > 0.0 && self.soc >= self.soc_max {
            self.power_setpoint = 0.0;
        }
        if self.power_setpoint < 0.0 && self.soc <= self.soc_min {
            self.power_setpoint = 0.0;
        }
        self.mode_for_setpoint()
    }

    /// `Battery.calculate_efficiency`: inverter efficiency times the pack's,
    /// which follows from the voltage drop over its internal resistance.
    /// `electric_kw` is AC power when `is_output_power`, else DC power.
    fn calculate_efficiency(&self, mut electric_kw: f64, is_output_power: bool) -> f64 {
        let internal = match self.efficiency_type {
            BatteryEfficiency::Advanced => {
                let voc = v_oc(self.soc) * self.n_series;
                let v = if is_output_power {
                    electric_kw *= self.efficiency_inverter;
                    voc / 2.0
                        + ((voc / 2.0).powi(2) + (electric_kw * 1000.0) * self.r_internal).sqrt()
                } else {
                    voc + (electric_kw * 1000.0 / voc) * self.r_internal
                };
                if electric_kw <= 0.0 {
                    v / voc
                } else {
                    voc / v
                }
            }
            BatteryEfficiency::Constant => {
                if electric_kw < 0.0 {
                    self.efficiency_rated
                } else {
                    self.efficiency_charge
                }
            }
        };
        internal * self.efficiency_inverter
    }

    /// `Battery.get_power_limits`: the most the battery can discharge
    /// (negative) and charge in this step, in kW AC, given its capacity and
    /// the energy left to its state of charge limits.
    fn power_limits(&self) -> (f64, f64) {
        let (max_discharge, max_charge) = (-self.capacity_kw, self.capacity_kw);

        let max_charge_dc = (self.soc_max - self.soc) * self.capacity_kwh / self.time_res_hours;
        let efficiency = self.calculate_efficiency(max_charge_dc.min(max_charge), false);
        let max_charge = (max_charge_dc / efficiency).min(max_charge);

        let max_discharge_dc = (self.soc - self.soc_min) * self.capacity_kwh / self.time_res_hours;
        let efficiency =
            self.calculate_efficiency(-max_discharge_dc.min(-max_discharge * 1.1), false);
        let max_discharge = -(max_discharge_dc * efficiency).min(-max_discharge);

        (max_discharge, max_charge)
    }

    /// `Battery.calculate_power_and_heat` with `Generator.calculate_power_and_heat`.
    fn calculate_power_and_heat(&mut self) -> Result<(), DwellingError> {
        // The degradation step runs once a day, at midnight.
        let second_of_day =
            (self.start_second_of_day + self.step as u64 * self.step_s) % SECONDS_PER_DAY;
        if self.degradation.is_some() && second_of_day == 0 {
            self.calculate_degradation()?;
        }

        // Capacity follows the battery's temperature.
        self.capacity_kwh = match self.temperature_c() {
            Some(temperature) => {
                const D0_REF: f64 = 1.001;
                const T_REF: f64 = 298.15;
                const R: f64 = 8.31446;
                const E_AD1: f64 = 4126.0;
                const E_AD2: f64 = 9.752e6;
                let inverse = 1.0 / (temperature + KELVIN) - 1.0 / T_REF;
                let d0 = D0_REF * (-E_AD1 / R * inverse + -E_AD2 / R * inverse.powi(2)).exp();
                self.capacity_nominal_kwh * d0
            }
            None => self.capacity_nominal_kwh,
        };

        if self.core.mode == OFF {
            self.core.electric_kw = 0.0;
        } else {
            let (min_power, max_power) = self.power_limits();
            self.core.electric_kw = self.power_setpoint.max(min_power).min(max_power);
        }
        self.efficiency = self.calculate_efficiency(self.core.electric_kw, true);
        if !(0.0..=1.0).contains(&self.efficiency) {
            return Err(
                self.model_error(format!("efficiency of {} is out of range", self.efficiency))
            );
        }
        self.power_input = if self.core.electric_kw < 0.0 {
            self.core.electric_kw / self.efficiency
        } else {
            self.core.electric_kw * self.efficiency
        };
        self.sensible_gain_w = (self.core.electric_kw - self.power_input) * 1000.0;
        if self.sensible_gain_w < 0.0 {
            return Err(
                self.model_error(format!("losses of {} W are negative", self.sensible_gain_w))
            );
        }

        let self_discharge = self.discharge_rate * self.time_res_hours;
        self.next_soc =
            self.soc + self.power_input * self.time_res_hours / self.capacity_kwh - self_discharge;
        if self.next_soc > self.soc_max + 0.001 || self.next_soc < self.soc_min - 0.001 {
            return Err(self.model_error(format!(
                "state of charge of {} leaves its limits of {} to {}",
                self.next_soc, self.soc_min, self.soc_max
            )));
        }

        if self.degradation.is_some() {
            self.degradation_data
                .push((self.soc, self.temperature_c().unwrap_or(25.0)));
        }
        Ok(())
    }

    /// `Battery.calculate_degradation`: capacity lost since the last step to
    /// calendar aging, cycling and the initial break-in, from the state of
    /// charge and temperature history. OCHRE cites section 3.A of Smith et
    /// al., "Life prediction model for grid-connected Li-ion battery energy
    /// storage system", American Control Conference, 2017.
    fn calculate_degradation(&mut self) -> Result<(), DwellingError> {
        if self.degradation_data.len() <= 1 {
            return Ok(());
        }
        const T_REF: f64 = 298.15;
        const V_REF: f64 = 3.7;
        const U_REF: f64 = 0.08;
        const F: f64 = 96485.0;
        const R: f64 = 8.314;
        const E_AB1: f64 = 35392.0;
        const E_AB2: f64 = -42800.0;
        const E_AB3: f64 = 42800.0;
        const B0: f64 = 1.0;
        const B1_REF: f64 = 3.503e-3;
        const B2_REF: f64 = 1.541e-5;
        const B3_REF: f64 = -2.805e-2;
        const ALPHA_B1: f64 = -1.0;
        const ALPHA_B3: f64 = 0.0066;
        const BETA_B1: f64 = 2.157;
        const GAMMA_B1: f64 = 2.472;
        const TAU_B3: f64 = 5.0;
        const THETA: f64 = -0.135;

        let soc: Vec<f64> = self
            .degradation_data
            .iter()
            .map(|(soc, _)| soc.clamp(0.0, 1.0))
            .collect();
        let temp: Vec<f64> = self
            .degradation_data
            .iter()
            .map(|(_, t)| t + KELVIN)
            .collect();
        let cycles = extract_cycles(&soc);
        #[allow(clippy::cast_precision_loss)]
        let deg_time = soc.len() as f64 * self.step_s as f64 / 3600.0 / 24.0;
        let max_dod = cycles.iter().map(|c| c.range).fold(f64::NAN, f64::max);

        let each = |f: &dyn Fn(usize) -> f64| mean((0..soc.len()).map(f));
        let b1_tfl =
            |i: usize| (ALPHA_B1 * F / R * (u_neg(soc[i]) / temp[i] - U_REF / T_REF)).exp();
        let b3_tfl = |i: usize| (ALPHA_B3 * F / R * (v_oc(soc[i]) / temp[i] - V_REF / T_REF)).exp();
        let b1_arr = |i: usize| (-E_AB1 / R * (1.0 / temp[i] - 1.0 / T_REF)).exp();
        let b3_arr = |i: usize| (-E_AB3 / R * (1.0 / temp[i] - 1.0 / T_REF)).exp();

        let b1 =
            B1_REF * (each(&|i| b1_tfl(i) * b1_arr(i)) * (GAMMA_B1 * max_dod.powf(BETA_B1)).exp());
        let b2 = if max_dod > 0.0 {
            let sum_of_squares: f64 = cycles
                .iter()
                .map(|c| {
                    let avg_temp = mean(temp[c.start..c.end].iter().copied());
                    let b2_arr = (-E_AB2 / R * (1.0 / avg_temp - 1.0 / T_REF)).exp();
                    (b2_arr * c.count).powi(2)
                })
                .sum();
            B2_REF * sum_of_squares.sqrt() / deg_time
        } else {
            0.0
        };
        let b3 = B3_REF * each(&|i| b3_tfl(i) * b3_arr(i)) * (1.0 - THETA * max_dod);

        let [mut q1, mut q2, mut q3] = self.degradation.unwrap_or_default();
        q1 += deg_time * b1 * 0.5 * (q1 / b1).max(1.0).powi(-1);
        q2 += deg_time * b2;
        // The break-in term only falls, toward `b3`.
        q3 += deg_time / TAU_B3 * (b3 - q3).min(0.0);
        q3 = q3.max(b3);
        self.degradation = Some([q1, q2, q3]);

        let total = q1 + q2 + q3;
        if total >= 1.0 {
            return Err(self.model_error("degraded beyond useful life.".to_owned()));
        }
        if total >= 0.7 {
            self.warnings
                .push("Degraded beyond useful life.".to_owned());
        }
        self.capacity_nominal_kwh = self.capacity_rated_kwh * (B0 - total);
        self.degradation_data.clear();
        Ok(())
    }

    fn model_error(&self, message: String) -> DwellingError {
        DwellingError::Model {
            equipment: self.core.name.clone(),
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_hold_their_end_values_and_pass_through_their_points() {
        assert_eq!(v_oc(-0.2), 3.0);
        assert_eq!(v_oc(1.5), 4.1934);
        assert!((v_oc(0.5) - 3.6876).abs() < 1e-15);
        assert!((u_neg(0.25) - (0.1818 + 0.1488) / 2.0).abs() < 1e-15);
    }

    #[test]
    fn a_rise_and_fall_counts_as_two_half_cycles() {
        let cycles = extract_cycles(&[0.2, 0.5, 0.8, 0.4]);
        assert_eq!(cycles.len(), 2);
        assert!((cycles[0].range - 0.6).abs() < 1e-15);
        assert_eq!(cycles[0].count, 0.5);
        assert_eq!((cycles[0].start, cycles[0].end), (0, 2));
        assert_eq!((cycles[1].start, cycles[1].end), (2, 3));
    }

    #[test]
    fn a_flat_series_is_one_half_cycle_of_no_range() {
        let cycles = extract_cycles(&[0.5, 0.5, 0.5]);
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].range, 0.0);
    }
}

//! What a run is judged by. The bench computes these, not the strategy.

use serde::Serialize;
use tellegen_dwelling::{Device, Dwelling, EndUse, StepResult};

/// The outcome of a run in numbers.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Metrics {
    /// Energy taken from the grid, in kWh.
    pub import_kwh: f64,
    /// Energy fed into the grid, in kWh.
    pub export_kwh: f64,
    /// Import at its price less export at its price.
    pub cost: f64,
    /// Highest power taken from the grid in a time step, in kW.
    pub peak_import_kw: f64,
    /// Highest power fed into the grid in a time step, in kW.
    pub peak_export_kw: f64,
    /// Gas the dwelling burned, in therms. It has no price in `cost`.
    pub gas_therms: f64,
    /// Energy the PV systems generated, in kWh.
    pub pv_generation_kwh: f64,
    /// Share of the PV generation used on site: generation less export, over
    /// generation. Absent without PV generation.
    pub self_consumption: Option<f64>,
    /// Share of the site's consumption met on site: generation less export,
    /// over import plus generation less export. Absent without consumption.
    pub self_sufficiency: Option<f64>,
    /// Heat that fixtures asked of a water heater and did not get because
    /// its outlet was too cold, in kWh.
    pub unmet_hot_water_kwh: f64,
    /// Charge electric vehicles lacked on arrival beyond empty, in kWh.
    pub unmet_ev_charge_kwh: f64,
    /// How far and how long the living space was colder than the heating
    /// setpoint of the schedule, in kelvin hours. A strategy that lowers
    /// the setpoint is measured against the schedule's, not its own. Zero
    /// for a dwelling without an envelope or without such a setpoint.
    pub cold_degree_hours: f64,
    /// The same above the cooling setpoint of the schedule.
    pub warm_degree_hours: f64,
    /// Energy through the batteries, charging and discharging, in kWh.
    pub battery_throughput_kwh: f64,
    /// Change in the batteries' nominal capacity over the run, in kWh;
    /// negative when they faded.
    pub battery_capacity_change_kwh: f64,
    /// Steps in which the grid was dead and the dwelling stayed on.
    pub islanded_steps: usize,
    /// Steps in which the grid was dead and the dwelling went dark.
    pub dark_steps: usize,
    /// Warnings the device models raised.
    pub warnings: usize,
}

/// Collects a run's metrics step by step.
pub(crate) struct Tally {
    metrics: Metrics,
    hours_per_step: f64,
    battery_capacity_at_start: f64,
}

fn battery_capacity(dwelling: &Dwelling) -> f64 {
    dwelling
        .equipment()
        .iter()
        .map(|device| match device {
            Device::Battery(battery) => battery.capacity_nominal_kwh(),
            _ => 0.0,
        })
        .sum()
}

impl Tally {
    pub fn new(dwelling: &Dwelling) -> Self {
        Self {
            metrics: Metrics::default(),
            hours_per_step: f64::from(dwelling.time().step_s) / 3600.0,
            battery_capacity_at_start: battery_capacity(dwelling),
        }
    }

    /// Add one step: its result, the dwelling after it and the step's prices.
    pub fn add(
        &mut self,
        result: &StepResult,
        dwelling: &Dwelling,
        import_price: f64,
        export_price: f64,
        heating_setpoint_c: Option<f64>,
        cooling_setpoint_c: Option<f64>,
    ) {
        let m = &mut self.metrics;
        let hours = self.hours_per_step;
        let import_kw = result.electric_kw.max(0.0);
        let export_kw = (-result.electric_kw).max(0.0);
        m.import_kwh += import_kw * hours;
        m.export_kwh += export_kw * hours;
        m.cost += (import_kw * import_price - export_kw * export_price) * hours;
        m.peak_import_kw = m.peak_import_kw.max(import_kw);
        m.peak_export_kw = m.peak_export_kw.max(export_kw);
        m.gas_therms += result.gas_therms_per_hour * hours;
        m.pv_generation_kwh += -result.end_use_electric_kw(EndUse::Pv) * hours;
        m.battery_throughput_kwh += result
            .equipment
            .iter()
            .filter(|e| e.end_use == EndUse::Battery)
            .map(|e| e.electric_kw.abs())
            .sum::<f64>()
            * hours;
        for device in dwelling.equipment() {
            match device {
                Device::WaterHeater(heater) => {
                    m.unmet_hot_water_kwh += heater.tank().unmet_load_w() / 1000.0 * hours;
                }
                Device::ElectricVehicle(vehicle) => {
                    m.unmet_ev_charge_kwh += vehicle.unmet_load_kwh();
                }
                _ => {}
            }
        }
        if let Some(indoor) = result.indoor_temperature_c {
            if let Some(setpoint) = heating_setpoint_c {
                m.cold_degree_hours += (setpoint - indoor).max(0.0) * hours;
            }
            if let Some(setpoint) = cooling_setpoint_c {
                m.warm_degree_hours += (indoor - setpoint).max(0.0) * hours;
            }
        }
        if result.voltage_pu == 0.0 {
            if result.equipment.iter().any(|e| e.electric_kw != 0.0) {
                m.islanded_steps += 1;
            } else {
                m.dark_steps += 1;
            }
        }
        m.warnings += result.warnings.len();
    }

    pub fn finish(mut self, dwelling: &Dwelling) -> Metrics {
        let m = &mut self.metrics;
        let used_on_site = m.pv_generation_kwh - m.export_kwh;
        if m.pv_generation_kwh > 0.0 {
            m.self_consumption = Some((used_on_site / m.pv_generation_kwh).clamp(0.0, 1.0));
        }
        let consumption = m.import_kwh + used_on_site;
        if consumption > 0.0 {
            m.self_sufficiency = Some((used_on_site / consumption).clamp(0.0, 1.0));
        }
        m.battery_capacity_change_kwh = battery_capacity(dwelling) - self.battery_capacity_at_start;
        self.metrics
    }
}

//! What every device shares: an operating mode with minimum times, electric,
//! reactive and gas power, and the ZIP voltage model.
//!
//! Translated from `Equipment` of OCHRE 0.9.2 (`ochre/Equipment/Equipment.py`,
//! BSD-3-Clause, `licenses/OCHRE-LICENSE`). Heat gains to a zone are not here
//! yet: they arrive with the envelope they feed.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::zip::{run_zip, ZipAssignment, ZipData};

/// The end use a device counts toward, named as OCHRE names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EndUse {
    WaterHeating,
    /// OCHRE's "EV".
    Ev,
    /// OCHRE's "PV".
    Pv,
    Battery,
    Lighting,
    /// OCHRE's "HVAC Heating".
    HvacHeating,
    /// OCHRE's "HVAC Cooling".
    HvacCooling,
    GasGenerator,
    Other,
}

impl EndUse {
    /// OCHRE's name, the key a control signal uses to address the end use.
    pub fn name(self) -> &'static str {
        match self {
            EndUse::WaterHeating => "Water Heating",
            EndUse::Ev => "EV",
            EndUse::Pv => "PV",
            EndUse::Battery => "Battery",
            EndUse::Lighting => "Lighting",
            EndUse::HvacHeating => "HVAC Heating",
            EndUse::HvacCooling => "HVAC Cooling",
            EndUse::GasGenerator => "Gas Generator",
            EndUse::Other => "Other",
        }
    }
}

/// What a PV inverter gives up first when its rating is exceeded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InverterPriority {
    /// OCHRE's "Var", its default: reactive power is served first and active
    /// power takes what is left.
    #[default]
    Var,
    /// OCHRE's "Watt": active power first.
    Watt,
    /// OCHRE's "CPF": both are reduced by the same ratio.
    Cpf,
}

/// An external control signal for one device or one end use. Every field is
/// optional; a signal with none set is no signal, and the device runs its own
/// control, as an empty dictionary does in OCHRE.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Control {
    /// OCHRE's "Load Fraction": multiplies the scheduled electric and gas
    /// power of a scheduled load. A water heater takes only 1 (no effect) or
    /// 0 (off).
    #[serde(default)]
    pub load_fraction: Option<f64>,
    /// OCHRE's "P Setpoint": replaces the scheduled electric power, in kW.
    /// For a battery it is the power to charge (positive) or discharge with,
    /// and it overrides self-consumption and a state of charge target. For a
    /// PV system it is the most to generate, as a negative power.
    #[serde(default)]
    pub p_setpoint_kw: Option<f64>,
    /// OCHRE's "Gas Setpoint": replaces the scheduled gas power, in therms/hour.
    #[serde(default)]
    pub gas_setpoint_therms_per_hour: Option<f64>,
    /// OCHRE's "Setpoint" for a water heater, in degrees C. It replaces a
    /// scheduled setpoint for the step; without a schedule it stays.
    #[serde(default)]
    pub setpoint_c: Option<f64>,
    /// OCHRE's "Deadband" for a water heater, in K, with the same rule.
    #[serde(default)]
    pub deadband_k: Option<f64>,
    /// OCHRE's "Max Power" for a water heater, in kW, with the same rule. For
    /// an electric vehicle it is the charging power from now on.
    #[serde(default)]
    pub max_power_kw: Option<f64>,
    /// OCHRE's "SOC" for a battery: the state of charge to reach by the end
    /// of the step.
    #[serde(default)]
    pub soc: Option<f64>,
    /// OCHRE's "Min SOC": how far self-consumption may discharge a battery.
    #[serde(default)]
    pub min_soc: Option<f64>,
    /// OCHRE's "Max SOC": how far self-consumption may charge a battery, or
    /// how far an electric vehicle charges from now on.
    #[serde(default)]
    pub max_soc: Option<f64>,
    /// OCHRE's "Self Consumption Mode": switch a battery's self-consumption
    /// control on or off; it stays as set.
    #[serde(default)]
    pub self_consumption_mode: Option<bool>,
    /// OCHRE's "Max Import Limit": the dwelling's import that
    /// self-consumption aims to stay under, in kW.
    #[serde(default)]
    pub max_import_limit_kw: Option<f64>,
    /// OCHRE's "Max Export Limit", likewise for export, in kW.
    #[serde(default)]
    pub max_export_limit_kw: Option<f64>,
    /// OCHRE's "SOC Rate" for an electric vehicle: the charging power as a
    /// rate of change of its state of charge, per hour.
    #[serde(default)]
    pub soc_rate_per_hour: Option<f64>,
    /// OCHRE's "Delay" for an electric vehicle: put the start of charging
    /// off by this many time steps. It is ignored once charging has started.
    #[serde(default)]
    pub delay_steps: Option<u32>,
    /// OCHRE's "P Curtailment (kW)" for a PV system.
    #[serde(default)]
    pub p_curtailment_kw: Option<f64>,
    /// OCHRE's "P Curtailment (%)" for a PV system.
    #[serde(default)]
    pub p_curtailment_pct: Option<f64>,
    /// OCHRE's "Q Setpoint" for a PV inverter, in kvar, positive when
    /// consuming.
    #[serde(default)]
    pub q_setpoint_kvar: Option<f64>,
    /// OCHRE's "Power Factor" for a PV inverter; negative to consume reactive
    /// power while generating.
    #[serde(default)]
    pub power_factor: Option<f64>,
    /// OCHRE's "Priority" for a PV inverter; it stays as set.
    #[serde(default)]
    pub inverter_priority: Option<InverterPriority>,
    /// OCHRE's "Capacity" in W: what a heating or cooling device delivers in
    /// the step, under ideal capacity. It holds for one step.
    #[serde(default)]
    pub capacity_w: Option<f64>,
    /// OCHRE's "Max Capacity Fraction": the share of its capacity a heating
    /// or cooling device may use, under ideal capacity. It stays.
    #[serde(default)]
    pub max_capacity_fraction: Option<f64>,
    /// OCHRE's "ER Capacity" in W: what the backup element of a heat pump
    /// delivers in the step, under ideal capacity.
    #[serde(default)]
    pub er_capacity_w: Option<f64>,
    /// OCHRE's "Max ER Capacity Fraction"; 0 keeps the backup element off.
    /// It stays.
    #[serde(default)]
    pub max_er_capacity_fraction: Option<f64>,
    /// OCHRE's "Disable Speed 1", "Disable Speed 2", ...: the speeds, from
    /// 1, that an air conditioner or heat pump may not use. Any signal to
    /// the device frees the speeds it does not name.
    #[serde(default)]
    pub disable_speeds: Option<Vec<usize>>,
}

impl Control {
    pub fn is_empty(&self) -> bool {
        self.load_fraction.is_none()
            && self.p_setpoint_kw.is_none()
            && self.gas_setpoint_therms_per_hour.is_none()
            && self.setpoint_c.is_none()
            && self.deadband_k.is_none()
            && self.max_power_kw.is_none()
            && self.soc.is_none()
            && self.min_soc.is_none()
            && self.max_soc.is_none()
            && self.self_consumption_mode.is_none()
            && self.max_import_limit_kw.is_none()
            && self.max_export_limit_kw.is_none()
            && self.soc_rate_per_hour.is_none()
            && self.delay_steps.is_none()
            && self.p_curtailment_kw.is_none()
            && self.p_curtailment_pct.is_none()
            && self.q_setpoint_kvar.is_none()
            && self.power_factor.is_none()
            && self.inverter_priority.is_none()
            && self.capacity_w.is_none()
            && self.max_capacity_fraction.is_none()
            && self.er_capacity_w.is_none()
            && self.max_er_capacity_fraction.is_none()
            && self.disable_speeds.is_none()
    }
}

/// A device seen as a battery: the common description OCHRE gives its
/// flexible devices, the "equivalent battery model", so that a controller
/// can treat a water tank, a vehicle and a battery alike. The state follows
/// `dE/dt = efficiency * P - baseline_power`, with the energy between its
/// bounds and the power between zero and `max_power_kw`.
///
/// OCHRE computes it with a step's results, before it advances the device:
/// the energy is the one at the start of the step, the baseline power the
/// one during it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct EquivalentBattery {
    /// "EBM Energy (kWh)": the energy stored now.
    pub energy_kwh: f64,
    /// "EBM Min Energy (kWh)": the least the device should hold.
    pub min_energy_kwh: f64,
    /// "EBM Max Energy (kWh)": the most it can hold.
    pub max_energy_kwh: f64,
    /// "EBM Max Power (kW)": the most electric power it can take.
    pub max_power_kw: f64,
    /// "EBM Efficiency (-)": stored energy per electric energy taken.
    pub efficiency: f64,
    /// "EBM Baseline Power (kW)": what leaves the store without control:
    /// standing losses, hot water drawn, a vehicle's driving.
    pub baseline_power_kw: f64,
    /// "EBM Max Discharge Power (kW)", negative, for a device that can feed
    /// power back.
    pub max_discharge_power_kw: Option<f64>,
    /// "EBM Discharge Efficiency (-)", likewise.
    pub discharge_efficiency: Option<f64>,
}

/// One device at the end of a time step.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EquipmentResult {
    /// The device's name. It is shared with the device, so a result costs
    /// no allocation; `&*name` is the `str`.
    pub name: Arc<str>,
    pub end_use: EndUse,
    /// OCHRE's "Electric Power (kW)".
    pub electric_kw: f64,
    /// OCHRE's "Reactive Power (kVAR)".
    pub reactive_kvar: f64,
    /// OCHRE's "Gas Power (therms/hour)".
    pub gas_therms_per_hour: f64,
    /// OCHRE's "Mode".
    pub mode: &'static str,
    /// The device as a battery, when it stores energy: a water heater, an
    /// electric vehicle or a battery.
    pub storage: Option<EquivalentBattery>,
}

/// The modes of a device that is either on or off, in OCHRE's order.
pub(crate) const ON_OFF: &[&str] = &["On", "Off"];
pub(crate) const ON: usize = 0;
pub(crate) const OFF: usize = 1;

/// The state `Equipment` keeps for every device.
#[derive(Clone, Debug)]
pub(crate) struct Core {
    pub name: Arc<str>,
    pub end_use: EndUse,
    step_s: u64,
    modes: &'static [&'static str],
    off: usize,
    pub mode: usize,
    pub time_in_mode_s: u64,
    /// The least time to stay in each mode, in seconds: OCHRE's
    /// "<end use> Minimum Off Time" for "Off" and "<end use> Minimum On Time"
    /// for the others, unless a device sets its own.
    min_time_s: Vec<u64>,
    pub mode_cycles: Vec<u32>,
    pub electric_kw: f64,
    pub reactive_kvar: f64,
    pub gas_therms_per_hour: f64,
    zip: Option<ZipData>,
    zip_assignment: ZipAssignment,
}

impl Core {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        end_use: EndUse,
        step_s: u64,
        modes: &'static [&'static str],
        min_on_s: u64,
        min_off_s: u64,
        zip: Option<ZipData>,
        zip_assignment: ZipAssignment,
    ) -> Self {
        let off = modes
            .iter()
            .position(|m| *m == "Off")
            .expect("every device has an Off mode");
        Self {
            name: name.into(),
            end_use,
            step_s,
            modes,
            off,
            mode: off,
            time_in_mode_s: 0,
            min_time_s: (0..modes.len())
                .map(|mode| if mode == off { min_off_s } else { min_on_s })
                .collect(),
            mode_cycles: vec![0; modes.len()],
            electric_kw: 0.0,
            reactive_kvar: 0.0,
            gas_therms_per_hour: 0.0,
            zip,
            zip_assignment,
        }
    }

    /// Give one mode its own minimum time, in seconds.
    pub fn set_min_time(&mut self, mode: usize, seconds: u64) {
        self.min_time_s[mode] = seconds;
    }

    pub fn mode_name(&self) -> &'static str {
        self.modes[self.mode]
    }

    /// The mode decision of `Equipment.update_model`: hold the mode until its
    /// minimum time has passed, switch off at zero voltage, then count the
    /// time in the mode. `requested` is `None` when the controller leaves the
    /// mode as it is.
    pub fn set_mode(&mut self, requested: Option<usize>, voltage: f64) {
        let mut mode = requested;
        if mode.is_some() && self.time_in_mode_s < self.min_time_s[self.mode] {
            mode = Some(self.mode);
        }
        if voltage == 0.0 {
            mode = Some(self.off);
        }
        match mode {
            Some(next) if next != self.mode => {
                self.mode = next;
                self.time_in_mode_s = self.step_s;
                self.mode_cycles[next] += 1;
            }
            _ => self.time_in_mode_s += self.step_s,
        }
    }

    /// `Equipment.run_zip`, the last step of `Equipment.update_model`.
    pub fn run_zip(&mut self, voltage: f64) {
        (self.electric_kw, self.reactive_kvar) = run_zip(
            self.zip.as_ref(),
            self.zip_assignment,
            voltage,
            self.electric_kw,
            self.reactive_kvar,
        );
    }

    pub fn result(&self) -> EquipmentResult {
        EquipmentResult {
            name: Arc::clone(&self.name),
            end_use: self.end_use,
            electric_kw: self.electric_kw,
            reactive_kvar: self.reactive_kvar,
            gas_therms_per_hour: self.gas_therms_per_hour,
            mode: self.mode_name(),
            storage: None,
        }
    }
}

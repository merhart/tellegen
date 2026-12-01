//! A photovoltaic system behind an inverter: generation from a given power
//! series, curtailment, and reactive power within the inverter's rating.
//!
//! Translated from `PV` of OCHRE 0.9.2 (`ochre/Equipment/PV.py`,
//! BSD-3-Clause, `licenses/OCHRE-LICENSE`) for a system whose AC power is
//! given in the schedule. Where OCHRE has no such series it computes one from
//! weather with NREL's PVWatts model; that conversion is not translated.

use crate::equipment::{Control, Core, EndUse, EquipmentResult, InverterPriority, OFF, ON, ON_OFF};
use crate::error::DwellingError;
use crate::request::{ModelOptions, PvSpec, TimeGrid, ZipChoice};
use crate::schedule::{Column, ScheduleTable};
use crate::zip::{ZipData, ZipModel};

/// Above this power OCHRE warns, in kW, as for any scheduled load.
const HIGH_ELECTRIC_KW: f64 = 20.0;
/// Above this power OCHRE stops, in kW.
const MAX_ELECTRIC_KW: f64 = 40.0;

/// A photovoltaic system. Its power is negative: it generates.
#[derive(Clone, Debug)]
pub struct Pv {
    core: Core,
    /// The schedule column `<name> (kW)`, negative when generating.
    power_kw: Column,
    /// -1 where the schedule gave generation as positive power, else 1.
    sign: f64,
    /// DC capacity in kW.
    capacity_kw: f64,
    /// Inverter rating in kVA.
    inverter_capacity_kva: f64,
    inverter_priority: InverterPriority,
    inverter_min_pf: Option<f64>,
    /// `sqrt(1 / pf^2 - 1)`: reactive over active power at the minimum
    /// power factor.
    inverter_min_pf_factor: Option<f64>,
    p_set_point: f64,
    q_set_point: f64,
    row: usize,
    next_row: usize,
    warnings: Vec<String>,
}

impl Pv {
    pub fn new(
        spec: &PvSpec,
        time: &TimeGrid,
        schedule: &ScheduleTable,
        options: &ModelOptions,
    ) -> Result<Self, DwellingError> {
        let key = format!("{} (kW)", spec.name);
        let power_kw = match schedule.for_steps(&key, time.steps)? {
            Some(values) => values,
            None => {
                return Err(DwellingError::Schedule(format!(
                    "no column `{key}`: the power of `{}` must be given",
                    spec.name
                )))
            }
        };
        // Without a stated capacity OCHRE takes the largest generation in the
        // schedule, and without an inverter rating the capacity.
        let capacity_kw = spec
            .capacity_kw
            .unwrap_or_else(|| -power_kw.iter().copied().fold(f64::INFINITY, f64::min));
        let inverter_capacity_kva = spec.inverter_capacity_kva.unwrap_or(capacity_kw);

        let mut warnings = Vec::new();
        #[allow(clippy::cast_precision_loss)]
        let mean = power_kw.iter().sum::<f64>() / power_kw.len() as f64;
        if mean > 0.0 {
            warnings.push(
                "Schedule should be negative (i.e. generating power). Reversing schedule so that \
                 PV power is negative/generating"
                    .to_owned(),
            );
        }
        let sign = if mean > 0.0 { -1.0 } else { 1.0 };
        let zip: Option<ZipData> = match spec.zip {
            ZipChoice::Table => ZipModel::for_equipment(&spec.name),
            ZipChoice::None => None,
            ZipChoice::Custom(model) => Some(model),
        }
        .map(ZipData::from);
        Ok(Self {
            core: Core::new(
                spec.name.clone(),
                EndUse::Pv,
                u64::from(time.step_s),
                ON_OFF,
                spec.min_on_s,
                spec.min_off_s,
                zip,
                options.zip_assignment,
            ),
            power_kw,
            sign,
            capacity_kw,
            inverter_capacity_kva,
            inverter_priority: spec.inverter_priority,
            inverter_min_pf: spec.inverter_min_pf,
            inverter_min_pf_factor: spec
                .inverter_min_pf
                .map(|pf| (1.0 / pf.powi(2) - 1.0).sqrt()),
            p_set_point: 0.0,
            q_set_point: 0.0,
            row: 0,
            next_row: 0,
            warnings,
        })
    }

    pub fn name(&self) -> &str {
        &self.core.name
    }

    /// DC capacity in kW.
    pub fn capacity_kw(&self) -> f64 {
        self.capacity_kw
    }

    /// Inverter rating in kVA.
    pub fn inverter_capacity_kva(&self) -> f64 {
        self.inverter_capacity_kva
    }

    /// "PV P Setpoint (kW)": the active power asked of the inverter,
    /// negative when generating.
    pub fn p_setpoint_kw(&self) -> f64 {
        self.p_set_point
    }

    /// "PV Q Setpoint (kW)": the reactive power asked of the inverter in
    /// kvar, positive when consuming.
    pub fn q_setpoint_kvar(&self) -> f64 {
        self.q_set_point
    }

    /// Seconds the system has spent in its mode, counted as OCHRE counts them.
    pub fn time_in_mode_s(&self) -> u64 {
        self.core.time_in_mode_s
    }

    /// `Simulator.update_inputs`: read the schedule row of the next time step.
    pub fn update_inputs(&mut self) -> Result<(), DwellingError> {
        if self.next_row >= self.power_kw.len() {
            return Err(DwellingError::State(format!(
                "`{}` is past the last of its {} time steps",
                self.core.name,
                self.power_kw.len()
            )));
        }
        self.row = self.next_row;
        self.next_row += 1;
        Ok(())
    }

    /// `Equipment.update_model` for a PV system.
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
        self.core.run_zip(voltage);
        Ok(())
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

    /// The system as the last `update_model` left it.
    pub fn result(&self) -> EquipmentResult {
        self.core.result()
    }

    /// Warnings raised since the last call, oldest first.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// `PV.update_internal_control`: generate what the schedule gives, with
    /// no reactive power.
    fn update_internal_control(&mut self) -> Result<usize, DwellingError> {
        self.p_set_point = self.sign * self.power_kw[self.row];
        if self.p_set_point.abs() > HIGH_ELECTRIC_KW {
            self.warnings.push(format!(
                "High electric power warning: {} kW.",
                self.p_set_point
            ));
            if self.p_set_point.abs() > MAX_ELECTRIC_KW {
                return Err(DwellingError::Model {
                    equipment: self.core.name.to_string(),
                    message: format!("electric power is too large: {} kW.", self.p_set_point),
                });
            }
        }
        self.p_set_point = self.p_set_point.min(0.0);
        self.q_set_point = 0.0;
        Ok(if self.p_set_point < 0.0 { ON } else { OFF })
    }

    /// `PV.update_external_control`: curtail the active power and set the
    /// reactive power. A power setpoint counts before a curtailment in kW,
    /// that before one in percent; a reactive setpoint before a power factor.
    fn update_external_control(&mut self, control: &Control) -> Result<usize, DwellingError> {
        self.update_internal_control()?;

        if let Some(mut setpoint) = control.p_setpoint_kw {
            if setpoint > 0.0 {
                self.warnings.push(
                    "Setpoint should be negative (i.e. generating power). Reversing sign to be negative."
                        .to_owned(),
                );
                setpoint *= -1.0;
            }
            // A setpoint can only lower the generation.
            self.p_set_point = self.p_set_point.max(setpoint);
        } else if let Some(curtailment) = control.p_curtailment_kw {
            self.p_set_point += curtailment.max(0.0).min(-self.p_set_point);
        } else if let Some(percent) = control.p_curtailment_pct {
            self.p_set_point *= 1.0 - percent.clamp(0.0, 100.0) / 100.0;
        }

        if let Some(q) = control.q_setpoint_kvar {
            self.q_set_point = q;
        } else if let Some(pf) = control.power_factor {
            // A negative power factor consumes reactive power while generating.
            self.q_set_point = (1.0 / pf.powi(2) - 1.0).sqrt() * self.p_set_point * (pf / pf.abs());
        }
        if let Some(priority) = control.inverter_priority {
            self.inverter_priority = priority;
        }
        Ok(if self.p_set_point == 0.0 { OFF } else { ON })
    }

    /// `PV.calculate_power_and_heat`: hold the apparent power within the
    /// inverter's rating, giving way on active or reactive power according
    /// to the priority.
    fn calculate_power(&mut self) {
        let mut p = if self.core.mode == ON {
            self.p_set_point
        } else {
            0.0
        };
        let mut q = self.q_set_point;
        let s = (p.powi(2) + q.powi(2)).sqrt();
        let rating = self.inverter_capacity_kva;
        if s > rating {
            let signed = |magnitude: f64| {
                if self.q_set_point >= 0.0 {
                    magnitude
                } else {
                    -magnitude
                }
            };
            match self.inverter_priority {
                InverterPriority::Watt => {
                    p = -(-p).min(rating);
                    let mut limit = (rating.powi(2) - p.powi(2)).sqrt();
                    if let Some(factor) = self.inverter_min_pf_factor {
                        limit = limit.min(factor * -p);
                    }
                    q = signed(q.abs().min(limit));
                }
                InverterPriority::Var => {
                    let limit = match (self.inverter_min_pf_factor, self.inverter_min_pf) {
                        (Some(factor), Some(pf)) => (factor * pf * rating).min(factor * -p),
                        _ => rating,
                    };
                    q = signed(q.abs().min(limit));
                    p = -(-p).min((rating.powi(2) - q.powi(2)).sqrt());
                }
                InverterPriority::Cpf => {
                    let ratio = s / rating;
                    p /= ratio;
                    q /= ratio;
                }
            }
        }
        self.core.electric_kw = p;
        self.core.reactive_kvar = q;
    }
}

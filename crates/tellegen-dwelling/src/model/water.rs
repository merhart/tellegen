//! A stratified hot water tank as an RC network of water nodes.
//!
//! Translated from `StratifiedWaterModel`, `OneNodeWaterModel` and
//! `TwoNodeWaterModel` of OCHRE 0.9.2 (`ochre/Models/Water.py`). Node 1 is at
//! the top of the tank, at the outlet. Each time step the model takes heat
//! out for the water drawn, advances the RC network with the heat a water
//! heater injects, and mixes any node that ends up warmer than the one above.

use crate::error::DwellingError;
use crate::model::linalg::is_positive;
use crate::model::rc::{RcModel, RcParameters};

/// Thermal conductivity of water in W/m-K.
const WATER_CONDUCTIVITY: f64 = 0.6406;
/// Heat capacity of water in J/K-L: 4.183 kJ/kg-K at 1 kg/L.
pub const WATER_C: f64 = 4.183 * 1.0 * 1000.0;
/// OCHRE's default mixed delivery temperature: 105 degrees F in degrees C,
/// to the digit OCHRE's unit conversion returns.
pub const DEFAULT_TEMPERED_DRAW_C: f64 = 40.5555555555556;
/// OCHRE's default setpoint: 125 degrees F in degrees C, likewise.
pub const DEFAULT_SETPOINT_C: f64 = 51.666666666666686;
/// OCHRE's default deadband: 10 degrees R in K, likewise.
pub const DEFAULT_DEADBAND_K: f64 = 5.555555555555555;
/// Share of a draw that cools the lower node of a two-node tank; OCHRE calls
/// it an empirical factor from lab validation.
const TWO_NODE_FLOW_FRACTION: f64 = 0.95;
/// Below this time step, in seconds, OCHRE tolerates a larger inversion
/// before it mixes.
const HIGH_RESOLUTION_S: f64 = 300.0;

/// How a tank loses heat to its surroundings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TankLoss {
    /// OCHRE's "Heat Transfer Coefficient (W/m^2/K)".
    Coefficient(f64),
    /// OCHRE's "UA (W/K)", spread over the tank's surface.
    Ua(f64),
}

/// A water tank, in OCHRE's property names.
#[derive(Clone, Debug, PartialEq)]
pub struct WaterTank {
    /// "Tank Volume (L)".
    pub volume_l: f64,
    /// "Tank Height (m)".
    pub height_m: f64,
    pub loss: TankLoss,
    /// Relative volume of each node from the top; OCHRE's default is twelve
    /// equal nodes. The values are scaled to sum to 1.
    pub volume_fractions: Vec<f64>,
    /// "Initial Temperature (C)" of every node.
    pub initial_temperature_c: f64,
    /// "Mixed Delivery Temperature (C)": what fixtures mix down to.
    pub tempered_draw_temperature_c: f64,
}

impl WaterTank {
    /// The initial temperature OCHRE uses when none is given: a tenth of the
    /// deadband below the setpoint.
    pub fn initial_temperature_below(setpoint_c: f64, deadband_k: f64) -> f64 {
        setpoint_c - deadband_k / 10.0
    }

    /// `n` equal nodes.
    pub fn equal_nodes(n: usize) -> Vec<f64> {
        vec![1.0; n]
    }

    /// The nodes of `TwoNodeWaterModel`: a third of the volume above two thirds.
    pub fn two_nodes() -> Vec<f64> {
        vec![1.0 / 3.0, 2.0 / 3.0]
    }
}

/// What a tank is given for one time step: OCHRE's schedule columns.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WaterInputs {
    /// "Water Heating (L/min)": fixture draw at the mixed delivery temperature.
    pub water_heating_l_per_min: f64,
    /// "Clothes Washer (L/min)": drawn hot.
    pub clothes_washer_l_per_min: f64,
    /// "Dishwasher (L/min)": drawn hot.
    pub dishwasher_l_per_min: f64,
    /// "Mains Temperature (C)".
    pub mains_temperature_c: f64,
    /// "Zone Temperature (C)": the air around the tank.
    pub zone_temperature_c: f64,
}

/// The stratified tank model.
#[derive(Clone, Debug)]
pub struct StratifiedWaterModel {
    rc: RcModel,
    step_s: f64,
    n_nodes: usize,
    volume_l: f64,
    volume_fractions: Vec<f64>,
    tempered_draw_temperature_c: f64,
    draw_total: f64,
    h_delivered: f64,
    h_injections: f64,
    h_loss: f64,
    h_unmet_load: f64,
    mains_temperature_c: f64,
    outlet_temperature_c: f64,
    /// The draws and temperatures of the step in progress.
    inputs: WaterInputs,
    /// The temperatures before inversion mixing, kept between steps to save
    /// the allocation.
    before_mixing: Vec<f64>,
}

fn cumulative(values: impl IntoIterator<Item = f64>) -> Vec<f64> {
    let mut sum = 0.0;
    values
        .into_iter()
        .map(|v| {
            sum += v;
            sum
        })
        .collect()
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// True when a node is warmer than the one above it by more than `margin`.
fn inverted(temperatures: &[f64], margin: f64) -> bool {
    temperatures
        .windows(2)
        .any(|pair| pair[1] - pair[0] > margin)
}

impl StratifiedWaterModel {
    /// Build the tank for a time step of `step_s` seconds.
    pub fn new(tank: &WaterTank, step_s: f64) -> Result<Self, DwellingError> {
        let n_nodes = tank.volume_fractions.len();
        let total: f64 = tank.volume_fractions.iter().sum();
        if n_nodes == 0 || !tank.volume_fractions.iter().all(|f| is_positive(*f)) {
            return Err(DwellingError::Numerical(
                "a water tank needs at least one node, each with a positive volume".to_owned(),
            ));
        }
        if !is_positive(tank.volume_l) || !is_positive(tank.height_m) {
            return Err(DwellingError::Numerical(format!(
                "tank volume is {} L and height {} m",
                tank.volume_l, tank.height_m
            )));
        }
        let volume_fractions: Vec<f64> = tank.volume_fractions.iter().map(|f| f / total).collect();

        // `load_rc_data`.
        let top_area = tank.volume_l / tank.height_m / 1000.0;
        let radius = (top_area / std::f64::consts::PI).sqrt();
        let side_area = 2.0 * std::f64::consts::PI * radius * tank.height_m;
        let u = match tank.loss {
            TankLoss::Coefficient(u) => u,
            TankLoss::Ua(ua) => ua / (2.0 * top_area + side_area),
        };
        #[allow(clippy::cast_precision_loss)]
        let r_int = (tank.height_m / n_nodes as f64) / WATER_CONDUCTIVITY / top_area;
        let r_side_total = 1.0 / u / side_area;
        let r_top = 1.0 / u / top_area;
        let c_total = tank.volume_l * WATER_C;
        let parallel = |a: f64, b: f64| 1.0 / (1.0 / a + 1.0 / b);

        let node = |i: usize| format!("WH{}", i + 1);
        let mut to_ambient: Vec<f64> = volume_fractions.iter().map(|f| r_side_total / f).collect();
        // The top and the bottom node also lose heat through the tank's ends;
        // in a one-node tank both ends belong to the same node.
        to_ambient[0] = parallel(to_ambient[0], r_top);
        to_ambient[n_nodes - 1] = parallel(to_ambient[n_nodes - 1], r_top);
        let mut resistances: Vec<(String, String, f64)> = to_ambient
            .iter()
            .enumerate()
            .map(|(i, r)| (node(i), "AMB".to_owned(), *r))
            .collect();
        resistances.extend((0..n_nodes - 1).map(|i| (node(i), node(i + 1), r_int)));
        let parameters = RcParameters {
            capacitances: volume_fractions
                .iter()
                .enumerate()
                .map(|(i, f)| (node(i), c_total * f))
                .collect(),
            resistances,
            external_nodes: vec!["AMB".to_owned()],
            ..RcParameters::default()
        };
        let mut rc = RcModel::new(&parameters, step_s)?;
        rc.state_space_mut()
            .set_states(&vec![tank.initial_temperature_c; n_nodes]);

        Ok(Self {
            rc,
            step_s,
            n_nodes,
            volume_l: tank.volume_l,
            volume_fractions,
            tempered_draw_temperature_c: tank.tempered_draw_temperature_c,
            draw_total: 0.0,
            h_delivered: 0.0,
            h_injections: 0.0,
            h_loss: 0.0,
            h_unmet_load: 0.0,
            mains_temperature_c: 0.0,
            outlet_temperature_c: 0.0,
            inputs: WaterInputs::default(),
            before_mixing: vec![0.0; n_nodes],
        })
    }

    /// OCHRE's `IdealWaterModel`, which stands behind a tankless water
    /// heater: one node of 1000 L, all but perfectly insulated, at the
    /// setpoint.
    pub fn ideal(
        setpoint_c: f64,
        tempered_draw_temperature_c: f64,
        step_s: f64,
    ) -> Result<Self, DwellingError> {
        let volume_l = 1000.0;
        let parameters = RcParameters {
            capacitances: vec![("WH1".to_owned(), volume_l * WATER_C)],
            resistances: vec![("WH1".to_owned(), "AMB".to_owned(), 1e6)],
            external_nodes: vec!["AMB".to_owned()],
            ..RcParameters::default()
        };
        let mut rc = RcModel::new(&parameters, step_s)?;
        rc.state_space_mut().set_states(&[setpoint_c]);
        Ok(Self {
            rc,
            step_s,
            n_nodes: 1,
            volume_l,
            volume_fractions: vec![1.0],
            tempered_draw_temperature_c,
            draw_total: 0.0,
            h_delivered: 0.0,
            h_injections: 0.0,
            h_loss: 0.0,
            h_unmet_load: 0.0,
            mains_temperature_c: 0.0,
            outlet_temperature_c: 0.0,
            inputs: WaterInputs::default(),
            before_mixing: vec![0.0; 1],
        })
    }

    /// Set the temperature of one node, as a tankless water heater sets its
    /// one node to the setpoint or to the temperature it can reach.
    pub fn set_temperature(&mut self, node: usize, temperature_c: f64) {
        let mut states = self.rc.state_space().states().to_vec();
        states[node] = temperature_c;
        self.rc.state_space_mut().set_states(&states);
    }

    /// `update_water_draw` again for the step's draws at the temperatures
    /// the tank has now: the heat each node gains in W. What the tank
    /// delivers and leaves unmet follows; the inputs of the network, set by
    /// `update_inputs`, stay as they were.
    pub fn redraw(&mut self) -> Vec<f64> {
        let inputs = self.inputs;
        self.update_water_draw(&inputs)
    }

    /// The RC network of the tank.
    pub fn rc(&self) -> &RcModel {
        &self.rc
    }

    pub fn n_nodes(&self) -> usize {
        self.n_nodes
    }

    /// Volume of each node as a share of the tank, from the top.
    pub fn volume_fractions(&self) -> &[f64] {
        &self.volume_fractions
    }

    /// Node temperatures at the start of the time step in progress, in
    /// degrees C from the top.
    pub fn temperatures(&self) -> &[f64] {
        self.rc.state_space().states()
    }

    /// Node temperatures the last `update_model` computed for the end of the step.
    pub fn next_temperatures(&self) -> &[f64] {
        self.rc.state_space().next_states()
    }

    /// "Hot Water Delivered (L/min)": water leaving the tank.
    pub fn draw_total_l_per_min(&self) -> f64 {
        self.draw_total
    }

    /// "Hot Water Delivered (W)": heat in the water drawn, above mains.
    pub fn heat_delivered_w(&self) -> f64 {
        self.h_delivered
    }

    /// "Hot Water Heat Injected (W)".
    pub fn heat_injected_w(&self) -> f64 {
        self.h_injections
    }

    /// "Hot Water Heat Loss (W)": conduction to the surroundings.
    pub fn heat_loss_w(&self) -> f64 {
        self.h_loss
    }

    /// Fixture demand the outlet temperature could not meet, in W; OCHRE
    /// reports it in kW as "Hot Water Unmet Demand (kW)".
    pub fn unmet_load_w(&self) -> f64 {
        self.h_unmet_load
    }

    /// "Hot Water Outlet Temperature (C)".
    pub fn outlet_temperature_c(&self) -> f64 {
        self.outlet_temperature_c
    }

    /// "Hot Water Mains Temperature (C)".
    pub fn mains_temperature_c(&self) -> f64 {
        self.mains_temperature_c
    }

    /// "Hot Water Average Temperature (C)", weighted by node volume.
    pub fn average_temperature_c(&self) -> f64 {
        dot(self.temperatures(), &self.volume_fractions)
    }

    /// `update_water_draw`: the heat each node gains from the water drawn in
    /// this step, in W; negative where colder water replaces warmer.
    fn update_water_draw(&mut self, inputs: &WaterInputs) -> Vec<f64> {
        let n = self.n_nodes;
        let states = self.rc.state_space().states();
        let capacitances = self.rc.capacitances();
        let fractions = &self.volume_fractions;
        self.mains_temperature_c = inputs.mains_temperature_c;
        self.outlet_temperature_c = states[0];
        let mains = self.mains_temperature_c;

        let draw_tempered = inputs.water_heating_l_per_min;
        let draw_hot = inputs.clothes_washer_l_per_min + inputs.dishwasher_l_per_min;
        if draw_tempered + draw_hot == 0.0 {
            self.draw_total = 0.0;
            self.h_delivered = 0.0;
            self.h_unmet_load = 0.0;
            return vec![0.0; n];
        }

        // Fixtures mix tank water with mains water down to the delivery
        // temperature, so they take less than their draw from the tank.
        self.draw_total = draw_hot;
        if draw_tempered != 0.0 {
            if self.outlet_temperature_c <= self.tempered_draw_temperature_c {
                self.draw_total += draw_tempered;
            } else {
                let ratio = (self.tempered_draw_temperature_c - mains)
                    / (self.outlet_temperature_c - mains);
                self.draw_total += draw_tempered * ratio;
            }
        }

        let draw_liters = self.draw_total * self.step_s / 60.0;
        let draw_fraction = draw_liters / self.volume_l;
        let q_delivered;
        let q_nodes: Vec<f64>;
        if n == 2 && draw_fraction < fractions[1] {
            if draw_fraction > fractions[0] {
                self.outlet_temperature_c = (states[0] * fractions[0]
                    + states[1] * (draw_fraction - fractions[0]))
                    / draw_fraction;
            }
            q_delivered = draw_liters * WATER_C * (self.outlet_temperature_c - mains);
            let q_to_mains_lower = capacitances[1] * (states[1] - mains);
            q_nodes = if q_delivered * TWO_NODE_FLOW_FRACTION > q_to_mains_lower {
                // The draw would cool the lower node past mains: bring it to
                // mains and take the rest from the upper node.
                vec![q_to_mains_lower - q_delivered, -q_to_mains_lower]
            } else {
                vec![
                    -q_delivered * (1.0 - TWO_NODE_FLOW_FRACTION),
                    -q_delivered * TWO_NODE_FLOW_FRACTION,
                ]
            };
        } else if draw_fraction < fractions.iter().copied().fold(f64::INFINITY, f64::min) {
            // The draw is smaller than every node: each node takes its
            // replacement water from the node below, the last from mains.
            q_delivered = draw_liters * WATER_C * (self.outlet_temperature_c - mains);
            q_nodes = (0..n)
                .map(|i| {
                    let below = if i + 1 < n { states[i + 1] } else { mains };
                    draw_liters * WATER_C * (below - states[i])
                })
                .collect();
        } else {
            // The draw spans nodes: follow the volumes up the tank.
            let vols_pre = cumulative(fractions.iter().copied().chain([draw_fraction]));
            let vols_post =
                cumulative([draw_fraction].into_iter().chain(fractions.iter().copied()));
            let temps: Vec<f64> = states.iter().copied().chain([mains]).collect();
            // `np.diff(vols_pre.clip(low, high), prepend=first)`.
            let delivered = |low: f64, high: f64, first: f64| -> Vec<f64> {
                let mut previous = first;
                vols_pre
                    .iter()
                    .map(|v| {
                        let clipped = v.max(low).min(high);
                        let part = clipped - previous;
                        previous = clipped;
                        part
                    })
                    .collect()
            };
            self.outlet_temperature_c =
                dot(&temps, &delivered(f64::NEG_INFINITY, draw_fraction, 0.0)) / draw_fraction;
            q_delivered = draw_liters * WATER_C * (self.outlet_temperature_c - mains);
            q_nodes = (0..n)
                .map(|i| {
                    let parts = delivered(vols_post[i], vols_post[i + 1], vols_post[i]);
                    let t_end = dot(&temps, &parts) / fractions[i];
                    (t_end - temps[i]) * capacitances[i]
                })
                .collect();
        }

        self.h_delivered = q_delivered / self.step_s;
        self.h_unmet_load = (draw_tempered / 60.0
            * WATER_C
            * (self.tempered_draw_temperature_c - self.outlet_temperature_c))
            .max(0.0);
        q_nodes.iter().map(|q| q / self.step_s).collect()
    }

    /// `StratifiedWaterModel.update_inputs`: take the step's draw and
    /// temperatures and set the network's inputs.
    pub fn update_inputs(&mut self, inputs: &WaterInputs) {
        self.inputs = *inputs;
        let heats = self.update_water_draw(inputs);
        let init = self.rc.state_space_mut().inputs_init_mut();
        init[0] = inputs.zone_temperature_c;
        init[1..].copy_from_slice(&heats);
    }

    /// `StratifiedWaterModel.update_model`: advance the tank with the heat a
    /// water heater injects into each node, in W from the top. The current
    /// temperatures stay as they are, so it can run again with other heat.
    pub fn update_model(&mut self, heat_injections: Option<&[f64]>) -> Result<(), DwellingError> {
        let space = self.rc.state_space_mut();
        if let Some(injections) = heat_injections {
            assert_eq!(
                injections.len(),
                self.n_nodes,
                "one heat injection per node"
            );
            self.h_injections = injections.iter().fold(0.0, |sum, h| sum + h);
            // The heat goes to the nodes, after the zone temperature.
            space.update_model_plus_from(1, injections);
        } else {
            self.h_injections = 0.0;
            space.update_model(&[]);
        }

        let capacitances = self.rc.capacitances();
        let space = self.rc.state_space();
        let q_change: f64 = space
            .next_states()
            .iter()
            .zip(space.states())
            .zip(capacitances)
            .map(|((next, now), c)| (next - now) * c)
            .sum();
        self.h_loss = self.h_injections - q_change / self.step_s - self.h_delivered;
        if self.h_loss.abs() > 1000.0 {
            return Err(DwellingError::Numerical(format!(
                "water tank heat loss of {} W is out of range",
                self.h_loss
            )));
        }

        let margin = if self.step_s < HIGH_RESOLUTION_S {
            0.1
        } else {
            0.01
        };
        if inverted(space.next_states(), margin) {
            self.run_inversion_mixing_rule()?;
        }
        Ok(())
    }

    /// `run_inversion_mixing_rule`: from the top, raise each node to the
    /// warmest mix it can form with the nodes below it, taking the heat from
    /// the node beneath (EnergyPlus Engineering Reference, inversion mixing).
    fn run_inversion_mixing_rule(&mut self) -> Result<(), DwellingError> {
        let n = self.n_nodes;
        let Self {
            rc,
            volume_fractions: fractions,
            before_mixing: initial,
            ..
        } = self;
        initial.copy_from_slice(rc.state_space().next_states());
        let next = rc.state_space_mut().next_states_mut();
        for node in 0..n - 1 {
            let current = next[node];
            // The warmest mix of this node with any number of nodes below
            // it: running sums of heat and of volume, from this node down.
            let (mut heat, mut volume, mut new) = (0.0, 0.0, f64::NEG_INFINITY);
            for i in node..n {
                heat += next[i] * fractions[i];
                volume += fractions[i];
                new = new.max(heat / volume);
            }
            if new > current + 0.001 {
                let q = (new - current) * fractions[node];
                next[node] = new;
                next[node + 1] -= q / fractions[node + 1];
                if !inverted(next, 0.1) {
                    return Ok(());
                }
            } else if new < current - 0.001 {
                return Err(DwellingError::Numerical(format!(
                    "inversion mixing lowered node {} from {current} to {new}",
                    node + 1
                )));
            }
        }
        let heat_check: f64 = rc
            .state_space()
            .next_states()
            .iter()
            .zip(initial.iter())
            .zip(rc.capacitances())
            .map(|((after, before), c)| (after - before) * c)
            .sum();
        if heat_check.abs() < 1.0 {
            Ok(())
        } else {
            Err(DwellingError::Numerical(format!(
                "inversion mixing changed the tank's heat by {heat_check} J"
            )))
        }
    }

    /// `StratifiedWaterModel.update_results`: the next temperatures become
    /// the temperatures. Returns a warning when they leave OCHRE's expected
    /// range, and an error when they leave it by far.
    pub fn update_results(&mut self) -> Result<Option<String>, DwellingError> {
        self.rc.state_space_mut().update_results();
        let states = self.rc.state_space().states();
        let max = states.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let min = states.iter().copied().fold(f64::INFINITY, f64::min);
        let message = || format!("Water temperatures are outside acceptable range: {states:?}");
        if max > 65.0 || min < self.mains_temperature_c - 15.0 {
            return Err(DwellingError::Numerical(message()));
        }
        if max > 62.0 || min < self.mains_temperature_c - 10.0 {
            return Ok(Some(message()));
        }
        Ok(None)
    }
}

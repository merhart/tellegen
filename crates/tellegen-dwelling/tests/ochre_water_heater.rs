//! Electric resistance and heat pump water heaters compared with OCHRE at every time step:
//! power, mode, setpoint and deadband in force, duty cycles, heat delivered
//! and given off, and the tank behind them.

mod common;

use common::{control, numbers, parse, strings, Deviation};
use serde_json::Value;
use tellegen_dwelling::{
    ElectricResistanceWaterHeaterSpec, HeatPumpWaterHeaterSpec, ModelOptions, ScheduleTable,
    TimeGrid, WaterHeater, WaterTankSpec,
};

/// Agreement required of temperatures, duty cycles and electric power.
const STATE: f64 = 1e-10;
/// Agreement required of heat flows in W; see `ochre_water.rs`.
const HEAT: f64 = 1e-8;
/// The tank's heat loss and the heater's sensible gain are differences of
/// terms of this size in W: the heat injected, the heat drawn and the change
/// in stored heat. Their agreement is measured against it, not against the
/// few watts that remain.
const HEAT_TERMS_W: f64 = 1000.0;

fn spec(run: &Value) -> ElectricResistanceWaterHeaterSpec {
    let properties = &run["properties"];
    let number = |key: &str| properties.get(key).and_then(Value::as_f64);
    let whole = |key: &str| properties.get(key).and_then(Value::as_u64);
    let tank = WaterTankSpec {
        volume_l: number("Tank Volume (L)").expect("volume"),
        height_m: number("Tank Height (m)").expect("height"),
        ua_w_per_k: number("UA (W/K)"),
        heat_transfer_coefficient_w_per_m2_k: number("Heat Transfer Coefficient (W/m^2/K)"),
        nodes: whole("water_nodes").map(|n| usize::try_from(n).expect("usize")),
        initial_temperature_c: number("Initial Temperature (C)"),
        mixed_delivery_temperature_c: number("Mixed Delivery Temperature (C)"),
    };
    let mut spec = ElectricResistanceWaterHeaterSpec::new(
        tank,
        number("Setpoint Temperature (C)").expect("setpoint"),
    );
    spec.deadband_k = number("Deadband Temperature (C)");
    if let Some(capacity) = number("Capacity (W)") {
        spec.capacity_w = capacity;
    }
    if let Some(efficiency) = number("Efficiency (-)") {
        spec.efficiency = efficiency;
    }
    if let Some(max) = number("Max Tank Temperature (C)") {
        spec.max_tank_temperature_c = max;
    }
    spec.max_setpoint_ramp_rate_c_per_min = number("Max Setpoint Ramp Rate (C/min)");
    spec.max_power_kw = number("Max Power (kW)");
    spec.use_ideal_capacity = properties
        .get("use_ideal_capacity")
        .and_then(Value::as_bool);
    spec.min_on_s = whole("Water Heating Minimum On Time").unwrap_or(0) * 60;
    spec.min_off_s = whole("Water Heating Minimum Off Time").unwrap_or(0) * 60;
    spec
}

/// The heat pump water heater a reference run built: the resistance heater's
/// properties, plus OCHRE's "HPWH" ones.
fn heat_pump_spec(run: &Value) -> HeatPumpWaterHeaterSpec {
    let base = spec(run);
    let properties = &run["properties"];
    let number = |key: &str| properties.get(key).and_then(Value::as_f64);
    let minutes = |key: &str| properties.get(key).and_then(Value::as_u64).map(|m| m * 60);
    let mut spec = HeatPumpWaterHeaterSpec::new(
        base.tank,
        base.setpoint_c,
        number("HPWH COP (-)").expect("a COP"),
    );
    spec.deadband_k = base.deadband_k;
    spec.capacity_w = base.capacity_w;
    spec.efficiency = base.efficiency;
    spec.max_tank_temperature_c = base.max_tank_temperature_c;
    spec.max_setpoint_ramp_rate_c_per_min = base.max_setpoint_ramp_rate_c_per_min;
    spec.max_power_kw = base.max_power_kw;
    spec.use_ideal_capacity = base.use_ideal_capacity;
    spec.min_on_s = base.min_on_s;
    spec.min_off_s = base.min_off_s;
    spec.heat_pump_capacity_w = number("HPWH Capacity (W)");
    if let Some(power) = number("HPWH Power (W)") {
        spec.heat_pump_power_w = power;
    }
    if let Some(shr) = number("HPWH SHR (-)") {
        spec.sensible_heat_ratio = shr;
    }
    if let Some(factor) = number("HPWH Interaction Factor (-)") {
        spec.interaction_factor = factor;
    }
    if let Some(seconds) = minutes("HPWH Minimum On Time (min)") {
        spec.heat_pump_min_on_s = seconds;
    }
    if let Some(seconds) = minutes("HPWH Minimum Off Time (min)") {
        spec.heat_pump_min_off_s = seconds;
    }
    spec.hp_only_mode = properties
        .get("hp_only_mode")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    spec
}

#[test]
fn water_heaters_match_ochre_at_every_step() {
    compare(&parse(include_str!("data/ochre/water_heaters.json")));
}

/// Heat pump water heaters: the same comparison, with the heat pump's
/// capacity, coefficient of performance and latent gain, in warm and cold
/// surroundings, with and without the elements.
#[test]
fn heat_pump_water_heaters_match_ochre_at_every_step() {
    compare(&parse(include_str!(
        "data/ochre/heat_pump_water_heaters.json"
    )));
}

fn compare(reference: &Value) {
    for run in reference["runs"].as_array().expect("runs") {
        let name = run["name"].as_str().expect("name");
        let out = &run["outputs"];
        let column = |key: &str| numbers(&out[key]);
        let electric = column("electric_kw");
        let reactive = column("reactive_kvar");
        let mode = strings(&out["mode"]);
        let time_in_mode = column("time_in_mode_s");
        let delivered = column("delivered_heat");
        let sensible = column("sensible_gain");
        let setpoint = column("setpoint_temp");
        let deadband = column("deadband_temp");
        let outlet = column("outlet_temp");
        let h_delivered = column("h_delivered");
        let h_loss = column("h_loss");
        let h_unmet = column("h_unmet_load");
        let steps = electric.len();

        let time = TimeGrid {
            step_s: u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32"),
            steps,
            start_second_of_day: 0,
        };
        let mut schedule = ScheduleTable::new();
        for (key, values) in run["schedule"].as_object().expect("schedule") {
            schedule.insert(key.clone(), numbers(values));
        }
        let options = ModelOptions::default();
        let nominal_cop = run["properties"]
            .get("HPWH COP (-)")
            .and_then(Value::as_f64);
        let mut heater = match nominal_cop {
            Some(_) => WaterHeater::new_heat_pump(&heat_pump_spec(run), &time, &schedule, &options),
            None => WaterHeater::new(&spec(run), &time, &schedule, &options),
        }
        .expect("the heater builds");
        // OCHRE warns of a low nominal COP while it builds the heater.
        let built_with = heater.take_warnings().len();
        assert_eq!(
            built_with,
            usize::from(nominal_cop.is_some_and(|cop| cop < 2.0)),
            "{name}"
        );
        let heat_pump = nominal_cop.map(|_| {
            (
                column("hp_cop"),
                column("hp_capacity"),
                column("latent_gain"),
            )
        });
        assert_eq!(
            heater.use_ideal_capacity(),
            run["use_ideal_capacity"].as_bool().expect("ideal"),
            "{name}"
        );
        let mut state = Deviation::within(STATE);
        let mut heat = Deviation::within(HEAT);
        for (i, t) in numbers(&run["initial_states"]).iter().enumerate() {
            state.check(
                heater.tank().temperatures()[i],
                *t,
                "initial temperature",
                i,
            );
        }

        let dead_grid: Vec<u64> = run["dead_grid_steps"]
            .as_array()
            .map(|steps| steps.iter().map(|s| s.as_u64().expect("a step")).collect())
            .unwrap_or_default();
        let controls = run["control"].as_array();
        let mut warnings = 0;
        for step in 0..steps {
            let signal = controls.and_then(|c| control(&c[step]));
            let voltage = if dead_grid.contains(&(step as u64)) {
                0.0
            } else {
                1.0
            };
            heater.update_inputs(None, None).expect("a schedule row");
            heater
                .update_model(voltage, signal.as_ref())
                .expect("the model runs");
            if let Some((cop, capacity, latent)) = &heat_pump {
                state.check(
                    heater.heat_pump_cop().expect("a heat pump"),
                    cop[step],
                    "COP",
                    step,
                );
                heat.check(
                    heater.heat_pump_capacity_w().expect("a heat pump"),
                    capacity[step],
                    "heat pump capacity",
                    step,
                );
                heat.check_scaled(
                    heater.latent_gain_w(),
                    latent[step],
                    HEAT_TERMS_W,
                    "latent gain",
                    step,
                );
            }
            // OCHRE writes the equivalent battery model before the tank advances.
            common::check_storage(
                &mut state,
                &heater.equivalent_battery(),
                &out["ebm"][step],
                step,
            );
            heater.update_results().expect("temperatures in range");
            warnings += heater.take_warnings().len();

            let result = heater.result();
            state.check(result.electric_kw, electric[step], "electric power", step);
            state.check(result.reactive_kvar, reactive[step], "reactive power", step);
            assert_eq!(result.mode, mode[step], "{name}: mode at step {step}");
            #[allow(clippy::cast_precision_loss)]
            let seconds = heater.time_in_mode_s() as f64;
            assert_eq!(
                seconds, time_in_mode[step],
                "{name}: time in mode at step {step}"
            );
            state.check(heater.setpoint_c(), setpoint[step], "setpoint", step);
            state.check(heater.deadband_k(), deadband[step], "deadband", step);
            for (i, duty) in numbers(&out["duty_cycle"][step]).iter().enumerate() {
                state.check(heater.duty_cycle()[i], *duty, "duty cycle", step);
            }
            for (i, t) in numbers(&out["tank_states"][step]).iter().enumerate() {
                state.check(
                    heater.tank().temperatures()[i],
                    *t,
                    "tank temperature",
                    step,
                );
            }
            state.check(
                heater.tank().outlet_temperature_c(),
                outlet[step],
                "outlet",
                step,
            );
            heat.check(
                heater.delivered_heat_w(),
                delivered[step],
                "heat delivered to tank",
                step,
            );
            heat.check_scaled(
                heater.sensible_gain_w(),
                sensible[step],
                HEAT_TERMS_W,
                "sensible gain",
                step,
            );
            heat.check(
                heater.tank().heat_delivered_w(),
                h_delivered[step],
                "heat in water",
                step,
            );
            heat.check_scaled(
                heater.tank().heat_loss_w(),
                h_loss[step],
                HEAT_TERMS_W,
                "tank heat loss",
                step,
            );
            heat.check(
                heater.tank().unmet_load_w(),
                h_unmet[step],
                "unmet load",
                step,
            );
        }
        assert_eq!(
            warnings as u64,
            run["warnings"].as_u64().expect("warnings"),
            "{name}: warnings"
        );
        println!(
            "{name} ({}): states {:e}, heat flows {:e}",
            run["drive"].as_str().expect("drive"),
            state.max(),
            heat.max()
        );
    }
}

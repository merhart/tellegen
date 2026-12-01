//! Gas generators and fuel cells compared with OCHRE's at every time step:
//! self-consumption of a given net power, power setpoints and limits from
//! outside, the ramp rate, a minimum operating power, the three efficiency
//! types and a dead grid.

mod common;

use common::{control, generator_spec, numbers, parse, strings, Deviation};
use tellegen_dwelling::{GasGenerator, GasGeneratorSpec, ModelOptions, TimeGrid};

/// Agreement required, relative to the larger of 1 and the reference. The
/// model is a few sums and quotients per step.
const TOLERANCE: f64 = 1e-13;

#[test]
fn gas_generators_match_ochre_at_every_step() {
    let reference = parse(include_str!("data/ochre/gas_generators.json"));
    for run in reference["runs"].as_array().expect("runs") {
        let name = run["name"].as_str().expect("a name");
        let out = &run["outputs"];
        let column = |key: &str| numbers(&out[key]);
        let electric = column("electric_kw");
        let reactive = column("reactive_kvar");
        let gas = column("gas_therms_per_hour");
        let setpoint = column("power_setpoint");
        let efficiency = column("efficiency");
        let power_input = column("power_input");
        let sensible = column("sensible_gain");
        let time_in_mode = column("time_in_mode_s");
        let mode = strings(&out["mode"]);
        let steps = electric.len();
        let time = TimeGrid {
            step_s: u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32"),
            steps,
            start_second_of_day: 0,
        };
        let spec = generator_spec(&run["generator"]);
        if name == "fuel_cell_controlled" {
            // OCHRE's fuel cell is the default one with other ratings.
            let default = GasGeneratorSpec::fuel_cell();
            assert_eq!(spec.name, default.name);
            assert_eq!(spec.efficiency_type, default.efficiency_type);
        }
        let mut generator = GasGenerator::new(&spec, &time, &ModelOptions::default())
            .expect("the generator builds");
        let net_power = (!run["net_power"].is_null()).then(|| numbers(&run["net_power"]));
        let dead_grid: Vec<u64> = run["dead_grid_steps"]
            .as_array()
            .map(|steps| steps.iter().map(|s| s.as_u64().expect("a step")).collect())
            .unwrap_or_default();
        let controls = run["control"].as_array();
        let mut deviation = Deviation::within(TOLERANCE);
        let mut warnings = 0;
        for step in 0..steps {
            let signal = controls.and_then(|c| control(&c[step]));
            let voltage = if dead_grid.contains(&(step as u64)) {
                0.0
            } else {
                1.0
            };
            generator
                .update_inputs(net_power.as_ref().map(|net| net[step]))
                .expect("a time step");
            generator
                .update_model(voltage, signal.as_ref())
                .expect("the model runs");
            warnings += generator.take_warnings().len();
            let result = generator.result();
            assert_eq!(result.mode, mode[step], "{name}: mode at {step}");
            #[allow(clippy::cast_precision_loss)]
            let seconds = generator.time_in_mode_s() as f64;
            assert_eq!(
                seconds, time_in_mode[step],
                "{name}: time in mode at {step}"
            );
            deviation.check(result.electric_kw, electric[step], "electric power", step);
            deviation.check(result.reactive_kvar, reactive[step], "reactive power", step);
            deviation.check(result.gas_therms_per_hour, gas[step], "gas power", step);
            deviation.check(
                generator.power_setpoint_kw(),
                setpoint[step],
                "setpoint",
                step,
            );
            deviation.check(generator.efficiency(), efficiency[step], "efficiency", step);
            deviation.check(
                generator.power_input_kw(),
                power_input[step],
                "power input",
                step,
            );
            deviation.check(generator.sensible_gain_w(), sensible[step], "losses", step);
        }
        assert_eq!(
            warnings as u64,
            run["warnings"].as_u64().expect("warnings"),
            "{name}"
        );
        deviation.report(name);
    }
}

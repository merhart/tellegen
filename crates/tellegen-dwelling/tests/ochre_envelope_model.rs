//! The envelope compared with OCHRE's `Envelope` on its two sample
//! buildings in Denver weather, free-floating: no equipment and no HVAC.
//! Every zone temperature, heat gain, air flow and the indoor humidity at
//! every step; every state, input and surface value at sampled steps.

mod common;

use common::{check_row, envelope_spec, parse, schedule_table, strings, Deviation};
use serde_json::Value;
use tellegen_dwelling::envelope::{Envelope, ZoneName};
use tellegen_dwelling::TimeGrid;

/// Agreement required on temperatures and humidity, relative to the larger
/// of 1 and the reference. The runs are hundreds of steps of a nonlinear
/// model, and differences in rounding carry from step to step.
const TOLERANCE: f64 = 1e-10;
/// Heat gains are small differences of long-wave radiation of several kW
/// per surface; they are compared relative to 1 kW.
const HEAT_SCALE_W: f64 = 1000.0;

fn compare_run(run: &Value) {
    let name = run["name"].as_str().expect("a name");
    let steps = usize::try_from(run["steps"].as_u64().expect("steps")).expect("usize");
    let step_s = u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32");
    let schedule = schedule_table(run);
    let mut envelope = Envelope::new(
        &envelope_spec(run),
        &TimeGrid::new(step_s, steps),
        &schedule,
    )
    .unwrap_or_else(|e| panic!("{name}: {e}"));

    let space = envelope.rc().state_space();
    assert_eq!(
        space.state_names(),
        strings(&run["state_names"]),
        "{name} states"
    );
    assert_eq!(
        space.input_names(),
        strings(&run["input_names"]),
        "{name} inputs"
    );
    let zone_names: Vec<&str> = envelope
        .zones()
        .iter()
        .map(|zone| zone.name.name())
        .collect();
    assert_eq!(zone_names, strings(&run["zone_names"]), "{name} zones");
    let mut temperature = Deviation::within(TOLERANCE);
    let mut heat = Deviation::within(TOLERANCE);
    check_row(
        &mut temperature,
        space.states(),
        &run["initial_states"],
        None,
        "initial state",
        0,
    );

    let every = &run["every"];
    let full = &run["full"];
    let full_steps: Vec<u64> = run["full_steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|s| s.as_u64().expect("a step"))
        .collect();
    let indoor = envelope
        .zones()
        .iter()
        .position(|zone| zone.name == ZoneName::Indoor)
        .expect("indoor");
    for step in 0..steps {
        envelope
            .update_inputs()
            .unwrap_or_else(|e| panic!("{name} at {step}: {e}"));
        envelope.update_model();
        envelope
            .update_results()
            .unwrap_or_else(|e| panic!("{name} at {step}: {e}"));

        let zones = envelope.zones();
        let of = |f: &dyn Fn(&tellegen_dwelling::envelope::Zone) -> f64| -> Vec<f64> {
            zones.iter().map(f).collect()
        };
        let row = |key: &str| &every[key][step];
        check_row(
            &mut temperature,
            &of(&|z| z.temperature),
            row("zone_temperature"),
            None,
            "zone temperature",
            step,
        );
        check_row(
            &mut heat,
            &envelope.net_sensible_gains_w(),
            row("net_sensible_gain"),
            Some(HEAT_SCALE_W),
            "net gain",
            step,
        );
        check_row(
            &mut temperature,
            &of(&|z| z.inf_flow),
            row("inf_flow"),
            None,
            "infiltration flow",
            step,
        );
        check_row(
            &mut heat,
            &of(&|z| z.inf_heat),
            row("inf_heat"),
            Some(HEAT_SCALE_W),
            "infiltration heat",
            step,
        );
        let zone = &zones[indoor];
        let humidity = zone
            .humidity
            .as_ref()
            .expect("the living space has humidity");
        let value = |key: &str| every[key][step].as_f64().expect("a number");
        temperature.check(
            humidity.humidity_ratio(),
            value("humidity_ratio"),
            "humidity ratio",
            step,
        );
        temperature.check(
            humidity.relative_humidity(),
            value("relative_humidity"),
            "relative humidity",
            step,
        );
        temperature.check(
            zone.forced_vent_flow,
            value("forced_vent_flow"),
            "forced ventilation flow",
            step,
        );
        temperature.check(
            zone.nat_vent_flow,
            value("nat_vent_flow"),
            "natural ventilation flow",
            step,
        );
        heat.check_scaled(
            zone.forced_vent_heat,
            value("forced_vent_heat"),
            HEAT_SCALE_W,
            "forced ventilation heat",
            step,
        );
        heat.check_scaled(
            zone.nat_vent_heat,
            value("nat_vent_heat"),
            HEAT_SCALE_W,
            "natural ventilation heat",
            step,
        );

        if let Some(at) = full_steps.iter().position(|s| *s == step as u64) {
            let space = envelope.rc().state_space();
            // Energy flows, in kWh per step, sit among the temperatures.
            check_row(
                &mut temperature,
                space.states(),
                &full["states"][at],
                None,
                "state",
                step,
            );
            let expected = full["inputs"][at].as_array().expect("inputs");
            for (k, (here, expected)) in envelope.inputs().iter().zip(expected).enumerate() {
                let expected = expected.as_f64().expect("an input");
                if space.input_names()[k].starts_with("T_") {
                    temperature.check(*here, expected, "temperature input", step);
                } else {
                    heat.check_scaled(*here, expected, HEAT_SCALE_W, &space.input_names()[k], step);
                }
            }
            let surfaces = envelope.surfaces();
            let of = |f: &dyn Fn(&tellegen_dwelling::envelope::SurfaceState) -> f64| -> Vec<f64> {
                surfaces.iter().map(f).collect()
            };
            check_row(
                &mut temperature,
                &of(&|s| s.temperature),
                &full["surface_temperature"][at],
                None,
                "surface temperature",
                step,
            );
            check_row(
                &mut heat,
                &of(&|s| s.lwr_gain),
                &full["surface_lwr_gain"][at],
                Some(HEAT_SCALE_W),
                "surface long-wave gain",
                step,
            );
            check_row(
                &mut heat,
                &of(&|s| s.radiation_to_zone),
                &full["radiation_to_zone"][at],
                Some(HEAT_SCALE_W),
                "radiation to zone",
                step,
            );
        }
    }
    temperature.report(&format!("{name}, temperatures, flows and humidity"));
    heat.report(&format!("{name}, heat in kW"));
}

#[test]
fn free_floating_envelopes_match_ochre() {
    let reference = parse(include_str!("data/ochre/envelope.json"));
    for run in reference["runs"].as_array().expect("runs") {
        compare_run(run);
    }
}

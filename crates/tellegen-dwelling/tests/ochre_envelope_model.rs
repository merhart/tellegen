//! The envelope compared with OCHRE's `Envelope` on its two sample
//! buildings in Denver weather, free-floating: no equipment and no HVAC.
//! Every zone temperature, heat gain, air flow and the indoor humidity at
//! every step; every state, input and surface value at sampled steps.

mod common;

use common::{boundary_spec, numbers, parse, strings, Deviation};
use serde_json::Value;
use tellegen_dwelling::envelope::{
    Envelope, EnvelopeSpec, ExternalRadiation, InfiltrationMethod, InternalRadiation, Location,
    OccupancySpec, ZoneName, ZoneSpec,
};
use tellegen_dwelling::{ScheduleTable, TimeGrid};

/// Agreement required on temperatures and humidity, relative to the larger
/// of 1 and the reference. The runs are hundreds of steps of a nonlinear
/// model, and differences in rounding carry from step to step.
const TOLERANCE: f64 = 1e-10;
/// Heat gains are small differences of long-wave radiation of several kW
/// per surface; they are compared relative to 1 kW.
const HEAT_SCALE_W: f64 = 1000.0;

fn zone_spec(name: &str, zone: &Value) -> ZoneSpec {
    let number = |key: &str| zone.get(key).and_then(Value::as_f64);
    let method =
        zone.get("Infiltration Method")
            .and_then(Value::as_str)
            .map(|method| match method {
                "ASHRAE" => InfiltrationMethod::Ashrae,
                "ELA" => InfiltrationMethod::Ela,
                "ACH" => InfiltrationMethod::Ach,
                other => panic!("unknown infiltration method {other}"),
            });
    let coefficient = |key: &str| number(key).expect("an ASHRAE coefficient");
    ZoneSpec {
        name: match name {
            "Indoor" => ZoneName::Indoor,
            "Foundation" => ZoneName::Foundation,
            "Garage" => ZoneName::Garage,
            "Attic" => ZoneName::Attic,
            other => panic!("unknown zone {other}"),
        },
        volume_m3: number("Volume (m^3)").expect("a volume"),
        thermal_mass_multiplier: number("Thermal Mass Multiplier").unwrap_or(7.0),
        infiltration_method: method,
        ashrae: (method == Some(InfiltrationMethod::Ashrae))
            .then(|| ["inf_n_i", "inf_sft", "inf_c", "inf_Cs", "inf_Cw"].map(coefficient)),
        ela_cm2: number("ELA (cm^2)"),
        ela_stack_coefficient: number("ELA stack coefficient (L/s/cm^4/K)"),
        ela_wind_coefficient: number("ELA wind coefficient (L/s/cm^4/(m/s))"),
        air_changes_per_hour: number("Air Changes (1/hour)"),
        balanced_ventilation: zone
            .get("Balanced Ventilation")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        sensible_recovery_efficiency: number("Sensible Recovery Efficiency (-)").unwrap_or(0.0),
        latent_recovery_efficiency: number("Latent Recovery Efficiency (-)").unwrap_or(0.0),
        enable_humidity: None,
    }
}

fn envelope_spec(run: &Value) -> EnvelopeSpec {
    let average = |key: &str| run["location"][key].as_f64().expect("an average");
    let mut occupancy = OccupancySpec::default();
    let share = |key: &str, default: f64| {
        run["occupancy"]
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(default)
    };
    occupancy.gain_per_occupant_w = share("Gain per Occupant (W)", occupancy.gain_per_occupant_w);
    occupancy.convective_gain_fraction = share(
        "Convective Gain Fraction (-)",
        occupancy.convective_gain_fraction,
    );
    occupancy.radiative_gain_fraction = share(
        "Radiative Gain Fraction (-)",
        occupancy.radiative_gain_fraction,
    );
    occupancy.latent_gain_fraction =
        share("Latent Gain Fraction (-)", occupancy.latent_gain_fraction);
    EnvelopeSpec {
        zones: run["zones"]
            .as_object()
            .expect("zones")
            .iter()
            .map(|(name, zone)| zone_spec(name, zone))
            .collect(),
        boundaries: run["boundaries"]
            .as_array()
            .expect("boundaries")
            .iter()
            .map(boundary_spec)
            .collect(),
        location: Location {
            average_wind_speed_m_per_s: average("Average Wind Speed (m/s)"),
            average_ambient_temperature_c: average("Average Ambient Temperature (C)"),
            average_ground_temperature_c: average("Average Ground Temperature (C)"),
        },
        occupancy,
        initial_indoor_temperature_c: run["initial_indoor_temperature_c"]
            .as_f64()
            .expect("a temperature"),
        external_radiation: match run["external_radiation"].as_str().expect("a method") {
            "full" => ExternalRadiation::Full,
            "linear" => ExternalRadiation::Linear,
            "none" => ExternalRadiation::None,
            other => panic!("unknown method {other}"),
        },
        internal_radiation: match run["internal_radiation"].as_str().expect("a method") {
            "full" => InternalRadiation::Full,
            "none" => InternalRadiation::None,
            other => panic!("unknown method {other}"),
        },
        component_loads: run["component_loads"].as_bool().expect("a flag"),
    }
}

/// Compare a row of values that may hold nulls: OCHRE keeps no temperature
/// for a surface on the ground.
fn check_row(
    deviation: &mut Deviation,
    here: &[f64],
    expected: &Value,
    scale: Option<f64>,
    what: &str,
    step: usize,
) {
    let expected = expected.as_array().expect("a row");
    assert_eq!(here.len(), expected.len(), "{what} at {step}");
    for (k, (here, expected)) in here.iter().zip(expected).enumerate() {
        let Some(expected) = expected.as_f64() else {
            continue;
        };
        let what = format!("{what} {k}");
        match scale {
            Some(scale) => deviation.check_scaled(*here, expected, scale, &what, step),
            None => deviation.check(*here, expected, &what, step),
        }
    }
}

fn compare_run(run: &Value) {
    let name = run["name"].as_str().expect("a name");
    let steps = usize::try_from(run["steps"].as_u64().expect("steps")).expect("usize");
    let step_s = u32::try_from(run["step_s"].as_u64().expect("step_s")).expect("u32");
    let mut schedule = ScheduleTable::new();
    for (column, values) in run["schedule"].as_object().expect("a schedule") {
        schedule.insert(column.clone(), numbers(values));
    }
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

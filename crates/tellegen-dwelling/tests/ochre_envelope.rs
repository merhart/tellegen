//! The boundaries of OCHRE's two sample buildings compared with the
//! `Boundary` objects OCHRE builds for them: every node, capacitance and
//! resistance, and every property of both surfaces, at two time steps, with
//! and without the linear stand-in for exterior radiation.

mod common;

use common::{numbers, parse, Deviation};
use serde_json::Value;
use tellegen_dwelling::envelope::{Boundary, BoundarySpec, Location, Surface};

/// Agreement required, relative to the larger of 1 and the reference. The
/// values are sums, quotients and a few powers of the properties.
const TOLERANCE: f64 = 1e-13;

fn spec(boundary: &Value) -> BoundarySpec {
    let properties = &boundary["properties"];
    let number = |key: &str| properties.get(key).and_then(Value::as_f64);
    let list = |key: &str| properties.get(key).map(numbers);
    let text = |key: &str| properties[key].as_str().expect("a label").to_owned();
    BoundarySpec {
        name: boundary["name"].as_str().expect("a name").to_owned(),
        label: text("Boundary Label"),
        area_m2: list("Area (m^2)").expect("areas"),
        exterior_zone_label: text("Exterior Zone Label"),
        interior_zone_label: text("Interior Zone Label"),
        resistances: list("Resistances").unwrap_or_default(),
        capacitances: list("Capacitances").unwrap_or_default(),
        u_factor: number("U Factor (W/m^2-K)"),
        shgc: number("SHGC (-)"),
        shading_fraction: number("Shading Fraction (-)"),
        exterior_emissivity: number("Exterior Emissivity (-)"),
        interior_emissivity: number("Interior Emissivity (-)"),
        exterior_solar_absorptivity: number("Exterior Solar Absorptivity (-)"),
        interior_solar_absorptivity: number("Interior Solar Absorptivity (-)"),
        exterior_film_resistance: number("Exterior Film Resistance (m^2-K/W)"),
        interior_film_resistance: number("Interior Film Resistance (m^2-K/W)"),
        tilt_deg: number("Tilt (deg)"),
        azimuth_deg: list("Azimuth (deg)"),
        radiant_barrier: properties
            .get("Radiant Barrier")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

fn compare_surface(surface: &Surface, expected: &Value, deviation: &mut Deviation, what: &str) {
    assert_eq!(surface.zone_label, expected["zone_label"], "{what} zone");
    assert_eq!(
        surface.is_exterior, expected["is_exterior"],
        "{what} exterior"
    );
    assert_eq!(surface.node, expected["node"], "{what} node");
    assert_eq!(
        surface.iterations as u64,
        expected["iterations"].as_u64().expect("a count"),
        "{what}"
    );
    let value = |key: &str| expected[key].as_f64();
    let mut check = |here: Option<f64>, key: &str| match (here, value(key)) {
        (Some(here), Some(there)) => deviation.check(here, there, key, 0),
        (None, None) => {}
        other => panic!("{what} {key}: {other:?}"),
    };
    check(Some(surface.area), "area");
    check(Some(surface.emissivity), "emissivity");
    check(Some(surface.absorptivity), "absorptivity");
    check(surface.transmittance, "transmittance");
    check(Some(surface.res_film), "res_film");
    check(surface.e_factor, "e_factor");
    check(Some(surface.radiation_frac), "radiation_frac");
    check(Some(surface.res_total), "res_total");
    check(Some(surface.radiation_res), "radiation_res");
    check(surface.tilt_deg, "tilt");
    check(Some(surface.sky_view_factor), "sky_view_factor");
    assert_eq!(
        surface.azimuths_deg,
        (!expected["azimuths"].is_null()).then(|| numbers(&expected["azimuths"])),
        "{what} azimuths"
    );
}

fn compare_boundary(here: &Boundary, expected: &Value, deviation: &mut Deviation) {
    let what = here.name.as_str();
    deviation.check(
        here.area,
        expected["area"].as_f64().expect("an area"),
        "area",
        0,
    );
    let nodes: Vec<&str> = expected["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n.as_str().expect("a node"))
        .collect();
    assert_eq!(here.nodes, nodes, "{what} nodes");
    let capacitors = expected["capacitors"].as_array().expect("capacitors");
    assert_eq!(here.capacitors.len(), capacitors.len(), "{what} capacitors");
    for ((node, c), expected) in here.capacitors.iter().zip(capacitors) {
        assert_eq!(node, expected[0].as_str().expect("a node"), "{what}");
        deviation.check(
            *c,
            expected[1].as_f64().expect("a capacitance"),
            "capacitance",
            0,
        );
    }
    let resistors = expected["resistors"].as_array().expect("resistors");
    assert_eq!(here.resistors.len(), resistors.len(), "{what} resistors");
    for ((a, b, r), expected) in here.resistors.iter().zip(resistors) {
        assert_eq!(a, expected[0].as_str().expect("a node"), "{what}");
        assert_eq!(b, expected[1].as_str().expect("a node"), "{what}");
        deviation.check(
            *r,
            expected[2].as_f64().expect("a resistance"),
            "resistance",
            0,
        );
    }
    compare_surface(&here.ext_surface, &expected["ext_surface"], deviation, what);
    match (&here.int_surface, &expected["int_surface"]) {
        (None, Value::Null) => {}
        (Some(surface), expected) if !expected.is_null() => {
            compare_surface(surface, expected, deviation, what);
        }
        _ => panic!("{what}: one side has an interior surface and the other has none"),
    }
}

#[test]
fn boundaries_of_the_sample_buildings_match_ochre() {
    let reference = parse(include_str!("data/ochre/envelope_boundaries.json"));
    for building in reference["buildings"].as_array().expect("buildings") {
        let name = building["name"].as_str().expect("a name");
        let step_s = u32::try_from(building["step_s"].as_u64().expect("step_s")).expect("u32");
        let average = |key: &str| building["location"][key].as_f64().expect("an average");
        let location = Location {
            average_wind_speed_m_per_s: average("Average Wind Speed (m/s)"),
            average_ambient_temperature_c: average("Average Ambient Temperature (C)"),
            average_ground_temperature_c: average("Average Ground Temperature (C)"),
        };
        let mut deviation = Deviation::within(TOLERANCE);
        let boundaries = building["boundaries"].as_array().expect("boundaries");
        for boundary in boundaries {
            let spec = spec(boundary);
            for (linear, key) in [(false, "full"), (true, "linear_exterior_radiation")] {
                let here =
                    Boundary::new(&spec, &location, step_s, linear).expect("the boundary builds");
                compare_boundary(&here, &boundary[key], &mut deviation);
            }
        }
        println!(
            "{name}: {} boundaries, largest relative deviation {:e}",
            boundaries.len(),
            deviation.max()
        );
    }
}

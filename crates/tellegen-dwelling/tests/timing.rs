//! How long whole dwellings take: the dwellings OCHRE builds from its
//! sample buildings, with their day of schedule repeated into a long run.
//!
//! Ignored by default, because a timing is no test. Run it with
//!
//! ```text
//! cargo test --profile release-py -p tellegen-dwelling --test timing -- --ignored --nocapture
//! ```
//!
//! `release-py` is built for speed; `--release` is the profile of the
//! browser module, built for size. Each line ends with a checksum over
//! every result of the run, bit for bit: a change that is meant to save
//! time and nothing else must leave it as it was.

mod common;

use std::hint::black_box;
use std::time::Instant;

use common::{house, parse};
use tellegen_dwelling::{Dwelling, StepInputs};

/// FNV-1a over the bits of a run's results.
struct Checksum(u64);

impl Checksum {
    fn add(&mut self, value: f64) {
        for byte in value.to_bits().to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

#[test]
#[ignore = "a timing, not a test"]
fn whole_dwellings_over_a_long_run() {
    let reference = parse(include_str!("data/ochre/dwelling.json"));
    // (run, how often its schedule is repeated): a year at 15 minutes, and
    // about a month at one minute.
    let cases = [
        ("resstock_winter_15min", 365),
        ("resstock_summer_15min", 365),
        ("beopt_summer_1min", 180),
        ("resstock_winter_1min", 180),
    ];
    for (name, repeats) in cases {
        let run = reference["runs"]
            .as_array()
            .expect("runs")
            .iter()
            .find(|run| run["name"] == name)
            .expect("the run");
        // `TIMING_BUILDS=1 TIMING_SCALE=4` leaves the stepping to a profiler.
        let setting = |key: &str, default: u32| -> u32 {
            std::env::var(key)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let (spec, schedule) = house(run, repeats * setting("TIMING_SCALE", 1) as usize);
        let steps = spec.time.steps;
        let started = Instant::now();
        let builds = setting("TIMING_BUILDS", 20);
        for _ in 0..builds {
            black_box(Dwelling::new(black_box(&spec), &schedule).expect("a dwelling"));
        }
        let build_us = started.elapsed().as_secs_f64() * 1e6 / f64::from(builds);

        let mut dwelling = Dwelling::new(&spec, &schedule).expect("a dwelling");
        let inputs = StepInputs::default();
        let mut checksum = Checksum(0xcbf2_9ce4_8422_2325);
        let started = Instant::now();
        for step in 0..steps {
            let result = dwelling
                .step(&inputs)
                .unwrap_or_else(|e| panic!("{name} at {step}: {e}"));
            checksum.add(result.electric_kw);
            checksum.add(result.reactive_kvar);
            checksum.add(result.gas_therms_per_hour);
            checksum.add(result.indoor_temperature_c.unwrap_or(0.0));
            for device in &result.equipment {
                checksum.add(device.electric_kw);
            }
            black_box(&result);
        }
        let elapsed = started.elapsed().as_secs_f64();
        #[allow(clippy::cast_precision_loss)]
        let per_step_us = elapsed * 1e6 / steps as f64;
        println!(
            "{name}: {steps} steps of {} s, {} devices: build {build_us:.0} us, \
             step {per_step_us:.2} us, {:.2} s in all, checksum {:016x}",
            spec.time.step_s,
            spec.equipment.len(),
            elapsed,
            checksum.0
        );
    }
}

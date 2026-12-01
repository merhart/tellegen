# tellegen-dwelling

Residential dwelling load models, stepped in time: the active and reactive
power a household draws at its meter at each time step, given the voltage
there and optional control signals.

The models are translations of [OCHRE](https://github.com/NREL/OCHRE) 0.9.2
(NREL, BSD-3-Clause, `licenses/OCHRE-LICENSE`) into Rust, so they run
natively and in WebAssembly. OCHRE is not a dependency. It supplies the
reference files under `tests/data/ochre`, and the tests compare every time step
with them. `validation/dwelling` in the repository holds the pinned OCHRE
environment and the script that writes those files.

Translated so far:

- the equipment base: modes, minimum on and off times, the ZIP voltage model
  and OCHRE's ZIP table;
- scheduled loads, lighting and an electric vehicle as a charging profile,
  with external control (load fraction, power and gas setpoints);
- the dwelling update: totals, end-use sums, control by end use or by device,
  and the handling of a dead grid.

- the state-space model and RC thermal networks, with their own matrix
  exponential, that later devices are built from;
- the stratified water tank: draws, heat injected by node, inversion mixing;
- the electric resistance water heater: thermostat control of two elements,
  ideal capacity at longer time steps, scheduled and external setpoint,
  deadband and maximum power.

- the heat pump water heater: a heat pump whose capacity and efficiency
  follow the air around it and the water at its condenser, with the two
  elements as backup and on their own in cold surroundings.
- the gas generator and fuel cell: self-consumption of the dwelling's net
  power or a setpoint from outside, with a ramp rate and three efficiency
  types.
- gas and tankless water heaters: a tank with a burner, and OCHRE's
  electric and gas-fired heaters without a tank.
- the battery: scheduled power or state of charge, self-consumption of the
  dwelling's net power, external setpoints, an efficiency that depends on
  power, and capacity fade with rainflow cycle counting. In a dwelling it
  carries the house through a grid outage while it can.

- the electric vehicle: it charges during parking events the caller gives,
  with its own state of charge, charge it missed carried to the next
  arrival, and control by delay, power, rate of charge and maximum state of
  charge.

- the PV system: a given power series behind an inverter, with clipping at
  its rating, curtailment, reactive power by setpoint or power factor and
  the three inverter priorities. In a dwelling a battery sees its power.
- event-based appliances (washer, dryer, dishwasher, range): runs read from
  the power schedule, each at its mean power, with a delay signal.
- the humidity of a zone's air and the psychrometric functions behind it.
- the building envelope: walls, roofs, floors, windows and furniture as RC
  chains between the zones (living space, attic, garage, foundation), solar
  gains, long-wave radiation outdoors and between the surfaces of a zone,
  infiltration, forced and natural ventilation, and the indoor humidity. It
  runs by itself, with heating and cooling equipment, or inside a dwelling.
- heating and cooling equipment acting on the envelope: gas and electric
  furnaces, boilers, baseboards, air conditioners and heat pumps with one,
  two or four speeds, a backup element, defrosting and ducts; behind a
  thermostat or with ideal capacity.
- whole dwellings: with an `envelope` in its description a dwelling computes
  its indoor temperature, its devices warm it, and the result matches the
  `Dwelling` OCHRE builds from a building file.
- the equivalent battery model: every device that stores energy also
  reports itself as a battery (energy, range, maximum power, efficiency,
  baseline power), so a controller can treat them alike.

Not translated yet: OCHRE's sampling of vehicle parking events, the conversion of weather into PV power, duty cycle control, and for HVAC the duct efficiency of ASHRAE 152.

```rust
use tellegen_dwelling::{Dwelling, DwellingSpec, ScheduleTable, StepInputs};

let spec = DwellingSpec::from_json(
    r#"{
        "time": { "step_s": 60, "steps": 3 },
        "equipment": [{ "kind": "scheduled", "name": "MELs" }]
    }"#,
)
.expect("a dwelling description");
let mut schedule = ScheduleTable::new();
schedule.insert("MELs (kW)", vec![0.2, 0.0, 0.5]);

let mut dwelling = Dwelling::new(&spec, &schedule).expect("a dwelling");
let step = dwelling.step(&StepInputs::default()).expect("a time step");
println!("{} W, {} var", step.power_w(), step.reactive_var());
```

A step of a whole house takes 3 to 8 microseconds, a year at 15 minutes a
quarter of a second; `tests/timing.rs` measures it, and `docs/src/dwelling.md`
says what keeps it there.

The library has no clock, no filesystem access and no randomness. The default
options reproduce OCHRE 0.9.2, including two behaviors of its voltage model
that the crate documentation describes; `ModelOptions` changes them.

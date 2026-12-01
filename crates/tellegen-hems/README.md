# tellegen-hems

A test bench for home energy management strategies. A scenario holds a
dwelling, its schedules and the signals a strategy reacts to; the bench steps
the dwelling, asks the strategy for one decision per time step, and computes
the metrics. Every strategy is compared with the same dwelling left to its
devices' own control.

The dwelling is [`tellegen-dwelling`](../tellegen-dwelling): translations of
NREL's OCHRE models, compared with OCHRE at every time step. The strategy is
outside this crate and replaceable.

## A scenario

```json
{
  "name": "a day",
  "dwelling": {
    "time": { "step_s": 900, "steps": 96 },
    "equipment": [
      { "kind": "scheduled", "name": "MELs" },
      { "kind": "pv", "capacity_kw": 4.0 },
      { "kind": "battery" }
    ]
  },
  "schedule": { "MELs (kW)": [], "PV (kW)": [] },
  "signals": {
    "import_price": [],
    "export_price": [],
    "price_horizon_steps": 8
  }
}
```

`dwelling` and `schedule` are those of `tellegen-dwelling`. `signals` holds one
value per time step for the import and export price, the voltage at the meter
(0 for a dead grid) and the indoor temperatures the devices need. An empty
series stands for its default.

## A strategy

Before each step the strategy gets an observation and returns an action.

The observation holds the step and the time of day, the prices of the step
and of as many steps ahead as `price_horizon_steps` allows, the voltage, the
power at the meter in the step before, and every device: its power and mode
in the step before, and, when it stores energy, its storage view as it stands
now (energy, range, maximum power, efficiency, baseline power). An electric
vehicle also says whether it is parked, an event-based appliance which run is
pending.

The action is an object of control signals by device name or end-use name, in
the fields of `tellegen_dwelling::Control`:

```json
{ "Battery": { "p_setpoint_kw": -2.0 }, "Water Heating": { "setpoint_c": 55.0 } }
```

An empty object leaves every device to its own control. A name that is
neither a device nor an end use of the dwelling stops the run.

The strategy does not see the load or the PV power of the step it decides
for, only those of the step before. Prices ahead are the only forecast the
bench hands out; any other forecast is the strategy's own work.

In Rust a strategy implements `Controller`, or is a closure:

```rust
use tellegen_hems::{compare, Action, Observation, Scenario};

let scenario = Scenario::from_json(&std::fs::read_to_string("day.json")?)?;
let mut strategy = |observation: &Observation| -> Result<Action, String> {
    Ok(Action::new())
};
let comparison = compare(&scenario, &mut strategy)?;
println!("{} against {}", comparison.controlled.metrics.cost, comparison.baseline.metrics.cost);
```

From any other language it is a function from the observation's JSON to the
action's JSON, given to `run_json`, which returns the comparison as JSON.

## The metrics

| Metric | Meaning |
| --- | --- |
| `import_kwh`, `export_kwh` | energy across the meter |
| `cost` | import at its price less export at its price |
| `peak_import_kw`, `peak_export_kw` | highest power in a time step |
| `gas_therms` | gas burned by generators, furnaces, boilers and water heaters; it has no price in `cost` |
| `pv_generation_kwh` | what the PV systems generated |
| `self_consumption` | share of the PV generation used on site |
| `self_sufficiency` | share of the consumption met on site |
| `unmet_hot_water_kwh` | heat fixtures asked for and the tank could not give |
| `unmet_ev_charge_kwh` | charge vehicles lacked on arrival beyond empty |
| `cold_degree_hours`, `warm_degree_hours` | how far and how long the living space was beyond the heating or cooling setpoint of the schedule, in kelvin hours; for a dwelling with an envelope |
| `battery_throughput_kwh` | energy through the batteries, both ways |
| `battery_capacity_change_kwh` | change in the batteries' nominal capacity |
| `islanded_steps`, `dark_steps` | dead-grid steps the dwelling stayed on, or not |
| `warnings` | warnings of the device models |

A run also returns the power at the meter in every step.

## What it does not do yet

The bench has no wasm binding of its own, runs one dwelling, and knows no
network: the voltage is an input, not the result of a power flow. Heating and
cooling equipment has no storage view yet; a strategy sees the indoor
temperature (`indoor_temperature_c`) and steers it by setpoint or capacity.

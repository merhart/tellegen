# Dwelling load models

`tellegen-dwelling` computes the active and reactive power a household draws
at its meter, one time step at a time. Each step takes the per-unit voltage at
the meter and optional control signals, so a power flow can use a dwelling as
a load that changes with time, and a home energy management strategy can steer
it.

The crate stands alone: it depends on neither the engine nor PowerIO, and
nothing in the browser packages or the demo uses it yet.

## Where the models come from

The models are translations of [OCHRE](https://github.com/NREL/OCHRE) 0.9.2,
NREL's residential energy model, into Rust. OCHRE itself is Python and cannot
run in the browser. It is not a dependency: it supplies reference results, and
the crate's tests compare every time step with them.

Translated so far:

| OCHRE | Here |
| --- | --- |
| `Equipment`: modes, minimum on and off times, ZIP voltage model | the base every device shares |
| `ZIP Parameters.csv` | `ZipModel::table()` |
| `ScheduledLoad`, `LightingLoad`, `ScheduledEV` | `ScheduledLoad` |
| `Dwelling.update`: totals, end-use sums, control signals, dead grid | `Dwelling::step` |
| `StateSpaceModel`, `RCModel`, `OneNodeRCModel` | `model::StateSpaceModel`, `model::RcModel` |
| `StratifiedWaterModel`, `OneNodeWaterModel`, `TwoNodeWaterModel` | `model::StratifiedWaterModel` |
| `HumidityModel`, and the PsychroLib functions it calls | `model::HumidityModel`, `model::psychro` |
| `Boundary`, `BoundarySurface` and their helpers in `utils/envelope.py` | `envelope::Boundary` |
| `Zone`, `Envelope` | `envelope::Zone`, `envelope::Envelope` |
| `calculate_shr`, `coil_ao_factor`, `coil_bypass_factor` in `utils/equipment.py` | `model::coil` |
| `HVAC` and its classes: furnaces, boilers, baseboards, air conditioners, heat pumps | `Hvac` |
| `WaterHeater`, `ElectricResistanceWaterHeater`, `HeatPumpWaterHeater`, `GasWaterHeater`, `TanklessWaterHeater`, `GasTanklessWaterHeater` | `WaterHeater` |
| `Generator`, `Battery` | `Battery` |
| `Generator`, `GasGenerator`, `GasFuelCell` | `GasGenerator` |
| `EventBasedLoad`, `ElectricVehicle` with a given `event_schedule` | `ElectricVehicle` |
| `PV` with a given power schedule | `Pv` |
| `EventBasedLoad` with runs from the schedule | `EventLoad` |

OCHRE samples a vehicle's parking events from charging data; here the caller
gives them, and that sampling is not translated. Neither is duty cycle
control of a water heater or of heating and cooling equipment from outside.

A dwelling may have an `envelope`. Then it computes its indoor temperature
and humidity, its devices give their heat to the living space, the water
heater stands in it, and heating and cooling equipment (`"kind": "hvac"`)
acts on it. OCHRE's initialization run before the first time step is not
translated; the indoor temperature at the start is given. A heat pump with
more than one speed takes its capacity, efficiency and sensible heat ratio
per speed; `HvacSpec::set_multispeed` fills them from OCHRE's `HVAC
Multispeed Parameters.csv` for a rated efficiency such as "17.0 SEER". Of
the HVAC module one thing is left to the caller, the efficiency of the
ducts, which OCHRE computes by ASHRAE 152; and nothing is offered for
OCHRE's equivalent battery model of HVAC, which OCHRE marks as unfinished.

## Describe a dwelling

A dwelling is a time grid and a list of devices. Devices update in the order
given.

```json
{
  "time": { "step_s": 60, "steps": 1440 },
  "equipment": [
    { "kind": "scheduled", "name": "MELs" },
    { "kind": "scheduled", "name": "Indoor Lighting", "end_use": "lighting" },
    { "kind": "scheduled", "name": "Refrigerator", "min_on_s": 300 }
  ]
}
```

A scheduled load reads its power from the schedule table, which travels beside
the description. The columns carry OCHRE's names and units: `MELs (kW)` for
electric power and `Gas Grill (therms/hour)` for gas. A device may have
either or both. Every column holds one value per time step; bringing a
schedule onto the time grid is the caller's work.

An electric resistance water heater is a tank with a setpoint:

```json
{
  "kind": "electric_resistance_water_heater",
  "tank": { "volume_l": 189.27, "height_m": 1.22, "ua_w_per_k": 2.1 },
  "setpoint_c": 51.67
}
```

The fields carry OCHRE's properties and defaults: a two-node tank, 4500 W
elements, a 5.56 K deadband. `nodes` selects one, two or more tank nodes; with
twelve, the elements sit at nodes 3 and 10. The heater reads the schedule
columns `Water Heating (L/min)`, `Clothes Washer (L/min)`,
`Dishwasher (L/min)`, `Mains Temperature (C)` and `Zone Temperature (C)`, and
`Water Heating Setpoint (C)`, `Water Heating Deadband (C)` and
`Water Heating Max Power (kW)` when they exist.

At time steps under five minutes the heater switches its elements with a
thermostat. From five minutes on it runs at ideal capacity, as OCHRE does: it
delivers the heat the tank needs in the step, as a share of the step for each
element. `use_ideal_capacity` overrides the choice; thermostat control is
refused at steps of fifteen minutes and more.

A heat pump water heater adds a nominal coefficient of performance:

```json
{
  "kind": "heat_pump_water_heater",
  "tank": { "volume_l": 189.27, "height_m": 1.22, "ua_w_per_k": 2.1 },
  "setpoint_c": 51.67,
  "cop": 3.3
}
```

Its tank has twelve nodes by default; one or two are the alternatives. The
heat pump's capacity and efficiency follow the wet bulb temperature around it
and the water temperature at its condenser, so it also reads the schedule
column `Zone Wet Bulb Temperature (C)`, or takes
`indoor_wet_bulb_temperature_c` with a step. The two resistance elements help
when the top of the tank falls far below the setpoint, and run alone when the
surroundings are below 7.2 or above 43.3 degrees C; `hp_only_mode` keeps them
off. The heat pump runs for at least ten minutes once started. It takes its
heat from the room, so its sensible gain is negative, and it draws 1 W on
standby. It accepts the control signals of a resistance water heater.

A gas water heater (`"kind": "gas_water_heater"`) is a tank with one burner
and an `energy_factor`. Below 0.7 OCHRE takes it for a heater with a standing
pilot that needs no electricity, and it keeps burning when the grid is dead.
A tankless water heater (`"kind": "tankless_water_heater"`) has a `name`, a
setpoint and a capacity of 20 kW unless given; with `gas_parasitic_power_w`
it burns gas and draws that electric power at all times. Read what the
comparison found about OCHRE's tankless heater before controlling one.

A gas generator (`"kind": "gas_generator"`) needs no field either: 6 kW at an
efficiency of 0.95, rising by 0.1 kW per minute, as OCHRE's parameter file
has it. It generates only: in `self_consumption_mode` what brings the
dwelling's net power within its import and export limits, otherwise what a
`p_setpoint_kw` signal asks for, and it burns gas for it. With the name "Gas
Fuel Cell" and `"efficiency_type": {"curve": [[0, 0], [0.5, 1], [1, 1]]}` it
is OCHRE's fuel cell. It accepts the signals `p_setpoint_kw`,
`self_consumption_mode`, `max_import_limit_kw` and `max_export_limit_kw`. In
a dwelling it updates last, with the batteries, and carries the house through
an outage where its capacity and ramp rate allow.

A battery needs no field at all; every one has the default of OCHRE's battery
parameter file (10 kWh, 5 kW, state of charge between 0.15 and 0.95):

```json
{ "kind": "battery", "self_consumption_mode": true, "capacity_kwh": 13.5 }
```

Without self-consumption it follows the schedule column
`Battery Electric Power (kW)`, positive when charging, or `Battery SOC (-)`
when there is no power column. With it, the battery offsets the power of the
dwelling's other devices to hold the dwelling's import under `import_limit_kw`
and its export under `export_limit_kw`, both zero by default. Scheduled
columns `Battery Min SOC (-)`, `Battery Max SOC (-)`,
`Battery Max Import Limit (kW)` and `Battery Max Export Limit (kW)` move those
bounds in time. A dwelling updates its batteries after its other devices,
wherever the description lists them.

Capacity fades with calendar age and cycling. That step runs once a day, at
midnight, so the time grid's `start_second_of_day` matters for runs longer
than a day; `"enable_degradation": false` turns it off.

An electric vehicle charges while it is parked at home. The caller gives the
parking events, in order and without overlap:

```json
{
  "kind": "electric_vehicle",
  "vehicle_type": "bev",
  "charging_level": "level2",
  "capacity_kwh": 60,
  "events": [
    { "start_s": 63420, "end_s": 112200, "start_soc": 0.45 },
    { "start_s": 151200, "end_s": 198000, "start_soc": 0.3 }
  ]
}
```

Times are seconds from the start of the run and are rounded to the nearest
time step. On arrival the vehicle takes the event's state of charge and
charges at full power until it is full or leaves. `range_miles` can stand in
for the capacity, at 325 Wh per mile, and `max_power_kw` replaces the default
power of the charging level. If the vehicle leaves with less charge than full
power would have given it, because charging was delayed, limited or cut by a
dead grid, it arrives that much lower the next time; what would take it below
empty is reported as unmet load. A vehicle can also be given as a scheduled
charging profile, a scheduled load with `"end_use": "ev"`.

A PV system takes its AC power from the schedule column `PV (kW)`, negative
when generating:

```json
{ "kind": "pv", "capacity_kw": 6.0, "inverter_capacity_kva": 5.0 }
```

The inverter holds the apparent power within its rating. When active and
reactive power together exceed it, `inverter_priority` decides which gives
way: `var` (OCHRE's default) serves reactive power first, `watt` active power
first, and `cpf` reduces both by the same ratio. `inverter_min_pf`, 0.8 by
default, bounds the reactive power in that case only. OCHRE can also compute
the power from weather with NREL's PVWatts model; that is not translated, so
the series has to come from measurements or another tool. A battery in the
same dwelling is told the PV power, which `charge_solar_only` needs.

A washing machine, a dryer, a dishwasher and a cooking range run in events:

```json
{ "kind": "event_based", "name": "Dishwasher" }
```

Its runs are the stretches of power in the schedule column
`Dishwasher (kW)`. OCHRE gives each run one power, the mean over its stretch,
so a run's energy is kept but not its shape. A delay signal moves the run in
turn, start and end alike, and can be repeated without limit: a latest
finishing time is for the controller to keep. A delay does not move the runs
after it, so a run delayed into the next one shortens or swallows that one.
Nor does it move the hot water a washer or dishwasher draws, where those
columns are used: the tank reads them at their scheduled time.

`zip` chooses the device's ZIP data: `"table"` (the default) takes the row of
OCHRE's ZIP table for the device's name, as an OCHRE dwelling does; `"none"`
gives no reactive power; `{"custom": {...}}` states the seven values.

## Step it

`Dwelling::step` takes `StepInputs`:

- `voltage_pu`: per-unit voltage at the meter, 1 when absent. Zero is a dead
  grid: the dwelling switches its electric devices off, and gas-fired devices
  keep running.
- `indoor_temperature_c`: the air around the water heater. An OCHRE dwelling
  takes it from its envelope, and so does a dwelling here that has one.
  Without an envelope the host gives it here, or leaves it out and the
  schedule column `Zone Temperature (C)` is used.
- `control`: signals by device name or by end-use name (`Water Heating`,
  `EV`, `Battery`, `Lighting`, `Other`). A device takes the signal under its own name, else
  the one under its end use. A scheduled load accepts `load_fraction`,
  `p_setpoint_kw` and `gas_setpoint_therms_per_hour`. A water heater accepts
  `setpoint_c`, `deadband_k`, `max_power_kw` and a `load_fraction` of 0 (off)
  or 1. A setpoint above the heater's maximum tank temperature is lowered to
  it, with a warning. Each of the three replaces a scheduled value for that
  step only; without a schedule column it stays until changed again. A
  battery accepts `p_setpoint_kw` (charge when positive), `soc` (the state of
  charge to reach by the end of the step), `min_soc`, `max_soc`,
  `self_consumption_mode`, `max_import_limit_kw` and `max_export_limit_kw`.
  A power setpoint overrides the rest for the step. The limits and the mode
  stay as set, so a minimum state of charge given once keeps the battery from
  discharging below it from then on. An electric vehicle accepts
  `delay_steps` (put the start of charging off; ignored once it has started),
  `max_power_kw`, `p_setpoint_kw` or `soc_rate_per_hour` (the charging power
  from now on), `max_soc` and a `load_fraction` of 0 or 1. The power and the
  maximum state of charge stay as set. The power is not held to the
  charger's rating, and a maximum state of charge below the present one
  stops the run with an error, as it stops OCHRE. A PV system accepts
  `p_setpoint_kw` (the most to generate, as a negative power),
  `p_curtailment_kw` or `p_curtailment_pct`, `q_setpoint_kvar` or
  `power_factor`, and `inverter_priority`. The curtailment and the reactive
  power hold for the step; the priority stays as set. An event-based
  appliance accepts `delay_steps` (ignored once the run has started),
  `p_setpoint_kw` (the power of the run under way) and a `load_fraction` of
  0 or 1. Heating and cooling equipment accepts `setpoint_c` (for the step)
  and `deadband_k`, and under ideal capacity `capacity_w` (for the step),
  `max_capacity_fraction`, for the backup element of a heat pump
  `er_capacity_w` and `max_er_capacity_fraction`, and a `load_fraction` of 0;
  an air conditioner or heat pump also `disable_speeds`. See below for what
  a load fraction of 0 does in OCHRE.

With a dead grid, a dwelling with a battery in self-consumption first tries
to run on it. If the battery brings the dwelling's net power under 1 W the
house stays on; if it cannot, every electric device is switched off for the
step, the battery included.

The result holds the dwelling's electric, reactive and gas power, every
device's power and mode, and any warnings. Values keep OCHRE's units (kW,
kvar, therms/hour) so they can be laid beside OCHRE's output; `power_w()` and
`reactive_var()` give the meter power in the watts and var of a PowerIO
distribution load.

## What a controller sees

A home energy management strategy should not need one interface per device.
Each device that stores energy therefore also reports itself as a battery,
in the terms of OCHRE's "equivalent battery model":

| Field | Meaning |
| --- | --- |
| `energy_kwh` | energy stored now |
| `min_energy_kwh`, `max_energy_kwh` | the range it should stay in |
| `max_power_kw` | the most electric power it can take |
| `efficiency` | stored energy per electric energy taken |
| `baseline_power_kw` | what leaves the store without control |
| `max_discharge_power_kw`, `discharge_efficiency` | only for a device that can feed power back |

`StepResult::storage()` lists these devices; `inflexible_electric_kw()` is
the power of everything else, which a controller has to take as given.

| Device | Energy | Range | Baseline power |
| --- | --- | --- | --- |
| Water heater | heat in the tank above 0 degrees C, at the temperature the lower thermostat reads | the two ends of the deadband | heat lost and hot water drawn in the step |
| Electric vehicle | state of charge times capacity | empty to full | in the step it arrives, the power that drains a full battery to its arrival state of charge in one step; else zero |
| Battery | state of charge times capacity | zero to capacity | self-discharge |

These are OCHRE's definitions, with their simplifications. A water heater's
energy looks at one temperature, not the whole tank. A vehicle's maximum
power is its charger's, whatever limit a control signal has set, and its view
does not say whether it is parked; `ElectricVehicle::parked` does. A
battery's power limits already account for the energy left to its state of
charge limits in one time step.

The view is the same for every device; the control signals are not. A battery
and a vehicle take a power, a water heater a temperature setpoint, a maximum
power or an off switch. A controller that thinks in power needs a small
translation for the water heater, which belongs to the controller's side.

OCHRE computes the view with a step's results, before it advances the device:
the energy in a step's result is the one at the start of that step, the
baseline power the one during it. `equivalent_battery()` on a device gives
the view of its present state at any time, so after a step it holds the
energy the next step starts with.

Hot water for a washing machine or a dishwasher is a choice of input. Where
machines fill with hot water, as in North America, give the schedule columns
`Clothes Washer (L/min)` and `Dishwasher (L/min)`. Where they fill cold and
heat the water themselves, as is usual in Europe, leave the columns out and
put the heating into the appliance's electric power.

## Testing a control strategy

`tellegen-hems` is a test bench around a dwelling. A scenario adds prices and
grid signals to the dwelling and its schedules; a strategy returns control
signals for each time step from an observation of the step before; the bench
computes cost, peaks, self-consumption, unmet hot water and vehicle charge,
battery use and, for a dwelling with an envelope, how far and how long the
living space was beyond the setpoints of the schedule, for the strategy and
for the dwelling left to itself. A strategy
is a Rust `Controller` or, from any other language, a function from the
observation's JSON to the action's JSON. The crate's README has the fields.

## Two behaviors of OCHRE the default reproduces

The default options reproduce OCHRE 0.9.2. Two of its behaviors matter for any
study of voltage dependence.

**The voltage does not reach the devices.** OCHRE's dwelling reads the voltage
and reacts to a dead grid, but passes it to no device, so power does not
depend on voltage. `"voltage_input": "equipment"` passes it to every device's
ZIP model.

**The ZIP coefficients are used crosswise.** Where OCHRE's ZIP equations run,
real power is scaled with the reactive coefficients and reactive power with
the real ones. `"zip_assignment": "corrected"` uses each for its own power.

```json
{ "options": { "voltage_input": "equipment", "zip_assignment": "corrected" } }
```

A run with either option is no longer OCHRE's result.
`ModelOptions::is_ochre` tells the two kinds of run apart.

OCHRE's vehicle lists the schedule columns `EV Max Power (kW)` and
`EV Max SOC (-)`, but drops them when it reads its schedule, so they have no
effect; this crate does not read them. The same limits work as control
signals.

A third behavior has no option yet and is reproduced as it is. A battery's
thermal model, enabled by `thermal_model_initial_temperature_c`, receives
neither the temperature around the battery nor the battery's own heat in
OCHRE 0.9.2. It runs with both at zero, so the battery cools toward 0 degrees
C and its capacity, which depends on temperature, falls with it. The default
battery has no thermal model and is not affected.

## How it is checked

`validation/dwelling` holds a pinned OCHRE environment and
`make_reference.py`, which runs OCHRE and freezes its inputs and its outputs
at every time step under `crates/tellegen-dwelling/tests/data/ochre`. The Rust
tests rebuild the same inputs and compare electric, reactive and gas power per
device, per end use and in total, and compare modes, the time in each mode and
the number of mode changes exactly. They need neither Python nor OCHRE.

For scheduled loads and the dwelling the tests require agreement within a
relative 1e-13. The largest deviation observed is one rounding step of a
64-bit float.

The RC network models are compared in four parts: the continuous matrices
(within 1e-14 of their largest entry), the discrete matrices (within 1e-11),
sixty time steps of each network (within 1e-9) and the solved inputs (within
1e-9). The discrete matrices come from a matrix exponential, which SciPy and
this crate compute with different variants of the same method. To tell which
side a difference belongs to, the reference also holds the exact discrete
matrices, computed at 60 digits. Against those, OCHRE's matrices are up to
3e-13 off and this crate's up to 1e-12, both where OCHRE's formula for the
input matrix loses digits: at short time steps and in stiff networks.

Six water tanks (twelve, four, two and one node) run with scheduled draws and
heat injected by node. Node temperatures agree within a relative 1e-10 and
heat flows within 1e-8; the largest differences seen are 2e-12 and 2e-9.

Ten water heater runs cover thermostat and ideal-capacity control, one, two
and twelve nodes, scheduled and external setpoints, minimum on and off times
and a dead grid. Modes, the time in each mode and the number of warnings are
equal; temperatures, duty cycles and power agree within 1e-10 (7e-12 seen).
Six gas water heater runs agree within 1e-10 (1e-11 seen). Five tankless
runs, electric and gas, agree to the last bit over the steps OCHRE completes;
in two of them OCHRE stops with an error, and the crate stops with its own at
the same step.

OCHRE's tankless heater stands on an ideal tank of 1000 L that it resets to
the setpoint every step. Three things follow, and the crate reproduces them.
While the heater is off (a load fraction of 0, a minimum off time, a dead
grid) or held back by a maximum power, the water still leaves at the
setpoint, nothing is reported as unmet, and the heat is never paid back: in
`tankless_water_heaters.json`, run `gas_dead_grid`, 4.5 kWh of hot water are
delivered with the burner off. A draw that asks for more than 1 kW above the
heater's capacity stops the run with "Error in calculating heat loss". So
does a setpoint raised during a draw.

Seven generator and fuel cell runs agree within 1e-13 (2e-16 seen), and a
dwelling with a generator agrees through two outages, in which it carries the
house at 86 steps and cannot at 24. Two things show in OCHRE's generator, and
the crate does the same. Its code reads a power schedule and limits from the
schedule, but the only schedule input it accepts is the net power, so a
generator without self-consumption and without a signal never runs. And its
"quadratic" efficiency type caps the efficiency at 0.001 where it means to
keep it above, so such a generator burns a thousand times the gas.

A dwelling with a water heater and two scheduled loads is compared the same
way, the heater's reaction to a dead grid included. Ten heat pump water
heater runs add the heat pump's capacity, coefficient of performance and
latent gain: one, two and twelve nodes, thermostat and ideal capacity, the
elements shut out, surroundings too cold for the heat pump, external control
and a dead grid, within the same bounds (3e-12 and 8e-11 seen).

Nine battery runs cover scheduled power and state of charge, self-consumption
with fixed and scheduled limits, both efficiency types, self-discharge, the
thermal model, external control, minimum times and a dead grid, several of
them across midnight so that the degradation step runs. Every quantity agrees
within 1e-10; the largest difference seen is 2e-14, and 2e-16 without the
thermal model. A dwelling with a battery, a water heater and two loads is
compared through three grid outages: the battery carries the house for 45
steps and the dwelling sheds its load for 61.

Six electric vehicle runs are given their parking events: times off the time
grid, a stay under way at the start, stays back to back, a stay of no length,
a stay delayed past its end, every control signal, minimum times and a dead
grid that leaves charge unmet. Power, state of charge, unmet load and the
parked flag agree within 1e-12; the largest difference seen is 1e-16.

Seven PV runs are given their power: clipping at the inverter's rating, every
control signal under each of the three priorities, with and without a minimum
power factor, a schedule of the wrong sign, minimum times and a dead grid.
Active and reactive power agree within 1e-12 (2e-16 seen). A dwelling with a
PV system under control and a battery that charges from PV only is compared
through three outages.

Six event-based appliance runs read their events from the schedule: a run
under way at the start, one cut off by the end, delays before and during a
run and into the next one, a gas schedule beside the electric one, minimum
times and a dead grid. Power agrees within 1e-13 (2e-16 seen).

The psychrometric functions are compared with PsychroLib at 132 states of
air, from 20 degrees of frost to 45 degrees C, dry to saturated, at two
pressures (2e-16 seen), and the zone humidity model along three runs that
include saturated and completely dried air (7e-15 seen). The envelope uses
it for the air of the living space.

The envelope is compared in two parts. Each wall, roof, floor, window
and piece of furniture of OCHRE's two sample buildings, 27 in all, is built
from the properties OCHRE resolves for it and compared with OCHRE's own
boundary object: nodes, capacitances, resistances with their film
resistances, and every property of both surfaces, at two time steps, with and
without the linear stand-in for exterior radiation (4e-16 seen).

The envelope as a whole runs free-floating, without equipment or HVAC, for
both sample buildings in OCHRE's Denver weather: a winter morning at one
minute, three summer days at 15 minutes with the windows opening and the
energy through each surface kept as a state, two winter days with unbalanced
ventilation and exterior radiation as a resistance, two summer days at ten
minutes, and four spring days at one hour, where the limit on infiltration
binds. Zone temperatures, net heat gains, air flows and the indoor humidity
are compared at every step, and every state, input, surface temperature and
long-wave gain at sampled steps: 36,700 values, within 1e-10 (4e-12 seen for
temperatures, 4e-11 of a kW for heat). The indoor temperature at the start
is given; OCHRE would otherwise draw it at random. Interior radiation as a
resistance, infiltration as a resistance and model reduction are not
translated.

The cooling coil is compared by itself: the bypass and Ao factor of 45 coils
at rated conditions and the sensible heat ratio at 402 operating points, half
of which dry the air, agree with OCHRE's functions within 1e-12 (9e-15 seen),
and the psychrometric functions they add with PsychroLib's (2e-16 seen).

Heating and cooling equipment is compared in 18 runs, each device alone with
the envelope of a sample building, as OCHRE runs a device that holds an
envelope: heat pumps heating and cooling with one, two and four speeds,
behind a thermostat and with ideal capacity, with defrosting, startup, the
backup element and its lockouts; minisplits; a central and a room air
conditioner; OCHRE's ideal cooler; gas and electric furnaces, baseboards, a
condensing and a non-condensing gas boiler; ducts in the attic and the
crawlspace; control signals for setpoint, deadband, capacity, capacity limits
and disabled speeds. Over 2,472 steps every mode and the time in it are
equal, and power, capacity, efficiency, sensible heat ratio, speed and all
zone temperatures agree within 1e-10 (3e-12 seen; 2e-11 of a kW for heat).

Whole dwellings are compared with the `Dwelling` objects OCHRE builds from
the HPXML and schedule files of its two sample buildings: envelope, heat
pump, heat pump or resistance water heater, washer, dryer, dishwasher, range,
refrigerator, lighting, plug loads and a ventilation fan. Five runs, winter
and summer, at one and at 15 minutes, one with a grid outage of two hours and
control signals by end use. At each of 768 steps the totals, every device's
power and mode, all zone temperatures, the net heat gain of every zone, the
indoor humidity and the water tank's temperatures agree within 1e-10 (7e-12
seen).

Two things about heat gains show in that comparison, and the crate
reproduces them. OCHRE places every device of a dwelling in the living
space: exterior and garage lighting warm it at full power, and a water
heater that the building file puts in the garage stands indoors. And a water
heater gives its zone the heat it loses in conversion but not what its tank
loses, although it reports the sum.

Reading and comparing found three things in OCHRE 0.9.2 that a user of
control signals should know; the crate reproduces them. A `load_fraction` of
0 does not switch off equipment behind a thermostat, and under ideal capacity
it switches off a heat pump's compressor only, so the backup element takes
the whole load. The startup degradation of capacity applies to heat pump
heaters with a backup element only. And the part load curve OCHRE means to
give low-efficiency equipment is stored where nothing reads it.
`validation/dwelling/README.md` has the details.

The storage view of the water heater, the vehicle and the battery is compared
with OCHRE's equivalent battery model at every step of all those runs and in
the dwelling, within the same bounds.

OCHRE writes a tank's average, highest and lowest temperature before it
advances the tank, so those results describe the start of the time step.
`tank().temperatures()` after a step describes its end.

Three kinds of reference run exist, and each file names its own: OCHRE's
public update call; a device run with the voltage written into its schedule,
the only way to reach OCHRE's ZIP equations at a voltage other than 1; and
OCHRE's `Dwelling` update methods on a dwelling built without an envelope,
kept for what the sample buildings lack: a battery, PV and a per-unit
voltage. `validation/dwelling/README.md` describes how to write the files again.

## How fast it is

`crates/tellegen-dwelling/tests/timing.rs` runs the dwellings OCHRE builds
from its two sample buildings, with their day of schedule repeated into a
year at 15 minutes or a month at one minute, and prints the time to build a
dwelling, the time per step and a checksum over every result of the run. It
is ignored by default:

```sh
cargo test --profile release-py -p tellegen-dwelling --test timing -- --ignored --nocapture
```

On one core of an x86-64 laptop, with the profile built for speed and, in
parentheses, with `--release`, the profile of the browser module, built for
size:

| Dwelling | A step | Building it |
| --- | --- | --- |
| House with attic, garage and crawlspace (57 envelope states), heat pump, heat pump water heater, nine loads; 15 minutes | 7.5 µs (8.9 µs) | 0.8 ms (1.3 ms) |
| The same at one minute, behind thermostats | 5.7 µs (6.8 µs) | 0.8 ms (1.2 ms) |
| House with attic (29 states), heat pump, resistance water heater, ten loads; one minute | 3.2 µs (3.6 µs) | 0.4 ms (0.5 ms) |

A year of the first house at 15 minutes is a quarter of a second.

Four things keep it there that change no result:

- A device shares the schedule columns it reads with the `ScheduleTable`
  instead of copying them, and tables can share a column too:
  `ScheduleTable::insert` takes a `Vec<f64>` or a `Column`, and the weather
  of a street can be one `Column` in the tables of all its dwellings. A year
  at one minute is 4 MB per column.
- A step allocates nothing in the envelope or the devices; the vectors a
  step works in are kept. A result shares its device's name.
- The next temperatures of a network are summed column by column, so that
  the sums of the rows run side by side; each sum still takes its terms in
  the order a row gives them.
- The wet bulb temperature of the living space, the costliest of the
  humidity results, is found when a device asks for it; only a heat pump
  water heater does.

A fifth does change results, in their last digit. OCHRE's radiation balance
raises temperatures to the fourth power and PsychroLib's saturation pressure
cubes them, both through the platform's `pow`; together these were a third
of a step. `model::power` forms the products exactly and rounds them once,
which is three times as fast and gives the same number on every platform.
glibc's `pow`, which OCHRE runs on, returns that number in all but one call
of about 1200 and its neighbor in the rest, so a result here can differ from
one computed through `pow` in its last digit. The comparisons with OCHRE
did not move: where a largest deviation changed at all, it changed by less
than 2 percent of itself, and the largest of all stayed as it was.

The checksum is there for whoever goes on with this: a change that is meant
to save time and nothing else must leave it as it was.

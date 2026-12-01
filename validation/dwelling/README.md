# Dwelling models compared with OCHRE

`crates/tellegen-dwelling` translates residential load models from
[OCHRE](https://github.com/NREL/OCHRE) 0.9.2. This folder holds what writes the
reference files its tests compare with. The tests read the frozen files under
`crates/tellegen-dwelling/tests/data/ochre`, so they need neither Python nor
OCHRE.

| File | What it is |
| --- | --- |
| `Dockerfile` | The reference environment: Python 3.12 and the packages of `requirements.lock`. |
| `requirements.lock` | OCHRE 0.9.2 and every dependency at the version the references were written with. |
| `make_reference.py` | Runs OCHRE and writes one JSON file per case: the inputs given to OCHRE and its outputs at every time step. |

## Write the reference files again

From the repository root:

```sh
docker build -t tellegen-ochre-ref:0.9.2 validation/dwelling
docker run --rm --user "$(id -u):$(id -g)" \
  -e HOME=/tmp -e NUMBA_CACHE_DIR=/tmp -e MPLCONFIGDIR=/tmp \
  -v "$PWD":/work tellegen-ochre-ref:0.9.2 \
  python validation/dwelling/make_reference.py crates/tellegen-dwelling/tests/data/ochre
git diff --stat crates/tellegen-dwelling/tests/data/ochre
```

The script uses seeded generators and writes sorted keys, so a second run
leaves every file unchanged. A difference means OCHRE or one of its
dependencies changed.

`requirements.lock` holds pyarrow below 20. OCHRE 0.9.2 requires NumPy 1.26,
and a plain `pip install ochre-nrel==0.9.2` now resolves a pyarrow that refuses
it, so OCHRE does not import.

## How OCHRE is driven

Each reference file names one of these in `meta.drive`.

- `public`: `Equipment.update(control_signal, schedule_inputs)`, the documented
  interface.
- `injected_voltage`: the voltage is written into the device's
  `current_schedule["Voltage (-)"]` between `update_inputs()` and
  `update_model()`. OCHRE 0.9.2 does not copy the voltage input into a device's
  schedule, so its ZIP equations run at a voltage other than 1 only this way.
- `dwelling_harness`: the unmodified `Dwelling.update` on a Dwelling built
  without `Dwelling.__init__`, holding devices and no envelope. It serves for
  what OCHRE's sample buildings lack: a battery, PV and voltages other than
  1. `dwelling.json` holds complete OCHRE Dwellings, driven as `public`.

For the RC models the script also writes exact discrete matrices, computed
with mpmath at 60 digits from OCHRE's continuous matrices. mpmath is not an
OCHRE dependency; it is in `requirements.lock` for this purpose only.

## What the comparison found in OCHRE 0.9.2

- **The voltage input does not reach the devices.** `Simulator.update_inputs`
  copies an external schedule input only when the device lists it, and no
  device lists "Voltage (-)". Power is therefore independent of voltage, except
  that a dead grid (voltage 0) switches electric devices off.
  `scheduled_public_voltage.json` records it.
- **The input matrix loses digits at short time steps.**
  `StateSpaceModel.to_discrete` computes `B = A_c^-1 (A - I) B_c`. When the
  step is short against the network's time constants, `A` is close to the
  identity and the subtraction cancels: for a 12-node tank at a one-minute
  step OCHRE's `B` is 1e-13 from exact, where its `A` is exact to the last
  bit. The effect on a temperature is far below anything measurable.
  `rc_models.json` records it.
- **A battery's thermal model gets no inputs.** `Battery.calculate_power_and_heat`
  returns the zone temperature and the battery's heat under the keys `T_AMB`
  and `H_BATT`, but `Simulator.update_model` looks its sub-models up by name
  and finds nothing for "Battery Temperature". The thermal model therefore
  runs with both inputs at zero and the battery cools toward 0 degrees C.
  Only a battery with a zone has a thermal model; the default has none.
  `batteries.json`, run `thermal_model`, records it.
- **A vehicle's scheduled limits are dropped.** `ElectricVehicle` lists the
  schedule inputs "EV Max Power (kW)" and "EV Max SOC (-)", but
  `EventBasedLoad.initialize_schedule` replaces the list with the power and
  gas columns, so neither is ever read. The limits work as control signals.
- **A gas appliance that runs in events reports no gas.** `EventBasedLoad`
  uses a gas schedule to find its runs but sets only electric power, so a gas
  dryer or range shows no gas use. `event_loads.json`, run `dryer_with_gas`,
  records it.
- **Open windows are a tenth of their size.** `Zone.create_surfaces` keeps
  the open window area in m^2, and `Zone.update_infiltration` converts it to
  cm^2 as if it were in ft^2, the unit of the ResStock code it follows. The
  area for natural ventilation is therefore 10.76 times smaller than the
  windows give. `envelope.json` records it in its summer runs.
- **Every device stands in the living space.** `Equipment.__init__` chooses
  the zone from the device's name ("Exterior", "Garage", "Basement") before
  the name is set, so it tests the class's default name and every device gets
  the indoor zone. Exterior and garage lighting give the living space all of
  their power as heat. A water heater's "Zone" property is not read either;
  the sample building's heater in the garage stands indoors. `dwelling.json`
  records the zone of every device.
- **A water tank's losses do not warm the house.** `Equipment.update_model`
  adds a device's gains to its zone before it updates the device's
  sub-models, and `WaterHeater` adds the tank's heat loss to its gains after.
  The zone gets the gains without the tank's loss; "Water Heating Total
  Sensible Heat Gain (W)" reports them with it.
- **A gas generator has no schedule.** `Generator.update_internal_control`
  reads "Gas Generator Electric Power (kW)" and the two limit columns from the
  schedule, but `Generator` lists only `net_power` as a schedule input, so the
  columns are dropped before they reach it. Without self-consumption and
  without a "P Setpoint" signal a generator stays off. `gas_generators.json`,
  run `power_schedule_is_not_read`, records it. (`Battery` lists its columns.)
- **The quadratic efficiency of a generator is at most 0.001.**
  `Generator.calculate_efficiency` ends the "quadratic" type with
  `min(eff, 0.001)  # must be positive`. A generator of 6 kW then burns 205
  therms an hour, the heat of 6 MW. Run `quadratic_efficiency` records it.
- **A tankless water heater gives hot water while it is off.**
  `TanklessWaterHeater` stands on `IdealWaterModel`, a node of 1000 L that it
  sets to the setpoint at every step. With the heater off by a load fraction
  of 0, a minimum off time or a dead grid, or limited by "Max Power", the
  water is still delivered at the setpoint, no unmet load is reported, and
  the next step starts at the setpoint again. `tankless_water_heaters.json`,
  run `gas_dead_grid`, delivers 4.5 kWh with the burner off.
- **A tankless water heater stops the simulation when it is too small.** The
  tank's inputs are computed before the heater resets the tank and computes
  the draw again, and the two disagree whenever the heater cannot follow the
  draw. Beyond 1 kW the tank raises "Error in calculating heat loss": for a
  draw more than 1 kW above the capacity (run `electric_small_10min`), or a
  setpoint raised during a draw (run `electric_external_control`). It also
  needs a "Tank Volume (L)", which it then ignores.
- **A load fraction of 0 does not switch heating off.** `HVAC.update_external_control`
  turns "Load Fraction" 0 into an external capacity of 0, which only the ideal
  capacity algorithm reads. Equipment behind a thermostat ignores the signal.
  Under ideal capacity an `ASHPHeater` sets its heat pump's capacity to 0 and
  then gives the backup element what is missing, so the signal turns a heat
  pump into resistance heating: in `hvac.json`, run `ashp_heater_ideal_15min`,
  power rises from 2.07 to 3.59 kW at step 57.
- **Only heat pumps with a backup element start up slowly.**
  `DynamicHVAC.calc_startup_capacity_degredation` applies the degradation
  while "HP" is in the mode's name. Only `ASHPHeater` has such modes; an air
  conditioner, an `ASHPCooler` or a plain `HeatPumpHeater` is "On" or "Off" and
  delivers full capacity from the first minute, whatever its "Startup Capacity
  Degradation (-)".
- **The part load curve for low-efficiency equipment is never read.**
  `AirConditioner` below 13 SEER and `HeatPumpHeater` from 7 HSPF store other
  coefficients under the key `eir_plf`; the curve is read from `eir_plr`.
- **Capacity columns of the schedule are write-only.** `HVAC` accepts the
  schedule columns "... Capacity (W)" and "... Max Capacity Fraction (-)" and
  writes a control signal into them where they exist, but reads neither, so
  with these columns the signals "Capacity" and "Max Capacity Fraction" are
  lost. "ER Capacity" writes to the heat pump's column.
- **`Equipment.run_zip` uses the coefficients crosswise.** Real power is scaled
  with `Zq, Iq, Pq` and reactive power with `Zp, Ip, Pp`.
  `scheduled_injected_voltage.json` records it.

The lost digits aside, the crate reproduces each of these by default. For the
first and the last it offers the other way as an option; see
`docs/src/dwelling.md`.

## Agreement

`cargo test -p tellegen-dwelling -- --nocapture` prints the number of values
compared and the largest deviation per case. The tests require a relative
deviation of at most 1e-13. On x86-64 Linux the largest is 2.2e-16, one
rounding step of a 64-bit float: NumPy and Rust round `tan(acos(pf))` and a
three-term dot product differently. Modes, the time in each mode and the
number of mode changes are compared exactly.

The RC models have wider bounds, stated with their reasons in
`crates/tellegen-dwelling/tests/ochre_models.rs`: 1e-14 for the continuous
matrices, 1e-11 for the discrete ones and 1e-9 along a run. The largest
differences seen are 2e-16, 7e-13 and 2.4e-11. Measured against the exact
matrices, OCHRE is up to 3e-13 off and this crate up to 1e-12; the test
requires this crate to stay within four times OCHRE's distance.

The water tanks are compared in `tests/ochre_water.rs`: node temperatures
within 1e-10 and heat flows within 1e-8 at every step. The largest differences
seen are 2e-12 and 2e-9. The heat injected into each node is decided by
`make_reference.py` from OCHRE's own temperatures and replayed as recorded.

The water heaters, resistance, heat pump, gas and tankless, are compared in
`tests/ochre_water_heater.rs` and, inside a dwelling, in
`tests/ochre_dwelling.rs`. Modes, the time in each mode and the
number of warnings must be equal; temperatures, duty cycles and power must
agree within 1e-10 and heat flows within 1e-8. The largest differences seen
are 7e-12 and 3e-11. Where OCHRE stops a run with an error, the reference
records the step, and the test requires an error from the crate at that step
and agreement up to it.

The gas generators and fuel cells are compared in `tests/ochre_generator.rs`
and, in a dwelling through two outages, in `tests/ochre_dwelling.rs`: power,
gas, setpoint, efficiency and losses within 1e-13; the largest difference
seen is 2e-16.

The batteries are compared in `tests/ochre_battery.rs` and, inside a dwelling
with grid outages, in `tests/ochre_dwelling.rs`. Every quantity must agree
within 1e-10: power, setpoint, efficiency, state of charge, capacity, the
three degradation states and temperature. The largest difference seen is
2e-14.

The electric vehicles are compared in `tests/ochre_ev.rs`. OCHRE is given the
parking events through its `event_schedule` argument, so it samples nothing.
Power, state of charge, unmet load and the charging power limit must agree
within 1e-12, and the mode, the time in it, the parked flag and the number of
warnings must be equal. The largest difference seen is 1e-16.

The PV systems are compared in `tests/ochre_pv.rs`, with their power given in
the schedule so that OCHRE does not run PVWatts. Active and reactive power and
both setpoints must agree within 1e-12; the largest difference seen is 2e-16.

The event-based appliances are compared in `tests/ochre_event_load.rs`; OCHRE
reads their runs from the power schedule, as its dwelling does, and samples
nothing. Power must agree within 1e-13; the largest difference seen is 2e-16.

Third and fourth powers are not taken through `pow` as in OCHRE but formed
exactly and rounded once (`model::power`), for speed and to be the same on
every platform. glibc's `pow` returns the same float in all but about one
call in 1200. The deviations stated in this section were measured with the
exact products; with `pow` each was within 2 percent of the value given.

The envelope is compared in `tests/ochre_envelope.rs` (each boundary as OCHRE
builds it, within 1e-13) and `tests/ochre_envelope_model.rs`: OCHRE's
`Envelope` for its two sample buildings in Denver weather, without equipment
or HVAC, in five runs from one minute to one hour per step. The initial
indoor temperature is given as `initial_temp_setpoint`, so OCHRE draws
nothing at random. Zone temperatures, heat gains, air flows and the indoor
humidity at every step, and all states, inputs and surface values at sampled
steps, must agree within 1e-10, heat relative to 1 kW. The largest
differences seen are 4e-12 and 4e-11. OCHRE's totals over a zone's surfaces
are NumPy sums, which add in eight interleaved partial sums; the crate adds
in the same order.

The cooling coil functions are compared in `tests/ochre_coil.rs` within 1e-12;
the largest difference seen is 9e-15.

Whole dwellings are compared in `tests/ochre_house.rs` with `Dwelling`
objects OCHRE builds from the HPXML and schedule files of its two sample
buildings, with `initialization_time=None` and a numeric
`initial_temp_setpoint`, so that nothing is drawn at random. The script
records the properties OCHRE derived for every device, the schedule it
loaded, and at each step the totals, every device's power and mode, the zone
temperatures and net heat gains, the indoor humidity and the tank
temperatures. Modes must be equal and values agree within 1e-10; the largest
difference seen over five runs and 768 steps is 7e-12.

The lookup of multi-speed ratings is compared for all 37 rows of OCHRE's
table with the capacity and EIR per speed of the device OCHRE builds for the
row, within 1e-13; pandas and Rust read a few of the table's decimals one
rounding step apart (3e-16 seen).

Heating and cooling equipment is compared in `tests/ochre_hvac.rs`: 18 runs,
each an OCHRE device that holds the `Envelope` of a sample building as its
sub-simulator, stepped with `update()`. The script takes the device's
properties from the building's heat pump and overrides them per run; the duct
efficiency is the one OCHRE computed. Modes, the time in each mode and the
number of mode changes must be equal; power, capacity, efficiency, sensible
heat ratio, speed, setpoint, unmet load and all zone temperatures must agree
within 1e-10, capacities and heat relative to 1 kW. The largest differences
seen are 3e-12 and 2e-11.

To write only some files, name their cases after the folder, for example
`... tests/data/ochre envelope envelope_boundaries`.

OCHRE's equivalent battery model (`save_ebm_results`) is recorded at every
step of the water heater, battery and vehicle runs and of the dwelling with a
battery, and compared with each device's storage view within the bounds of
that device.

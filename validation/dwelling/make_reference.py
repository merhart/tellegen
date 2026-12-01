"""Freeze OCHRE runs as reference files for the tellegen-dwelling tests.

Run inside the pinned image (see README.md in this folder):

    python validation/dwelling/make_reference.py crates/tellegen-dwelling/tests/data/ochre

Each case writes one JSON file holding the inputs given to OCHRE and what OCHRE
returned at every time step. The Rust tests rebuild the same inputs and compare
step by step, so they need neither Python nor OCHRE.

Three ways of driving OCHRE appear below, and every file names the one it used:

- "public": `Equipment.update(control_signal, schedule_inputs)`, the documented
  interface.
- "injected_voltage": `update_inputs()`, then the per-unit voltage written into
  `current_schedule["Voltage (-)"]`, then `update_model()` and
  `update_results()`. OCHRE 0.9.2 never copies the voltage input into a
  device's schedule, so this is the only way to run its ZIP equations at a
  voltage other than 1.
- "dwelling_harness": the unmodified `Dwelling.update_inputs`, `update_model`,
  `start_sub_update`, `finish_sub_update` and `generate_results` on a Dwelling
  built without `Dwelling.__init__`, holding scheduled loads and no envelope.
  It exists until the envelope is translated and a complete Dwelling can be
  compared.
"""

import contextlib
import copy
import datetime as dt
import io
import json
import os
import pathlib
import sys
import tempfile

import mpmath
import numpy as np
import pandas as pd

import ochre
from ochre import Dwelling, Simulator
from ochre.Equipment import (
    ALL_END_USES,
    Battery,
    ElectricResistanceWaterHeater,
    ElectricVehicle,
    EventBasedLoad,
    HeatPumpWaterHeater,
    LightingLoad,
    PV,
    ScheduledEV,
    ScheduledLoad,
)
import psychrolib
from ochre.Models import OneNodeWaterModel, RCModel, StratifiedWaterModel, TwoNodeWaterModel
from ochre.Models.StateSpaceModel import ModelException
from ochre.Models.Humidity import HumidityModel
from ochre.Models.Envelope import Boundary, Envelope
from ochre.utils import default_input_path, load_csv, load_hpxml, load_schedule
import ochre.utils.envelope as envelope_utils
import ochre.utils.equipment as equipment_utils
from ochre.Equipment import EQUIPMENT_BY_NAME
from ochre.Equipment.Generator import GasFuelCell, GasGenerator
from ochre.Equipment.HVAC import HVAC, DynamicHVAC
from ochre.Equipment.WaterHeater import (
    GasTanklessWaterHeater,
    GasWaterHeater,
    TanklessWaterHeater,
    WaterHeater,
)
from ochre.utils.units import convert

START = dt.datetime(2018, 1, 1)
STEP = dt.timedelta(minutes=1)
ZIP_COLUMNS = ["Zp", "Ip", "Pp", "Zq", "Iq", "Pq", "pf"]


def zip_table():
    df = load_csv("ZIP Parameters.csv", index_col="Equipment Name")
    return df.loc[df["Included in OCHRE"], ZIP_COLUMNS].to_dict("index")


ZIP = zip_table()


def meta(case, drive, description):
    return {
        "case": case,
        "description": description,
        "drive": drive,
        "generator": "validation/dwelling/make_reference.py",
        "ochre": ochre.__version__,
        "numpy": np.__version__,
        "pandas": pd.__version__,
    }


def plain(value):
    """A JSON value for one OCHRE result entry."""
    if isinstance(value, (np.floating, float, np.integer, int)):
        return float(value)
    return value


def equipment_row(eq):
    """The state of one device after `update_model`, read from its attributes."""
    return {
        "electric_kw": float(eq.electric_kw),
        "reactive_kvar": float(eq.reactive_kvar),
        "gas_therms_per_hour": float(eq.gas_therms_per_hour),
        "mode": eq.mode,
        "time_in_mode_s": eq.time_in_mode.total_seconds(),
    }


EBM_KEYS = [
    "Energy (kWh)",
    "Min Energy (kWh)",
    "Max Energy (kWh)",
    "Max Power (kW)",
    "Efficiency (-)",
    "Baseline Power (kW)",
    "Max Discharge Power (kW)",
    "Discharge Efficiency (-)",
]


def ebm_values(results, end_use):
    """OCHRE's equivalent battery model of one end use, in the order of EBM_KEYS.

    OCHRE writes it with a step's results when `save_ebm_results` is set.
    """
    values = [results.get(f"{end_use} EBM {key}") for key in EBM_KEYS]
    return [None if value is None else float(value) for value in values]


def columns(rows):
    return {key: [row[key] for row in rows] for key in rows[0]}


def make_load(cls, name, schedule, steps, zip_name=None, **kwargs):
    zip_args = ZIP[zip_name] if zip_name else {}
    return cls(
        name=name,
        start_time=START,
        time_res=STEP,
        duration=STEP * steps,
        schedule=pd.DataFrame(schedule, index=pd.date_range(START, periods=steps, freq=STEP)),
        verbosity=9,
        save_results=False,
        **zip_args,
        **kwargs,
    )


def run_equipment(eq, steps, voltage=None, control=None, inject=False):
    rows = []
    for i in range(steps):
        signal = dict(control[i]) if control and control[i] is not None else None
        if inject:
            eq.update_inputs()
            eq.current_schedule["Voltage (-)"] = voltage[i]
            eq.update_model(signal)
            row = equipment_row(eq)
            eq.update_results()
        else:
            inputs = {"Voltage (-)": voltage[i]} if voltage is not None else None
            eq.update(control_signal=signal, schedule_inputs=inputs)
            row = equipment_row(eq)
        rows.append(row)
    out = columns(rows)
    out["mode_cycles"] = dict(eq.mode_cycles)
    return out


def case_scheduled_mels():
    steps = 240
    rng = np.random.default_rng(20181201)
    power = np.round(rng.uniform(0.05, 1.8, steps), 4)
    power[rng.uniform(size=steps) < 0.2] = 0.0
    power[100:112] = 0.0
    schedule = {"MELs (kW)": power.tolist()}
    eq = make_load(ScheduledLoad, "MELs", schedule, steps, zip_name="MELs")
    return {
        "meta": meta("scheduled_mels", "public", "MELs from a power schedule, table ZIP data."),
        "time": {"step_s": 60, "steps": steps},
        "equipment": {"class": "ScheduledLoad", "name": "MELs", "zip": ZIP["MELs"]},
        "schedule": schedule,
        "outputs": run_equipment(eq, steps),
    }


def case_scheduled_public_voltage():
    steps = 60
    rng = np.random.default_rng(7)
    power = np.round(rng.uniform(0.0, 1.0, steps), 4)
    voltage = np.round(rng.uniform(0.9, 1.1, steps), 4).tolist()
    schedule = {"Refrigerator (kW)": power.tolist()}
    eq = make_load(ScheduledLoad, "Refrigerator", schedule, steps, zip_name="Refrigerator")
    return {
        "meta": meta(
            "scheduled_public_voltage",
            "public",
            "The voltage passed as a schedule input does not reach the device.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment": {"class": "ScheduledLoad", "name": "Refrigerator", "zip": ZIP["Refrigerator"]},
        "schedule": schedule,
        "voltage": voltage,
        "outputs": run_equipment(eq, steps, voltage=voltage),
    }


def case_scheduled_injected_voltage():
    steps = 180
    rng = np.random.default_rng(11)
    power = np.round(rng.uniform(0.02, 0.6, steps), 4)
    power[rng.uniform(size=steps) < 0.15] = 0.0
    voltage = np.round(rng.uniform(0.85, 1.12, steps), 4)
    voltage[::9] = 1.0
    voltage[40:46] = 0.0
    voltage[120] = 0.0
    schedule = {"Refrigerator (kW)": power.tolist()}
    eq = make_load(ScheduledLoad, "Refrigerator", schedule, steps, zip_name="Refrigerator")
    return {
        "meta": meta(
            "scheduled_injected_voltage",
            "injected_voltage",
            "OCHRE's ZIP equations at voltages other than 1, and at 0.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment": {"class": "ScheduledLoad", "name": "Refrigerator", "zip": ZIP["Refrigerator"]},
        "schedule": schedule,
        "voltage": voltage.tolist(),
        "outputs": run_equipment(eq, steps, voltage=voltage.tolist(), inject=True),
    }


def case_lighting_min_times():
    steps = 200
    rng = np.random.default_rng(3)
    # Blocks of random length, on or off, so both minimum times bind.
    power = np.zeros(steps)
    i = 0
    on = False
    while i < steps:
        length = int(rng.integers(1, 9))
        if on:
            power[i : i + length] = np.round(rng.uniform(0.05, 0.4), 4)
        on = not on
        i += length
    schedule = {"Indoor Lighting (kW)": power.tolist()}
    min_on, min_off = 5, 3
    eq = make_load(
        LightingLoad,
        "Indoor Lighting",
        schedule,
        steps,
        **{"Lighting Minimum On Time": min_on, "Lighting Minimum Off Time": min_off},
    )
    return {
        "meta": meta(
            "lighting_min_times",
            "public",
            "Minimum on and off times hold the mode; no ZIP data, so no reactive power.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment": {
            "class": "LightingLoad",
            "name": "Indoor Lighting",
            "zip": None,
            "min_on_minutes": min_on,
            "min_off_minutes": min_off,
        },
        "schedule": schedule,
        "outputs": run_equipment(eq, steps),
    }


def control_series(rng, steps, keys):
    """A control signal per step: none, empty, or a random subset of `keys`."""
    series = []
    for _ in range(steps):
        draw = rng.uniform()
        if draw < 0.3:
            series.append(None)
        elif draw < 0.4:
            series.append({})
        else:
            signal = {}
            for key, (low, high) in keys.items():
                if rng.uniform() < 0.5:
                    signal[key] = 0.0 if rng.uniform() < 0.15 else float(np.round(rng.uniform(low, high), 4))
            series.append(signal)
    return series


def case_scheduled_control():
    steps = 200
    rng = np.random.default_rng(5)
    power = np.round(rng.uniform(0.0, 3.0, steps), 4)
    gas = np.round(rng.uniform(0.0, 0.3, steps), 4)
    power[rng.uniform(size=steps) < 0.2] = 0.0
    gas[rng.uniform(size=steps) < 0.5] = 0.0
    schedule = {"Pool Heater (kW)": power.tolist(), "Pool Heater (therms/hour)": gas.tolist()}
    control = control_series(
        rng,
        steps,
        {"Load Fraction": (0.0, 1.5), "P Setpoint": (0.0, 4.0), "Gas Setpoint": (0.0, 0.4)},
    )
    eq = make_load(ScheduledLoad, "Pool Heater", schedule, steps, zip_name="Pool Heater")
    return {
        "meta": meta(
            "scheduled_control",
            "public",
            "External control of a load with an electric and a gas schedule.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment": {"class": "ScheduledLoad", "name": "Pool Heater", "zip": ZIP["Pool Heater"]},
        "schedule": schedule,
        "control": control,
        "outputs": run_equipment(eq, steps, control=control),
    }


def case_scheduled_ev():
    steps = 120
    rng = np.random.default_rng(71)
    # Two charging sessions at 7.2 kW with a taper, as a charging profile gives them.
    power = np.zeros(steps)
    power[10:45] = 7.2
    power[45:50] = np.round(np.linspace(6.0, 0.5, 5), 3)
    power[80:110] = np.round(rng.uniform(3.0, 7.2), 3)
    schedule = {"Scheduled EV (kW)": power.tolist()}
    control = control_series(rng, steps, {"Load Fraction": (0.0, 1.0), "P Setpoint": (0.0, 11.0)})
    eq = make_load(ScheduledEV, "Scheduled EV", schedule, steps)
    assert eq.end_use == "EV"
    return {
        "meta": meta(
            "scheduled_ev",
            "public",
            "An electric vehicle as a scheduled charging profile, with external control.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment": {"class": "ScheduledEV", "name": "Scheduled EV", "zip": None},
        "schedule": schedule,
        "control": control,
        "outputs": run_equipment(eq, steps, control=control),
    }


class NoEnvelope:
    """Stands in for `ochre.Models.Envelope` in the dwelling harness: no zones."""

    zones = {}


HARNESS_LOADS = [
    # (class, name, has electric schedule, has gas schedule)
    (ScheduledLoad, "MELs", True, False),
    (ScheduledLoad, "Refrigerator", True, False),
    (LightingLoad, "Indoor Lighting", True, False),
    (LightingLoad, "Exterior Lighting", True, False),
    (ScheduledLoad, "Pool Heater", True, True),
    (ScheduledLoad, "Gas Grill", False, True),
]


def case_dwelling_harness():
    steps = 240
    rng = np.random.default_rng(13)
    schedule = {}
    for _, name, electric, gas in HARNESS_LOADS:
        if electric:
            values = np.round(rng.uniform(0.0, 0.8, steps), 4)
            values[rng.uniform(size=steps) < 0.15] = 0.0
            schedule[f"{name} (kW)"] = values.tolist()
        if gas:
            values = np.round(rng.uniform(0.0, 0.2, steps), 4)
            values[rng.uniform(size=steps) < 0.4] = 0.0
            schedule[f"{name} (therms/hour)"] = values.tolist()
    # A stretch where nothing draws electric power, so a dead grid changes nothing.
    for key in schedule:
        if key.endswith("(kW)"):
            for i in range(150, 160):
                schedule[key][i] = 0.0

    voltage = np.round(rng.uniform(0.9, 1.1, steps), 4)
    voltage[::7] = 1.0
    voltage[60:70] = 0.0
    voltage[152:156] = 0.0
    voltage = [None if rng.uniform() < 0.1 else float(v) for v in voltage]

    by_end_use = control_series(rng, steps, {"Load Fraction": (0.0, 1.2)})
    by_name = control_series(rng, steps, {"Load Fraction": (0.0, 1.2), "P Setpoint": (0.0, 1.0)})
    control = []
    for other, mels in zip(by_end_use, by_name):
        signal = {}
        if other:
            signal["Other"] = other
        if mels is not None and rng.uniform() < 0.5:
            signal["MELs"] = mels
        if rng.uniform() < 0.2:
            signal["Lighting"] = {"Load Fraction": float(np.round(rng.uniform(0.0, 1.0), 4))}
        control.append(signal if signal or rng.uniform() < 0.5 else None)

    name = "harness"
    dwelling = object.__new__(Dwelling)
    Simulator.__init__(
        dwelling,
        start_time=START,
        time_res=STEP,
        duration=STEP * steps,
        name=name,
        verbosity=9,
        save_results=False,
    )
    dwelling.voltage = 1
    dwelling.total_p_kw = 0
    dwelling.total_q_kvar = 0
    dwelling.total_gas_therms_per_hour = 0
    dwelling.metrics_verbosity = 0
    dwelling.envelope = NoEnvelope()
    dwelling.zones_for_schedule = []
    dwelling.equipment = {}
    index = pd.date_range(START, periods=steps, freq=STEP)
    for cls, eq_name, _, _ in HARNESS_LOADS:
        eq = cls(
            name=eq_name,
            main_sim_name=name,
            start_time=START,
            time_res=STEP,
            duration=STEP * steps,
            schedule=pd.DataFrame(schedule, index=index),
            verbosity=9,
            save_results=False,
            **ZIP.get(eq_name, {}),
        )
        dwelling.equipment[eq_name] = eq
        dwelling.sub_simulators.append(eq)
    dwelling.equipment_by_end_use = {
        end_use: [e for e in dwelling.equipment.values() if e.end_use == end_use]
        for end_use in ALL_END_USES
    }

    rows = []
    per_equipment = {eq_name: [] for eq_name in dwelling.equipment}
    for i in range(steps):
        inputs = {} if voltage[i] is None else {"Voltage (-)": voltage[i]}
        signal = None if control[i] is None else {k: dict(v) for k, v in control[i].items()}
        results = dwelling.update(control_signal=signal, schedule_inputs=inputs)
        rows.append({k: plain(v) for k, v in results.items() if k != "Time"})
        for eq_name, eq in dwelling.equipment.items():
            per_equipment[eq_name].append(equipment_row(eq))

    return {
        "meta": meta(
            "dwelling_harness",
            "dwelling_harness",
            "OCHRE's Dwelling update methods over scheduled loads, with voltage, a dead grid and control.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment": [
            {"class": cls.__name__, "name": eq_name, "zip": ZIP.get(eq_name)}
            for cls, eq_name, _, _ in HARNESS_LOADS
        ],
        "schedule": schedule,
        "voltage": voltage,
        "control": control,
        "outputs": {
            "dwelling": columns(rows),
            "equipment": {eq_name: columns(r) for eq_name, r in per_equipment.items()},
        },
    }


def exact_discrete(a_c, b_c, step_s, n_energy_flow_states):
    """The discrete matrices of an RC model at 60 digits, rounded to doubles.

    Both come from the exponential of the block matrix [[A_c, B_c], [0, 0]]
    times the step, which holds for a singular A_c as well. The continuous
    matrices are OCHRE's doubles taken as exact.
    """
    n, m = b_c.shape
    with mpmath.workdps(60):
        block = mpmath.zeros(n + m, n + m)
        for i in range(n):
            for j in range(n):
                block[i, j] = mpmath.mpf(float(a_c[i, j])) * step_s
            for j in range(m):
                block[i, n + j] = mpmath.mpf(float(b_c[i, j])) * step_s
        exponential = mpmath.expm(block)
        a = [[float(exponential[i, j]) for j in range(n)] for i in range(n)]
        b = [[float(exponential[i, n + j]) for j in range(m)] for i in range(n)]
    # RCModel zeroes the carry-over of its energy flow states.
    for i in range(n - n_energy_flow_states, n):
        a[i][i] = 0.0
    return a, b


def rc_model_run(name, capacitances, resistances, external, step_s, seed, steps=60, **kwargs):
    """Build one `RCModel`, record its matrices and step it with random inputs."""
    rng = np.random.default_rng(seed)
    model = RCModel(
        capacitances=dict(capacitances),
        resistances={(a, b): r for a, b, r in resistances},
        external_nodes=list(external),
        name=name,
        start_time=START,
        time_res=dt.timedelta(seconds=step_s),
        duration=dt.timedelta(seconds=step_s) * steps,
        verbosity=0,
        save_results=False,
        **kwargs,
    )
    n_nodes = len(capacitances)
    initial = np.zeros(model.nx)
    initial[:n_nodes] = np.round(rng.uniform(10.0, 60.0, n_nodes), 3)
    model.states[:] = initial
    # Temperatures for the external nodes, heat for the internal ones.
    is_temperature = [input_name.startswith("T_") for input_name in model.input_names]
    # Solve for the heat into a node that brings that node to a temperature,
    # alone or shared with the next node that takes heat. Heat far from the
    # node has no effect on it within a step, and the solve would be noise.
    heat_inputs = [i for i, t in enumerate(is_temperature) if not t]
    first = int(rng.integers(0, len(heat_inputs)))
    solve_inputs = heat_inputs[first : first + 2] if seed % 3 else heat_inputs[first : first + 1]
    solve_state = model.state_names.index("T_" + model.input_names[solve_inputs[0]][2:])
    solve_ratios = [0.75, 0.25] if len(solve_inputs) == 2 and seed % 2 else None

    inputs, controls, next_states, solved = [], [], [], []
    for _ in range(steps):
        values = [
            float(np.round(rng.uniform(-5.0, 35.0), 3)) if t else float(np.round(rng.uniform(0.0, 4000.0), 1))
            for t in is_temperature
        ]
        model.update_inputs(values)
        desired = float(np.round(rng.uniform(20.0, 60.0), 3))
        solved.append(
            {
                "desired": desired,
                "input_change": float(
                    model.solve_for_inputs(
                        solve_state, solve_inputs, desired, u_ratios=solve_ratios, solve_as_output=False
                    )
                ),
            }
        )
        draw = rng.uniform()
        if draw < 0.6:
            control = None
            model.update_model()
        elif draw < 0.85:
            # A dictionary replaces the named inputs.
            picks = rng.choice(model.nu, size=min(2, model.nu), replace=False)
            control = {"replace": [[int(i), float(np.round(rng.uniform(0.0, 500.0), 2))] for i in picks]}
            model.update_model({model.input_names[i]: v for i, v in control["replace"]})
        else:
            # A full list replaces every input.
            control = {"all": [float(np.round(rng.uniform(0.0, 50.0), 2)) for _ in range(model.nu)]}
            model.update_model(control["all"])
        inputs.append(values)
        controls.append(control)
        next_states.append(model.next_states.tolist())
        model.update_results()

    a_exact, b_exact = exact_discrete(model.A_c, model.B_c, step_s, model.n_energy_flow_states)
    return {
        "name": name,
        "capacitances": [[node, value] for node, value in capacitances],
        "resistances": [[a, b, r] for a, b, r in resistances],
        "external_nodes": list(external),
        "energy_flow_states": [list(pair) for pair in kwargs.get("energy_flow_states", [])],
        "unused_inputs": list(kwargs.get("unused_inputs", [])),
        "step_s": step_s,
        "state_names": list(model.state_names),
        "input_names": list(model.input_names),
        "A_c": model.A_c.tolist(),
        "B_c": model.B_c.tolist(),
        "A": model.A.tolist(),
        "B": model.B.tolist(),
        "A_exact": a_exact,
        "B_exact": b_exact,
        "initial_states": initial.tolist(),
        "inputs": inputs,
        "control": controls,
        "next_states": next_states,
        "solve": {"state": solve_state, "inputs": solve_inputs, "ratios": solve_ratios, "steps": solved},
    }


def case_rc_models():
    chain = [("N1", 4.0e5), ("N2", 9.0e5), ("N3", 2.5e5), ("N4", 6.0e5)]
    chain_r = [
        ("AMB", "N1", 0.004),
        ("N1", "N2", 0.002),
        ("N2", "N3", 0.0035),
        ("N3", "N4", 0.0015),
        ("N4", "GND", 0.006),
        ("N2", "AMB", 0.05),
    ]
    tank = [(f"W{i}", 4.186e3 * 189.0 / 12) for i in range(1, 13)]
    tank_r = [(f"W{i}", f"W{i + 1}", 0.38) for i in range(1, 12)]
    tank_r += [(f"W{i}", "AMB", 16.0 + 0.5 * i) for i in range(1, 13)]
    models = [
        rc_model_run("one_node", [("INT", 2.0e5)], [("INT", "EXT", 0.01)], ["EXT"], 60, 1),
        rc_model_run("chain_1min", chain, chain_r, ["AMB", "GND"], 60, 2),
        rc_model_run("chain_15min", chain, chain_r, ["AMB", "GND"], 900, 3),
        rc_model_run("chain_1s", chain, chain_r, ["AMB", "GND"], 1, 4),
        rc_model_run(
            "stiff_1h",
            [("FAST", 5.0e2), ("MID", 3.0e4), ("SLOW", 8.0e6)],
            [("FAST", "MID", 1.0e-3), ("MID", "SLOW", 0.02), ("SLOW", "OUT", 5.0), ("FAST", "OUT", 0.3)],
            ["OUT"],
            3600,
            5,
        ),
        rc_model_run(
            "floating_star",
            [("A", 3.0e5), ("B", 5.0e5), ("C", 2.0e5)],
            [
                ("A", "B", 0.02),
                ("A", "F1", 0.004),
                ("F1", "B", 0.006),
                ("F1", "AMB", 0.03),
                ("B", "C", 0.01),
                ("C", "F2", 0.0),
                ("F2", "AMB", 0.08),
                ("F2", "B", 0.05),
            ],
            ["AMB"],
            60,
            6,
        ),
        rc_model_run(
            "energy_flow",
            chain,
            chain_r,
            ["AMB", "GND"],
            60,
            7,
            energy_flow_states=[("AMB", "N1"), ("N1", "N2"), ("GND", "N4")],
        ),
        rc_model_run(
            "unused_inputs", chain, chain_r, ["AMB", "GND"], 300, 8, unused_inputs=["H_N2", "H_N3", "T_GND"]
        ),
        rc_model_run("tank_12_nodes", tank, tank_r, ["AMB"], 60, 9),
        rc_model_run("tank_12_nodes_10min", tank, tank_r, ["AMB"], 600, 10),
    ]
    return {
        "meta": meta(
            "rc_models",
            "public",
            "RCModel matrices, time steps and solve_for_inputs for networks of several shapes.",
        ),
        "models": models,
    }


WATER_COLUMNS = [
    "Water Heating (L/min)",
    "Clothes Washer (L/min)",
    "Dishwasher (L/min)",
    "Mains Temperature (C)",
    "Zone Temperature (C)",
]


def water_schedule(rng, steps, step_s, tempered_max, hot_max):
    """Draws in bursts, a slowly moving mains temperature and a zone temperature."""
    tempered = np.zeros(steps)
    washer = np.zeros(steps)
    dishwasher = np.zeros(steps)
    i = 0
    while i < steps:
        length = int(rng.integers(1, 8))
        kind = rng.uniform()
        if kind < 0.25:
            tempered[i : i + length] = np.round(rng.uniform(0.5, tempered_max), 2)
        elif kind < 0.35:
            washer[i : i + length] = np.round(rng.uniform(0.5, hot_max), 2)
        elif kind < 0.45:
            dishwasher[i : i + length] = np.round(rng.uniform(0.5, hot_max), 2)
        elif kind < 0.5:
            tempered[i : i + length] = np.round(rng.uniform(0.5, tempered_max), 2)
            washer[i : i + length] = np.round(rng.uniform(0.5, hot_max), 2)
        i += length + int(rng.integers(0, 6))
    hours = np.arange(steps) * step_s / 3600
    return {
        "Water Heating (L/min)": tempered.tolist(),
        "Clothes Washer (L/min)": washer.tolist(),
        "Dishwasher (L/min)": dishwasher.tolist(),
        "Mains Temperature (C)": np.round(11.0 + 3.0 * np.sin(hours / 5.0), 3).tolist(),
        "Zone Temperature (C)": np.round(20.0 + 1.5 * np.cos(hours / 3.0), 3).tolist(),
    }


def water_tank_run(name, cls, seed, step_s, steps, properties, elements, tempered_max, hot_max, **kwargs):
    """Step one OCHRE water tank with scheduled draws and thermostat-like heat.

    `elements` lists (node index, watts, on below, off above): heat goes into
    that node while a simple thermostat on it calls. The heat is decided here
    from OCHRE's states and recorded, so the comparison replays it as given.
    """
    rng = np.random.default_rng(seed)
    schedule = water_schedule(rng, steps, step_s, tempered_max, hot_max)
    time_res = dt.timedelta(seconds=step_s)
    model = cls(
        start_time=START,
        time_res=time_res,
        duration=time_res * steps,
        schedule=pd.DataFrame(schedule, index=pd.date_range(START, periods=steps, freq=time_res)),
        verbosity=0,
        save_results=False,
        **properties,
        **kwargs,
    )
    # Count the steps in which a lower node ended up warmer and the tank mixed.
    mixed = []
    mix = model.run_inversion_mixing_rule
    model.run_inversion_mixing_rule = lambda: (mixed.append(1), mix())[1]
    calling = [False] * len(elements)
    rows, injections, next_states = [], [], []
    initial = model.states.tolist()
    for i in range(steps):
        model.update_inputs()
        heat = np.zeros(model.nx)
        for k, (node, watts, on_below, off_above) in enumerate(elements):
            if model.states[node] < on_below:
                calling[k] = True
            elif model.states[node] > off_above:
                calling[k] = False
            if calling[k]:
                heat[node] += watts
        # Every tenth step runs without a control signal, as a tank does on its own.
        signal = None if i % 10 == 9 else heat
        model.update_model(signal)
        injections.append(None if signal is None else heat.tolist())
        next_states.append(model.next_states.tolist())
        rows.append(
            {
                "draw_total": float(model.draw_total),
                "h_delivered": float(model.h_delivered),
                "h_injections": float(model.h_injections),
                "h_loss": float(model.h_loss),
                "h_unmet_load": float(model.h_unmet_load),
                "outlet_temp": float(model.outlet_temp),
                "average_temp": float(model.states.dot(model.vol_fractions)),
            }
        )
        model.update_results()
    return {
        "name": name,
        "class": cls.__name__,
        "step_s": step_s,
        "properties": properties,
        "volume_fractions": model.vol_fractions.tolist(),
        "tempered_draw_temp": float(model.tempered_draw_temp),
        "initial_states": initial,
        "capacitances": model.capacitances.tolist(),
        "A": model.A.tolist(),
        "B": model.B.tolist(),
        "schedule": schedule,
        "heat_injections": injections,
        "inversion_mixing_steps": len(mixed),
        "next_states": next_states,
        "outputs": columns(rows),
    }


def case_water_tanks():
    tank = {"Tank Volume (L)": 189.27, "Tank Height (m)": 1.22, "UA (W/K)": 2.1}
    small = {"Tank Volume (L)": 113.56, "Tank Height (m)": 0.85, "Heat Transfer Coefficient (W/m^2/K)": 0.9}
    models = [
        # Twelve nodes with an upper and a lower element; draws stay inside a node.
        water_tank_run(
            "twelve_nodes", StratifiedWaterModel, 21, 60, 240, tank,
            [(2, 4500.0, 47.0, 51.0), (9, 4500.0, 46.0, 51.0)], 9.0, 6.0,
        ),
        # Draws larger than a node, so water moves through several nodes in a step.
        water_tank_run(
            "twelve_nodes_large_draws", StratifiedWaterModel, 22, 300, 150, tank,
            [(2, 4500.0, 46.0, 50.0), (9, 4500.0, 44.0, 50.0)], 14.0, 9.0,
            **{"Initial Temperature (C)": 50.0},
        ),
        # The two-node tank with its own rule for where a draw takes its heat.
        water_tank_run(
            "two_nodes", TwoNodeWaterModel, 23, 60, 300, tank,
            [(0, 4500.0, 46.0, 51.0), (1, 4500.0, 44.0, 51.0)], 12.0, 8.0,
        ),
        water_tank_run(
            "two_nodes_10min", TwoNodeWaterModel, 24, 600, 200, small,
            [(1, 4500.0, 44.0, 50.0)], 18.0, 12.0,
            **{"Mixed Delivery Temperature (C)": 43.0, "Setpoint Temperature (C)": 52.0, "Deadband Temperature (C)": 4.0},
        ),
        water_tank_run(
            "one_node_15min", OneNodeWaterModel, 25, 900, 160, tank,
            [(0, 4500.0, 46.0, 51.0)], 4.0, 2.5,
        ),
        water_tank_run(
            "uneven_nodes", StratifiedWaterModel, 26, 120, 300, tank,
            [(3, 5500.0, 44.0, 50.0)], 10.0, 7.0,
            water_vol_fractions=[1, 2, 3, 4],
        ),
    ]
    return {
        "meta": meta(
            "water_tanks",
            "public",
            "Water tank models with scheduled draws and heat injected by node.",
        ),
        "models": models,
    }


WATER_HEATER = "Electric Resistance Water Heater"


def water_heater_row(eq):
    """One water heater and its tank after `update`."""
    tank = eq.model
    return {
        **equipment_row(eq),
        "delivered_heat": float(eq.delivered_heat),
        "sensible_gain": float(eq.sensible_gain),
        "setpoint_temp": float(eq.setpoint_temp),
        "deadband_temp": float(eq.deadband_temp),
        "duty_cycle": [float(eq.duty_cycle_by_mode[mode]) for mode in eq.modes],
        "tank_states": tank.states.tolist(),
        "outlet_temp": float(tank.outlet_temp),
        "h_delivered": float(tank.h_delivered),
        "h_loss": float(tank.h_loss),
        "h_unmet_load": float(tank.h_unmet_load),
        **(
            {
                "hp_cop": float(eq.hp_cop),
                "hp_capacity": float(eq.hp_capacity),
                "latent_gain": float(eq.latent_gain),
                "er_only_mode": bool(eq.er_only_mode),
            }
            if isinstance(eq, HeatPumpWaterHeater)
            else {}
        ),
    }


def water_heater_run(
    name, seed, step_s, steps, properties, tempered_max, hot_max, description,
    scheduled=None, control_keys=None, dead_grid=None, cls=None, surroundings=None,
):
    """Step one OCHRE electric resistance or heat pump water heater.

    `cls` is the heater's class, a resistance heater when absent.
    `surroundings` changes the schedule after it is drawn, to set the
    temperatures around a heat pump.

    `scheduled` adds schedule columns for setpoint, deadband or maximum power;
    `control_keys` draws external control signals; `dead_grid` lists steps at
    which a voltage of zero is written into the heater's schedule.
    """
    rng = np.random.default_rng(seed)
    schedule = water_schedule(rng, steps, step_s, tempered_max, hot_max)
    block = max(1, 1800 // step_s)
    for column, (low, high) in (scheduled or {}).items():
        values = np.repeat(np.round(rng.uniform(low, high, steps // block + 1), 2), block)[:steps]
        schedule[column] = values.tolist()
    if surroundings is not None:
        surroundings(schedule)
    control = control_series(rng, steps, control_keys) if control_keys else None
    if control:
        for signal in control:
            if signal and "Load Fraction" in signal:
                # A water heater takes a load fraction of 0 or 1 only.
                signal["Load Fraction"] = 0.0 if signal["Load Fraction"] < 0.3 else 1.0
    time_res = dt.timedelta(seconds=step_s)
    cls = cls or ElectricResistanceWaterHeater
    eq = cls(
        start_time=START,
        time_res=time_res,
        duration=time_res * steps,
        schedule=pd.DataFrame(schedule, index=pd.date_range(START, periods=steps, freq=time_res)),
        verbosity=9,
        save_results=False,
        save_ebm_results=True,
        **ZIP.get(cls.name, {}),
        **properties,
    )
    initial = eq.model.states.tolist()
    use_ideal = bool(eq.use_ideal_capacity)
    # Count the warnings of the heater and its tank instead of printing them.
    warned = []
    eq.warn = lambda *msg: warned.append(msg)
    eq.model.warn = lambda *msg: warned.append(msg)
    rows = []
    stopped = None
    for i in range(steps):
        signal = dict(control[i]) if control and control[i] is not None else None
        try:
            if dead_grid is None:
                results = eq.update(control_signal=signal)
            else:
                eq.update_inputs()
                eq.current_schedule["Voltage (-)"] = 0.0 if i in dead_grid else 1.0
                eq.update_model(signal)
                results = eq.update_results()
        except ModelException as error:
            # OCHRE stops the run. The schedule is kept up to this step.
            stopped = {"step": i, "message": str(error)}
            schedule = {column: values[: i + 1] for column, values in schedule.items()}
            control = control[: i + 1] if control else control
            break
        rows.append({**water_heater_row(eq), "ebm": ebm_values(results, eq.end_use)})
    out = columns(rows)
    out["mode_cycles"] = dict(eq.mode_cycles)
    return {
        "name": name,
        "description": description,
        "drive": "public" if dead_grid is None else "injected_voltage",
        "step_s": step_s,
        "properties": properties,
        "use_ideal_capacity": use_ideal,
        "class": cls.name,
        "is_electric": bool(eq.is_electric),
        "initial_states": initial,
        "schedule": schedule,
        "control": control,
        "dead_grid_steps": sorted(dead_grid) if dead_grid is not None else None,
        "warnings": len(warned),
        "stopped": stopped,
        "outputs": out,
    }


def case_water_heaters():
    base = {
        "Tank Volume (L)": 189.27,
        "Tank Height (m)": 1.22,
        "UA (W/K)": 2.1,
        "Setpoint Temperature (C)": 51.67,
    }
    setpoint = {"Setpoint": (46.0, 56.0)}
    runs = [
        water_heater_run(
            "two_nodes_thermostat", 31, 60, 300, base, 12.0, 8.0,
            "OCHRE's default water heater: two nodes, thermostat on both elements.",
        ),
        water_heater_run(
            "twelve_nodes_thermostat", 32, 60, 200,
            {**base, "water_nodes": 12, "Water Heating Minimum On Time": 2, "Water Heating Minimum Off Time": 1},
            9.0, 6.0,
            "Twelve nodes with elements at nodes 3 and 10 and minimum on and off times.",
        ),
        water_heater_run(
            "two_nodes_ideal_10min", 33, 600, 150, base, 9.0, 6.0,
            "Ideal capacity at a ten-minute step: duty cycles for both elements.",
        ),
        water_heater_run(
            "one_node_ideal_15min", 34, 900, 120, {**base, "water_nodes": 1}, 4.0, 2.5,
            "One node at ideal capacity, solved from the tank model.",
        ),
        water_heater_run(
            "twelve_nodes_ideal_1min", 35, 60, 200,
            {**base, "water_nodes": 12, "use_ideal_capacity": True}, 9.0, 6.0,
            "Ideal capacity forced at a one-minute step on a twelve-node tank.",
        ),
        water_heater_run(
            "scheduled_controls", 36, 60, 300,
            {
                **base,
                "Efficiency (-)": 0.95,
                "Max Setpoint Ramp Rate (C/min)": 0.2,
                "Deadband Temperature (C)": 4.0,
            },
            12.0, 8.0,
            "Setpoint, deadband and maximum power from the schedule, with a ramp rate.",
            scheduled={
                "Water Heating Setpoint (C)": (47.0, 56.0),
                "Water Heating Deadband (C)": (3.0, 8.0),
                "Water Heating Max Power (kW)": (2.5, 5.5),
            },
        ),
        water_heater_run(
            "external_control", 37, 60, 300,
            {**base, "Capacity (W)": 5500.0, "Max Power (kW)": 5.0, "Max Tank Temperature (C)": 54.0},
            12.0, 8.0,
            "External setpoint (clipped at the maximum), deadband, maximum power and load fraction.",
            control_keys={
                "Setpoint": (46.0, 57.0),
                "Deadband": (3.0, 8.0),
                "Max Power": (2.0, 6.0),
                "Load Fraction": (0.0, 1.0),
            },
        ),
        water_heater_run(
            "external_control_over_schedule", 38, 60, 300, base, 12.0, 8.0,
            "External signals replace scheduled values for one step.",
            scheduled={
                "Water Heating Setpoint (C)": (47.0, 55.0),
                "Water Heating Deadband (C)": (3.0, 8.0),
                "Water Heating Max Power (kW)": (3.0, 5.5),
            },
            control_keys={"Setpoint": (46.0, 56.0), "Deadband": (3.0, 8.0), "Max Power": (2.0, 6.0)},
        ),
        water_heater_run(
            "dead_grid", 39, 60, 240, base, 12.0, 8.0,
            "A voltage of zero switches the heater off.",
            control_keys=setpoint,
            dead_grid=set(range(40, 75)) | set(range(200, 203)) | {230},
        ),
        water_heater_run(
            "ideal_dead_grid", 40, 300, 120, base, 9.0, 6.0,
            "A voltage of zero at ideal capacity.",
            dead_grid=set(range(30, 42)) | {100},
        ),
    ]
    return {
        "meta": meta(
            "water_heaters",
            "public",
            "Electric resistance water heaters; each run names how it was driven.",
        ),
        "runs": runs,
    }


def case_gas_water_heaters():
    base = {
        "Tank Volume (L)": 151.4,
        "Tank Height (m)": 1.3,
        "UA (W/K)": 4.3,
        "Setpoint Temperature (C)": 51.67,
        "Capacity (W)": 9000.0,
        "Efficiency (-)": 0.78,
        "Energy Factor (-)": 0.62,
    }
    run = lambda *args, **kwargs: water_heater_run(*args, cls=GasWaterHeater, **kwargs)
    return {
        "meta": meta(
            "gas_water_heaters",
            "public",
            "OCHRE's GasWaterHeater with scheduled draws: one burner behind one thermostat or at ideal "
            "capacity. Runs with a dead grid write the voltage into the heater's schedule.",
        ),
        "runs": [
            run(
                "two_nodes_thermostat", 61, 60, 300, base, 12.0, 8.0,
                "The default gas heater: two nodes, one thermostat, a standing pilot (energy factor "
                "below 0.7), so it needs no electricity.",
            ),
            run(
                "twelve_nodes_thermostat", 62, 60, 240,
                {**base, "water_nodes": 12, "Energy Factor (-)": 0.75,
                 "Water Heating Minimum On Time": 2, "Water Heating Minimum Off Time": 1},
                9.0, 6.0,
                "Twelve nodes, the thermostat on the mean of two of them, minimum on and off times.",
            ),
            run(
                "two_nodes_ideal_10min", 63, 600, 150, {**base, "Energy Factor (-)": 0.82}, 9.0, 6.0,
                "Ideal capacity at a ten-minute step for a condensing heater.",
            ),
            run(
                "one_node_ideal_15min", 64, 900, 96, {**base, "water_nodes": 1}, 4.0, 2.5,
                "One node at ideal capacity, solved from the tank model.",
            ),
            run(
                "external_control_and_limits", 65, 60, 300,
                {**base, "Max Power (kW)": 9.0, "Max Tank Temperature (C)": 54.0,
                 "Max Setpoint Ramp Rate (C/min)": 0.3},
                12.0, 8.0,
                "External setpoint, deadband, maximum power and load fraction.",
                control_keys={
                    "Setpoint": (46.0, 57.0),
                    "Deadband": (3.0, 8.0),
                    "Max Power": (5.0, 13.0),
                    "Load Fraction": (0.0, 1.0),
                },
            ),
            run(
                "dead_grid", 66, 60, 200, {**base, "Energy Factor (-)": 0.75}, 12.0, 8.0,
                "A voltage of zero in the heater's own schedule switches it off, whatever it needs.",
                dead_grid=set(range(40, 70)) | set(range(120, 135)),
            ),
        ],
    }


def generator_run(
    name, cls, seed, step_s, steps, description, schedule=None, net_power=None,
    control_keys=None, dead_grid=None, **kwargs,
):
    """Step one OCHRE gas generator or fuel cell.

    `schedule` holds its schedule columns; `net_power` is given at every step
    as a schedule input, as a dwelling gives it.
    """
    rng = np.random.default_rng(seed + 2000)
    time_res = dt.timedelta(seconds=step_s)
    index = pd.date_range(START, periods=steps, freq=time_res)
    control = control_series(rng, steps, control_keys) if control_keys else None
    if control:
        for signal in control:
            if signal and "Self Consumption Mode" in signal:
                signal["Self Consumption Mode"] = bool(signal["Self Consumption Mode"] > 0.5)
    eq = cls(
        start_time=START,
        time_res=time_res,
        duration=time_res * steps,
        schedule=pd.DataFrame(schedule, index=index) if schedule else None,
        verbosity=9,
        save_results=False,
        **ZIP.get(cls.name, {}),
        **kwargs,
    )
    built = generator_description(eq)
    warned = []
    eq.warn = lambda *msg: warned.append(msg)
    rows = []
    for i in range(steps):
        inputs = {} if net_power is None else {"net_power": net_power[i]}
        signal = dict(control[i]) if control and control[i] is not None else None
        if dead_grid is None:
            eq.update(control_signal=signal, schedule_inputs=inputs)
        else:
            eq.update_inputs(inputs)
            eq.current_schedule["Voltage (-)"] = 0.0 if i in dead_grid else 1.0
            eq.update_model(signal)
            eq.update_results()
        rows.append(generator_row(eq))
    return {
        "name": name,
        "description": description,
        "drive": "public" if dead_grid is None else "injected_voltage",
        "step_s": step_s,
        "generator": built,
        "schedule": schedule,
        "net_power": net_power,
        "control": control,
        "dead_grid_steps": sorted(dead_grid) if dead_grid is not None else None,
        "warnings": len(warned),
        "outputs": columns(rows),
    }


def generator_row(eq):
    """One generator after `update_model`."""
    return {
        **equipment_row(eq),
        "power_setpoint": float(eq.power_setpoint),
        "efficiency": float(eq.efficiency),
        "power_input": float(eq.power_input),
        "sensible_gain": float(eq.sensible_gain),
    }


def generator_description(eq):
    """One OCHRE generator as the crate describes it."""
    return {
        "name": type(eq).name,
        "capacity_kw": float(eq.capacity),
        "capacity_min_kw": None if eq.capacity_min is None else float(eq.capacity_min),
        "ramp_rate_kw_per_min": None if eq.ramp_rate is None else float(eq.ramp_rate),
        "efficiency": float(eq.efficiency_rated),
        "efficiency_type": eq.efficiency_type,
        "efficiency_curve": None if eq.efficiency_curve is None else [
            [float(x), float(y)] for x, y in zip(eq.efficiency_curve.x, eq.efficiency_curve.y)
        ],
        "self_consumption_mode": bool(eq.self_consumption_mode),
        "import_limit_kw": float(eq.import_limit),
        "export_limit_kw": float(eq.export_limit),
        "zip": bool(eq.zip_data is not None),
    }


def case_gas_generators():
    rng = np.random.default_rng(90)
    power = "Gas Generator Electric Power (kW)"

    def net(steps, low, high):
        """A dwelling's net power in kW: a slow wave with noise."""
        wave = (low + high) / 2 + (high - low) / 2 * np.sin(np.arange(steps) / 17.0)
        return np.round(wave + rng.normal(0, 0.4, steps), 4).tolist()

    # A parameter file with a minimum operating power and without a ramp rate,
    # neither of which OCHRE takes as a keyword.
    folder = pathlib.Path(tempfile.mkdtemp())
    parameters = folder / "generator.csv"
    parameters.write_text(
        "Description,Name,Value,Units\n"
        "Max power,capacity,5,kW\n"
        "Efficiency,efficiency,0.4,fraction\n"
        "Min power,capacity_min,0.8,kW\n"
        "Import limit,import_limit,0.5,kW\n"
        "Export limit,export_limit,0,kW\n"
    )
    limits = lambda steps: {
        "Gas Generator Max Import Limit (kW)": np.repeat(np.round(rng.uniform(0, 2, steps // 30 + 1), 2), 30)[:steps].tolist(),
        "Gas Generator Max Export Limit (kW)": np.repeat(np.round(rng.uniform(0, 1, steps // 30 + 1), 2), 30)[:steps].tolist(),
    }
    return {
        "meta": meta(
            "gas_generators",
            "public",
            "OCHRE's GasGenerator and GasFuelCell: scheduled power and self-consumption of a net power "
            "given at every step, with ramp rate, limits, the three efficiency types and control "
            "signals. Runs with a dead grid write the voltage into the device's schedule.",
        ),
        "runs": [
            generator_run(
                "power_schedule_is_not_read", GasGenerator, 1, 60, 60,
                "A power schedule and limits in the schedule: OCHRE passes a generator only net_power, "
                "so it stays off.",
                schedule={power: power_blocks(rng, 60, -7.0, -1.0).tolist(), **limits(60)},
            ),
            generator_run(
                "setpoint_default", GasGenerator, 7, 60, 240,
                "The default generator under power setpoints: it cannot consume, and its generation "
                "rises by 0.1 kW per minute at most.",
                control_keys={"P Setpoint": (-7.0, 2.0)},
            ),
            generator_run(
                "self_consumption", GasGenerator, 2, 60, 300,
                "Self-consumption of a dwelling's net power, with import and export limits.",
                net_power=net(300, -1.0, 6.0), self_consumption_mode=True,
                capacity=4.0, efficiency=0.32, ramp_rate=1.5, import_limit=1.0, export_limit=0.3,
            ),
            generator_run(
                "fuel_cell_controlled", GasFuelCell, 3, 300, 200,
                "A fuel cell with its efficiency curve, under control signals.",
                net_power=net(200, 0.0, 5.0), capacity=5.0, efficiency=0.55, ramp_rate=0.4,
                control_keys={
                    "P Setpoint": (-6.0, 1.0),
                    "Self Consumption Mode": (0.0, 1.0),
                    "Max Import Limit": (0.0, 2.0),
                    "Max Export Limit": (0.0, 1.0),
                },
            ),
            generator_run(
                "quadratic_efficiency", GasGenerator, 4, 60, 120,
                "The quadratic efficiency type, which OCHRE caps at 0.001.",
                net_power=net(120, 0.0, 6.0), self_consumption_mode=True, efficiency_type="quadratic",
                efficiency=0.35, ramp_rate=3.0,
            ),
            generator_run(
                "minimum_power_and_scheduled_limits", GasGenerator, 5, 60, 240,
                "A minimum operating power, no ramp rate, and import and export limits by control signal.",
                net_power=net(240, -0.5, 4.0), self_consumption_mode=True,
                parameter_file=str(parameters),
                control_keys={"Max Import Limit": (0.0, 2.0), "Max Export Limit": (0.0, 1.0)},
            ),
            generator_run(
                "dead_grid", GasGenerator, 6, 60, 200,
                "A voltage of zero in the generator's schedule switches it off.",
                net_power=net(200, 0.5, 4.0), self_consumption_mode=True, efficiency=0.3, ramp_rate=2.0,
                dead_grid=set(range(40, 70)) | set(range(120, 135)),
            ),
        ],
    }


def case_tankless_water_heaters():
    # OCHRE's water model asks for a tank volume before the ideal model replaces it.
    base = {"Setpoint Temperature (C)": 51.67, "Tank Volume (L)": 10.0}
    electric = lambda *args, **kwargs: water_heater_run(*args, cls=TanklessWaterHeater, **kwargs)
    gas = lambda *args, **kwargs: water_heater_run(*args, cls=GasTanklessWaterHeater, **kwargs)
    return {
        "meta": meta(
            "tankless_water_heaters",
            "public",
            "OCHRE's TanklessWaterHeater and GasTanklessWaterHeater with scheduled draws, behind its "
            "IdealWaterModel. Runs with a dead grid write the voltage into the heater's schedule.",
        ),
        "runs": [
            electric(
                "electric_1min", 71, 60, 300, base, 12.0, 8.0,
                "The default electric tankless heater: 20 kW, which the larger draws exceed.",
            ),
            electric(
                "electric_small_10min", 72, 600, 144,
                {**base, "Capacity (W)": 9000.0, "Efficiency (-)": 0.98, "Mixed Delivery Temperature (C)": 38.0},
                6.0, 4.0,
                "A small heater at a ten-minute step with fixtures that mix down to 38 degrees C.",
            ),
            electric(
                "electric_external_control", 73, 60, 300,
                {**base, "Max Power (kW)": 15.0, "Max Tank Temperature (C)": 54.0,
                 "Water Heating Minimum On Time": 2},
                10.0, 6.0,
                "External setpoint, maximum power and load fraction, and a minimum on time.",
                control_keys={"Setpoint": (44.0, 57.0), "Max Power": (6.0, 22.0), "Load Fraction": (0.0, 1.0)},
            ),
            gas(
                "gas_1min", 74, 60, 300,
                {**base, "Capacity (W)": 30000.0, "Efficiency (-)": 0.82, "Parasitic Power (W)": 65.0},
                12.0, 8.0,
                "A gas-fired tankless heater: gas for the heat, constant electric power beside it.",
            ),
            gas(
                "gas_dead_grid", 75, 60, 200,
                {**base, "Capacity (W)": 18000.0, "Efficiency (-)": 0.92, "Parasitic Power (W)": 40.0},
                12.0, 8.0,
                "With a voltage of zero the burner stops and the electric power is zero.",
                dead_grid=set(range(40, 70)) | set(range(120, 135)),
            ),
        ],
    }


def battery_row(eq):
    """One battery after `update`."""
    return {
        **equipment_row(eq),
        "power_setpoint": float(eq.power_setpoint),
        "power_input": float(eq.power_input),
        "efficiency": float(eq.efficiency),
        "soc": float(eq.soc),
        "capacity_kwh": float(eq.capacity_kwh),
        "capacity_kwh_nominal": float(eq.capacity_kwh_nominal),
        "degradation_states": None if eq.degradation_states is None else [float(q) for q in eq.degradation_states],
        "sensible_gain": float(eq.sensible_gain),
        "temperature": None if eq.thermal_model is None else float(eq.thermal_model.states[0]),
    }


def power_blocks(rng, steps, low, high, idle=0.25):
    """A power schedule in blocks: charging, discharging or idle."""
    power = np.zeros(steps)
    i = 0
    while i < steps:
        length = int(rng.integers(2, 12))
        if rng.uniform() > idle:
            power[i : i + length] = np.round(rng.uniform(low, high), 3)
        i += length
    return power


def battery_run(
    name, seed, step_s, steps, description, schedule=None, net_power=None, pv_power=None,
    control_keys=None, dead_grid=None, **kwargs,
):
    """Step one OCHRE battery.

    `schedule` holds its schedule columns. `net_power` and `pv_power` are given
    at every step as schedule inputs, as a dwelling gives them.
    """
    rng = np.random.default_rng(seed + 1000)
    time_res = dt.timedelta(seconds=step_s)
    index = pd.date_range(START, periods=steps, freq=time_res)
    control = control_series(rng, steps, control_keys) if control_keys else None
    if control:
        for signal in control:
            if signal and "Self Consumption Mode" in signal:
                signal["Self Consumption Mode"] = bool(signal["Self Consumption Mode"] > 0.5)
    eq = Battery(
        start_time=START,
        time_res=time_res,
        duration=time_res * steps,
        schedule=pd.DataFrame(schedule, index=index) if schedule else None,
        verbosity=9,
        save_results=False,
        save_ebm_results=True,
        **kwargs,
    )
    warned = []
    eq.warn = lambda *msg: warned.append(msg)
    rows = []
    for i in range(steps):
        inputs = {}
        if net_power is not None:
            inputs["net_power"] = net_power[i]
        if pv_power is not None:
            inputs["pv_power"] = pv_power[i]
        signal = dict(control[i]) if control and control[i] is not None else None
        if dead_grid is None:
            results = eq.update(control_signal=signal, schedule_inputs=inputs)
        else:
            eq.update_inputs(inputs)
            eq.current_schedule["Voltage (-)"] = 0.0 if i in dead_grid else 1.0
            eq.update_model(signal)
            results = eq.update_results()
        rows.append({**battery_row(eq), "ebm": ebm_values(results, eq.end_use)})
    return {
        "name": name,
        "description": description,
        "drive": "public" if dead_grid is None else "injected_voltage",
        "step_s": step_s,
        "arguments": kwargs,
        "schedule": schedule,
        "net_power": net_power,
        "pv_power": pv_power,
        "control": control,
        "dead_grid_steps": sorted(dead_grid) if dead_grid is not None else None,
        "warnings": len(warned),
        "outputs": columns(rows),
    }


def case_batteries():
    rng = np.random.default_rng(50)
    quarter = power_blocks(rng, 200, -7.0, 7.0).tolist()
    soc_target = np.round(0.5 + 0.4 * np.sin(np.arange(200) / 9.0) + rng.uniform(-0.05, 0.05, 200), 4)
    net_5min = np.round(rng.uniform(-4.0, 4.0, 320) + 2.0 * np.sin(np.arange(320) / 30.0), 3).tolist()
    pv_5min = (-np.round(np.clip(3.0 * np.sin(np.arange(320) / 50.0), 0, None), 3)).tolist()
    limits = {
        "Battery Max Import Limit (kW)": np.repeat(np.round(rng.uniform(0.0, 2.0, 32), 2), 10).tolist(),
        "Battery Max Export Limit (kW)": np.repeat(np.round(rng.uniform(0.0, 1.5, 32), 2), 10).tolist(),
        "Battery Min SOC (-)": np.repeat(np.round(rng.uniform(0.15, 0.4, 32), 2), 10).tolist(),
        "Battery Max SOC (-)": np.repeat(np.round(rng.uniform(0.6, 0.95, 32), 2), 10).tolist(),
    }
    mild = power_blocks(rng, 300, -2.5, 2.5, idle=0.1).tolist()
    minute = power_blocks(rng, 300, -6.0, 6.0).tolist()
    runs = [
        battery_run(
            "scheduled_power", 51, 900, 200,
            "OCHRE's default battery on a power schedule that runs into its power and state of "
            "charge limits, over two midnights.",
            schedule={"Battery Electric Power (kW)": quarter},
        ),
        battery_run(
            "scheduled_soc", 52, 900, 200,
            "A state of charge schedule, with no power schedule.",
            schedule={"Battery SOC (-)": soc_target.tolist()},
            capacity_kwh=13.5,
        ),
        battery_run(
            "self_consumption", 53, 300, 320,
            "Self-consumption of the net power within fixed import and export limits.",
            net_power=net_5min,
            self_consumption_mode=True, import_limit=0.5, export_limit=0.2, capacity=7.0, soc_init=0.3,
        ),
        battery_run(
            "self_consumption_scheduled_limits", 54, 300, 320,
            "Self-consumption with scheduled limits, charging from PV only.",
            schedule=limits, net_power=net_5min, pv_power=pv_5min,
            self_consumption_mode=True, charge_solar_only=True,
        ),
        battery_run(
            "constant_efficiency", 55, 60, 300,
            "Constant charge and discharge efficiencies, with self-discharge.",
            schedule={"Battery Electric Power (kW)": mild},
            efficiency_type="constant", discharge_pct=0.5, efficiency=0.95, efficiency_charge=0.96,
        ),
        battery_run(
            "thermal_model", 56, 900, 200,
            "The thermal model enabled: capacity follows the battery temperature.",
            schedule={"Battery Electric Power (kW)": quarter, "Zone Temperature (C)": [21.0] * 200},
            zone_name="Indoor", **{"Initial Battery Temperature (C)": 27.5},
        ),
        battery_run(
            "external_control", 57, 300, 320,
            "External power and state of charge setpoints, limits and the self-consumption switch.",
            net_power=net_5min,
            control_keys={
                "P Setpoint": (-6.0, 6.0),
                "SOC": (0.1, 1.0),
                "Min SOC": (0.15, 0.4),
                "Max SOC": (0.6, 0.95),
                "Self Consumption Mode": (0.0, 1.0),
                "Max Import Limit": (0.0, 2.0),
                "Max Export Limit": (0.0, 1.5),
            },
        ),
        battery_run(
            "no_degradation_minimum_times", 58, 60, 300,
            "Degradation off, with minimum on and off times.",
            schedule={"Battery Electric Power (kW)": minute},
            enable_degradation=False,
            **{"Battery Minimum On Time": 6, "Battery Minimum Off Time": 4},
        ),
        battery_run(
            "dead_grid", 59, 300, 200,
            "A voltage of zero switches the battery off.",
            net_power=net_5min[:200], self_consumption_mode=True,
            dead_grid=set(range(30, 50)) | {120},
        ),
    ]
    return {
        "meta": meta("batteries", "public", "Batteries; each run names how it was driven."),
        "runs": runs,
    }


def ev_row(eq):
    """One electric vehicle after `update`."""
    return {
        **equipment_row(eq),
        "soc": float(eq.soc),
        "unmet_load": float(eq.unmet_load),
        "parked": bool(eq.in_event),
        "max_power_ctrl": float(eq.max_power_ctrl),
        "sensible_gain": float(eq.sensible_gain),
    }


def ev_run(name, step_s, steps, description, events, control=None, dead_grid=None, **kwargs):
    """Step one OCHRE electric vehicle whose parking events are given.

    `events` lists (arrival, departure, state of charge on arrival) with times
    in seconds from the start of the run. `control` maps a step to a signal.
    """
    time_res = dt.timedelta(seconds=step_s)
    event_schedule = pd.DataFrame(
        {
            "start_time": [START + dt.timedelta(seconds=start) for start, _, _ in events],
            "end_time": [START + dt.timedelta(seconds=end) for _, end, _ in events],
            "start_soc": [float(soc) for _, _, soc in events],
        }
    )
    eq = ElectricVehicle(
        start_time=START,
        time_res=time_res,
        duration=time_res * steps,
        event_schedule=event_schedule,
        verbosity=9,
        save_results=False,
        save_ebm_results=True,
        **kwargs,
    )
    warned = []
    eq.warn = lambda *msg: warned.append(msg)
    signals = [None] * steps
    for step, signal in (control or {}).items():
        signals[step] = signal
    rows = []
    for i in range(steps):
        signal = dict(signals[i]) if signals[i] is not None else None
        if dead_grid is None:
            results = eq.update(control_signal=signal)
        else:
            eq.update_inputs()
            eq.current_schedule["Voltage (-)"] = 0.0 if i in dead_grid else 1.0
            eq.update_model(signal)
            results = eq.update_results()
        rows.append({**ev_row(eq), "ebm": ebm_values(results, eq.end_use)})
    return {
        "name": name,
        "description": description,
        "drive": "public" if dead_grid is None else "injected_voltage",
        "step_s": step_s,
        "arguments": kwargs,
        "capacity": float(eq.capacity),
        "max_power": float(eq.max_power),
        "events": [list(event) for event in events],
        "control": signals,
        "dead_grid_steps": sorted(dead_grid) if dead_grid is not None else None,
        "warnings": len(warned),
        "outputs": columns(rows),
    }


def case_electric_vehicles():
    hour = 3600
    day = 24 * hour
    runs = [
        ev_run(
            "bev_level_2", 900, 288,
            "A battery electric vehicle on a level 2 charger over three days, with arrival and "
            "departure times off the time grid and a last stay that outlasts the run.",
            [
                (17 * hour + 37 * 60, day + 7 * hour + 10 * 60, 0.45),
                (day + 18 * hour + 22 * 60 + 30, 2 * day + 7 * hour, 0.3),
                (2 * day + 12 * hour, 2 * day + 13 * hour, 0.6),
                (2 * day + 19 * hour, 3 * day + 8 * hour, 0.5),
            ],
            vehicle_type="BEV", charging_level="Level 2", capacity=60,
        ),
        ev_run(
            "phev_level_1", 300, 576,
            "A plug-in hybrid given by its range, on a level 1 charger.",
            [(18 * hour, day + 6 * hour + 30 * 60, 0.1), (day + 17 * hour + 10 * 60, 2 * day + 7 * hour, 0.35)],
            vehicle_type="PHEV", charging_level="Level1", range=25,
        ),
        ev_run(
            "external_control", 300, 400,
            "Delays, a maximum power, a power setpoint, a rate of charge, a maximum state of "
            "charge and a load fraction; one stay is delayed past its end and skipped.",
            [(1800, 30000, 0.2), (36000, 60000, 0.5), (70000, 110000, 0.35)],
            control={
                1: {},
                2: {"Delay": 3},
                4: {"Delay": True},
                12: {"Delay": 2},
                15: {"Max Power": 6.0},
                20: {"P Setpoint": 3.3},
                25: {"SOC Rate": 0.05},
                30: {"Load Fraction": 0},
                31: {"Load Fraction": 1},
                40: {"Max SOC": 0.6},
                110: {"Max SOC": 1.0, "Max Power": 11.5},
                118: {"Delay": 500},
                240: {"P Setpoint": -2.0},
                250: {"Max Power": 11.5, "P Setpoint": 20.0},
                260: {"Max Power": 8.0},
            },
            vehicle_type="BEV", charging_level="Level2", range=250, max_power=9.6,
        ),
        ev_run(
            "edge_events", 600, 200,
            "A stay under way when the run starts, stays back to back, a stay of no length and "
            "short stays.",
            [
                (-3600, 6000, 0.3),
                (6000, 12000, 0.9),
                (15000, 15000, 0.5),
                (20000, 26000, 0.05),
                (30000, 31200, 0.1),
                (40000, 70000, 0.02),
            ],
            vehicle_type="BEV", charging_level="Level2", capacity=40,
        ),
        ev_run(
            "dead_grid_minimum_times", 300, 400,
            "A dead grid during charging leaves charge unmet at the next arrival; minimum on "
            "and off times.",
            [(3000, 30000, 0.15), (40000, 60000, 0.1), (70000, 100000, 0.4)],
            dead_grid=set(range(15, 95)) | set(range(140, 143)),
            vehicle_type="BEV", charging_level="Level2", capacity=60,
            **{"EV Minimum On Time": 30, "EV Minimum Off Time": 20},
        ),
        ev_run(
            "no_events", 900, 24,
            "No parking events: the vehicle never charges.",
            [],
            vehicle_type="BEV", charging_level="Level2", capacity=60,
        ),
    ]
    return {
        "meta": meta(
            "electric_vehicles",
            "public",
            "Electric vehicles with their parking events given; each run names how it was driven.",
        ),
        "runs": runs,
    }


def sun(rng, steps, step_s, peak):
    """PV power in kW, negative: a clear-sky arc from 6 to 18 o'clock with passing clouds."""
    hours = (np.arange(steps) * step_s / 3600) % 24
    arc = np.clip(np.sin(np.pi * (hours - 6) / 12), 0, None)
    clouds = 1 - 0.5 * (rng.uniform(size=steps) < 0.2) * rng.uniform(size=steps)
    return (-np.round(peak * arc * clouds, 4)).tolist()


def pv_signals(rng, steps):
    """An external control signal for a PV inverter at about half of the steps."""
    signals = []
    for _ in range(steps):
        if rng.uniform() < 0.5:
            signals.append(None if rng.uniform() < 0.7 else {})
            continue
        signal = {}
        kind = rng.uniform()
        if kind < 0.2:
            signal["P Setpoint"] = float(np.round(rng.uniform(-6.0, 2.0), 3))
        elif kind < 0.4:
            signal["P Curtailment (kW)"] = float(np.round(rng.uniform(-1.0, 4.0), 3))
        elif kind < 0.6:
            signal["P Curtailment (%)"] = float(np.round(rng.uniform(-10.0, 120.0), 2))
        kind = rng.uniform()
        if kind < 0.35:
            signal["Q Setpoint"] = float(np.round(rng.uniform(-5.0, 5.0), 3))
        elif kind < 0.7:
            sign = 1.0 if rng.uniform() < 0.5 else -1.0
            signal["Power Factor"] = float(sign * np.round(rng.uniform(0.6, 1.0), 3))
        if rng.uniform() < 0.1:
            signal["Priority"] = str(rng.choice(["Watt", "Var", "CPF"]))
        signals.append(signal)
    return signals


def pv_run(name, seed, step_s, steps, description, power, controlled=False, dead_grid=None, **kwargs):
    """Step one OCHRE PV system whose power is given in its schedule."""
    rng = np.random.default_rng(seed + 2000)
    time_res = dt.timedelta(seconds=step_s)
    control = pv_signals(rng, steps) if controlled else None
    # The warning about a positive schedule comes while the system is built.
    warned = []
    warn = PV.warn
    PV.warn = lambda self, *msg: warned.append(msg)
    try:
        eq = PV(
            start_time=START,
            time_res=time_res,
            duration=time_res * steps,
            schedule=pd.DataFrame({"PV (kW)": power}, index=pd.date_range(START, periods=steps, freq=time_res)),
            verbosity=9,
            save_results=False,
            # OCHRE asks for these even though only its PVWatts run uses them.
            tilt=30,
            azimuth=0,
            **kwargs,
        )
        built_with_warnings = len(warned)
        rows = []
        for i in range(steps):
            signal = dict(control[i]) if control and control[i] is not None else None
            if dead_grid is None:
                eq.update(control_signal=signal)
            else:
                eq.update_inputs()
                eq.current_schedule["Voltage (-)"] = 0.0 if i in dead_grid else 1.0
                eq.update_model(signal)
                eq.update_results()
            rows.append(
                {
                    **equipment_row(eq),
                    "p_set_point": float(eq.p_set_point),
                    "q_set_point": float(eq.q_set_point),
                }
            )
    finally:
        PV.warn = warn
    return {
        "name": name,
        "description": description,
        "drive": "public" if dead_grid is None else "injected_voltage",
        "step_s": step_s,
        "arguments": kwargs,
        "capacity": float(eq.capacity),
        "inverter_capacity": float(eq.inverter_capacity),
        "power": power,
        "control": control,
        "dead_grid_steps": sorted(dead_grid) if dead_grid is not None else None,
        "warnings_when_built": built_with_warnings,
        "warnings": len(warned),
        "outputs": columns(rows),
    }


def case_pv():
    rng = np.random.default_rng(80)
    steps = 288
    runs = [
        pv_run(
            "inverter_clipping", 81, 300, steps,
            "Generation above the inverter's rating is clipped.",
            sun(rng, steps, 300, 6.5), capacity=6.0, inverter_capacity=5.0,
        ),
        pv_run(
            "capacity_from_schedule", 82, 300, steps,
            "No capacity given: OCHRE takes the largest generation in the schedule.",
            sun(rng, steps, 300, 4.2), controlled=True,
        ),
        pv_run(
            "control_var_priority", 83, 300, steps,
            "Curtailment, reactive power and priority changes; reactive power first by default.",
            sun(rng, steps, 300, 6.0), controlled=True, capacity=6.0, inverter_capacity=4.0,
        ),
        pv_run(
            "control_watt_priority_no_minimum_power_factor", 84, 300, steps,
            "Active power first, with no minimum power factor.",
            sun(rng, steps, 300, 6.0), controlled=True, capacity=6.0, inverter_capacity=4.5,
            inverter_priority="Watt", inverter_min_pf=None,
        ),
        pv_run(
            "control_constant_power_factor_priority", 85, 300, steps,
            "Both reduced by the same ratio, with a minimum power factor of 0.9.",
            sun(rng, steps, 300, 6.0), controlled=True, capacity=6.0, inverter_capacity=4.5,
            inverter_priority="CPF", inverter_min_pf=0.9,
        ),
        pv_run(
            "positive_schedule", 86, 300, steps,
            "A schedule given as positive generation is reversed, with a warning.",
            [-v for v in sun(rng, steps, 300, 5.0)], controlled=True, capacity=5.0,
        ),
        pv_run(
            "dead_grid_minimum_times", 87, 300, steps,
            "A voltage of zero switches the inverter off; minimum on and off times.",
            sun(rng, steps, 300, 5.0), capacity=5.0,
            dead_grid=set(range(120, 150)) | {170},
            **{"PV Minimum On Time": 20, "PV Minimum Off Time": 15},
        ),
    ]
    return {
        "meta": meta("pv", "public", "PV systems with their power given; each run names how it was driven."),
        "runs": runs,
    }


def event_load_run(name, equipment, step_s, steps, description, schedule, control=None, dead_grid=None, **kwargs):
    """Step one OCHRE event-based appliance whose runs come from its schedule."""
    time_res = dt.timedelta(seconds=step_s)
    eq = EventBasedLoad(
        name=equipment,
        start_time=START,
        time_res=time_res,
        duration=time_res * steps,
        schedule=pd.DataFrame(schedule, index=pd.date_range(START, periods=steps, freq=time_res)),
        verbosity=9,
        save_results=False,
        **ZIP.get(equipment, {}),
        **kwargs,
    )
    warned = []
    eq.warn = lambda *msg: warned.append(msg)
    signals = [None] * steps
    for step, signal in (control or {}).items():
        signals[step] = signal
    rows = []
    for i in range(steps):
        signal = dict(signals[i]) if signals[i] is not None else None
        if dead_grid is None:
            eq.update(control_signal=signal)
        else:
            eq.update_inputs()
            eq.current_schedule["Voltage (-)"] = 0.0 if i in dead_grid else 1.0
            eq.update_model(signal)
            eq.update_results()
        rows.append({**equipment_row(eq), "p_setpoint": float(eq.p_setpoint), "in_event": bool(eq.in_event)})
    return {
        "name": name,
        "description": description,
        "drive": "public" if dead_grid is None else "injected_voltage",
        "step_s": step_s,
        "equipment": equipment,
        "zip": ZIP.get(equipment),
        "arguments": kwargs,
        "schedule": schedule,
        "control": signals,
        "dead_grid_steps": sorted(dead_grid) if dead_grid is not None else None,
        "warnings": len(warned),
        "outputs": columns(rows),
    }


def runs_schedule(rng, steps, runs):
    """A power schedule with runs at the given (start, end, low, high), uneven within each."""
    power = np.zeros(steps)
    for start, end, low, high in runs:
        power[start:end] = np.round(rng.uniform(low, high, end - start), 4)
    return power.tolist()


def case_event_loads():
    rng = np.random.default_rng(100)
    dryer_runs = [(40, 100, 2.0, 3.2), (130, 180, 2.0, 3.2), (300, 360, 1.0, 3.0), (420, 470, 2.5, 2.6)]
    gas = np.zeros(300)
    gas[50:95] = 0.2
    gas[200:215] = 0.15
    runs = [
        event_load_run(
            "dishwasher", "Dishwasher", 60, 600,
            "Runs from the schedule, one under way at the start and one cut off by the end of the run.",
            {"Dishwasher (kW)": runs_schedule(rng, 600, [(0, 12, 0.2, 1.8), (90, 170, 0.1, 1.9), (300, 301, 1.2, 1.3), (560, 600, 0.2, 1.8)])},
        ),
        event_load_run(
            "clothes_dryer_delayed", "Clothes Dryer", 60, 600,
            "Delays before and during a run, a delay that runs into the next run, a power "
            "setpoint and a load fraction.",
            {"Clothes Dryer (kW)": runs_schedule(rng, 600, dryer_runs)},
            control={
                5: {},
                10: {"Delay": 20},
                30: {"Delay": True},
                59: {"Delay": 3},
                70: {"Delay": 5},
                80: {"P Setpoint": 1.1},
                90: {"Load Fraction": 0},
                91: {"Load Fraction": 0},
                92: {"Load Fraction": 1},
                150: {"Delay": 60},
                320: {"P Setpoint": 0.0},
                330: {"Load Fraction": 1},
                400: {"Delay": 0},
                410: {"Delay": 100},
            },
        ),
        event_load_run(
            "cooking_range_15min", "Cooking Range", 900, 192,
            "A range, which has no row in the ZIP table, at a fifteen-minute step.",
            {"Cooking Range (kW)": runs_schedule(rng, 192, [(28, 30, 0.8, 2.4), (48, 50, 1.0, 3.0), (72, 75, 0.5, 2.5), (124, 126, 0.8, 2.4), (168, 171, 0.5, 2.5)])},
        ),
        event_load_run(
            "no_runs", "Clothes Washer", 300, 48,
            "A schedule without any run.",
            {"Clothes Washer (kW)": [0.0] * 48},
        ),
        event_load_run(
            "dryer_with_gas", "Clothes Dryer", 60, 300,
            "A gas schedule beside the electric one extends a run; no gas use is reported.",
            {
                "Clothes Dryer (kW)": runs_schedule(rng, 300, [(40, 90, 0.2, 0.4), (200, 210, 0.2, 0.4)]),
                "Clothes Dryer (therms/hour)": gas.tolist(),
            },
        ),
        event_load_run(
            "dead_grid_minimum_times", "Clothes Washer", 60, 400,
            "A dead grid during a run, with minimum on and off times.",
            {"Clothes Washer (kW)": runs_schedule(rng, 400, [(20, 80, 0.1, 0.6), (120, 126, 0.3, 0.5), (130, 190, 0.1, 0.6), (300, 350, 0.1, 0.6)])},
            dead_grid=set(range(40, 55)) | set(range(150, 152)) | {310},
            **{"Other Minimum On Time": 10, "Other Minimum Off Time": 8},
        ),
    ]
    return {
        "meta": meta(
            "event_loads",
            "public",
            "Event-based appliances with their runs read from the schedule; each run names how it was driven.",
        ),
        "runs": runs,
    }


def harness_dwelling(name, steps, step, equipment):
    """A `Dwelling` holding `equipment` and no envelope, built without `Dwelling.__init__`."""
    dwelling = object.__new__(Dwelling)
    Simulator.__init__(
        dwelling,
        start_time=START,
        time_res=step,
        duration=step * steps,
        name=name,
        verbosity=9,
        save_results=False,
    )
    dwelling.voltage = 1
    dwelling.total_p_kw = 0
    dwelling.total_q_kvar = 0
    dwelling.total_gas_therms_per_hour = 0
    dwelling.metrics_verbosity = 0
    dwelling.envelope = NoEnvelope()
    dwelling.zones_for_schedule = []
    dwelling.equipment = {eq.name: eq for eq in equipment}
    dwelling.sub_simulators.extend(equipment)
    dwelling.equipment_by_end_use = {
        end_use: [e for e in equipment if e.end_use == end_use] for end_use in ALL_END_USES
    }
    return dwelling


def case_dwelling_harness_water_heater():
    steps = 240
    name = "harness"
    rng = np.random.default_rng(41)
    schedule = water_schedule(rng, steps, 60, 12.0, 8.0)
    for column in ["MELs (kW)", "Indoor Lighting (kW)"]:
        values = np.round(rng.uniform(0.0, 0.6, steps), 4)
        values[rng.uniform(size=steps) < 0.15] = 0.0
        schedule[column] = values.tolist()
    # Nothing draws scheduled power here, so only the heater decides whether a dead grid sheds load.
    for column in ["MELs (kW)", "Indoor Lighting (kW)"]:
        for i in range(176, 186):
            schedule[column][i] = 0.0

    voltage = np.round(rng.uniform(0.92, 1.08, steps), 4)
    voltage[::5] = 1.0
    voltage[50:63] = 0.0
    voltage[178:184] = 0.0
    voltage = [None if rng.uniform() < 0.1 else float(v) for v in voltage]
    indoor = np.round(20.0 + 1.5 * np.sin(np.arange(steps) / 40.0), 3).tolist()

    heater_signals = control_series(rng, steps, {"Setpoint": (46.0, 56.0), "Deadband": (3.0, 8.0)})
    other_signals = control_series(rng, steps, {"Load Fraction": (0.0, 1.2)})
    control = []
    for i, (heater, other) in enumerate(zip(heater_signals, other_signals)):
        signal = {}
        if heater is not None:
            # By end use on even steps, by device name on odd ones.
            signal["Water Heating" if i % 2 == 0 else WATER_HEATER] = heater
        if other and rng.uniform() < 0.5:
            signal["Other"] = other
        if rng.uniform() < 0.05:
            signal["Water Heating"] = {"Load Fraction": 0.0}
        control.append(signal if signal or rng.uniform() < 0.5 else None)

    index = pd.date_range(START, periods=steps, freq=STEP)
    common = dict(
        main_sim_name=name,
        start_time=START,
        time_res=STEP,
        duration=STEP * steps,
        schedule=pd.DataFrame(schedule, index=index),
        verbosity=9,
        save_results=False,
    )
    properties = {
        "Tank Volume (L)": 189.27,
        "Tank Height (m)": 1.22,
        "UA (W/K)": 2.1,
        "Setpoint Temperature (C)": 51.67,
    }
    equipment = [
        ScheduledLoad(name="MELs", **common, **ZIP["MELs"]),
        ElectricResistanceWaterHeater(**common, **ZIP[WATER_HEATER], **properties),
        LightingLoad(name="Indoor Lighting", **common),
    ]
    dwelling = harness_dwelling(name, steps, STEP, equipment)
    heater = equipment[1]
    warned = []
    heater.warn = lambda *msg: warned.append(msg)
    heater.model.warn = lambda *msg: warned.append(msg)

    rows, heater_rows = [], []
    loads = {eq.name: [] for eq in (equipment[0], equipment[2])}
    for i in range(steps):
        inputs = {"Indoor Temperature (C)": indoor[i]}
        if voltage[i] is not None:
            inputs["Voltage (-)"] = voltage[i]
        signal = None if control[i] is None else {k: dict(v) for k, v in control[i].items()}
        results = dwelling.update(control_signal=signal, schedule_inputs=inputs)
        rows.append({k: plain(v) for k, v in results.items() if k != "Time"})
        heater_rows.append(water_heater_row(heater))
        for eq_name in loads:
            loads[eq_name].append(equipment_row(dwelling.equipment[eq_name]))

    return {
        "meta": meta(
            "dwelling_harness_water_heater",
            "dwelling_harness",
            "OCHRE's Dwelling update methods over a water heater and two scheduled loads, "
            "with an indoor temperature, a dead grid and control by end use and by device.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment_order": [eq.name for eq in equipment],
        "water_heater_properties": properties,
        "schedule": schedule,
        "voltage": voltage,
        "indoor_temperature": indoor,
        "control": control,
        "warnings": len(warned),
        "outputs": {
            "dwelling": columns(rows),
            "water_heater": columns(heater_rows),
            "loads": {eq_name: columns(r) for eq_name, r in loads.items()},
        },
    }


def case_dwelling_harness_battery():
    steps = 288
    step = dt.timedelta(minutes=5)
    name = "harness"
    rng = np.random.default_rng(61)
    schedule = water_schedule(rng, steps, 300, 9.0, 6.0)
    for column, high in [("MELs (kW)", 1.5), ("Indoor Lighting (kW)", 0.5)]:
        values = np.round(rng.uniform(0.0, high, steps), 4)
        values[rng.uniform(size=steps) < 0.15] = 0.0
        schedule[column] = values.tolist()

    # Three outages. The battery carries the house through some steps and not others.
    voltage = [1.0] * steps
    for i in list(range(8, 14)) + list(range(20, 100)) + list(range(150, 170)):
        voltage[i] = 0.0
    voltage = [None if v and rng.uniform() < 0.1 else v for v in voltage]
    indoor = np.round(20.0 + 1.5 * np.sin(np.arange(steps) / 40.0), 3).tolist()

    # A minimum state of charge or an import limit given once stays in force and
    # would keep the battery from carrying the house, so neither is given here.
    battery_signals = control_series(
        rng, steps, {"P Setpoint": (-3.0, 3.0), "Max Export Limit": (0.0, 1.0)}
    )
    control = []
    for i, signal in enumerate(battery_signals):
        # Leave the battery to itself during the outages and most of the time.
        if signal and voltage[i] != 0.0 and rng.uniform() < 0.3:
            control.append({"Battery": signal})
        else:
            control.append(None if rng.uniform() < 0.5 else {})

    index = pd.date_range(START, periods=steps, freq=step)
    common = dict(
        main_sim_name=name,
        start_time=START,
        time_res=step,
        duration=step * steps,
        schedule=pd.DataFrame(schedule, index=index),
        verbosity=9,
        save_results=False,
    )
    properties = {
        "Tank Volume (L)": 189.27,
        "Tank Height (m)": 1.22,
        "UA (W/K)": 2.1,
        "Setpoint Temperature (C)": 51.67,
        # Small elements, so the battery's 5 kW can carry the whole house.
        "Capacity (W)": 2000.0,
    }
    battery_arguments = {"self_consumption_mode": True, "capacity_kwh": 13.5, "soc_init": 0.6}
    equipment = [
        ScheduledLoad(name="MELs", **common, **ZIP["MELs"]),
        ElectricResistanceWaterHeater(
            **common, save_ebm_results=True, **ZIP[WATER_HEATER], **properties
        ),
        LightingLoad(name="Indoor Lighting", **common),
        # A dwelling moves its battery to the end of the update order.
        Battery(**common, save_ebm_results=True, **battery_arguments),
    ]
    dwelling = harness_dwelling(name, steps, step, equipment)
    battery = equipment[3]
    warned = []
    for eq in (equipment[1], equipment[1].model, battery):
        eq.warn = lambda *msg: warned.append(msg)

    rows, battery_rows, ebm_rows = [], [], []
    for i in range(steps):
        inputs = {"Indoor Temperature (C)": indoor[i]}
        if voltage[i] is not None:
            inputs["Voltage (-)"] = voltage[i]
        signal = None if control[i] is None else {k: dict(v) for k, v in control[i].items()}
        results = dwelling.update(control_signal=signal, schedule_inputs=inputs)
        rows.append({k: plain(v) for k, v in results.items() if k != "Time"})
        battery_rows.append(battery_row(battery))
        ebm_rows.append(
            {"water_heater": ebm_values(results, "Water Heating"), "battery": ebm_values(results, "Battery")}
        )

    return {
        "meta": meta(
            "dwelling_harness_battery",
            "dwelling_harness",
            "OCHRE's Dwelling update methods over two scheduled loads, a water heater and a battery "
            "in self-consumption, through one outage the battery carries and one that outlasts it.",
        ),
        "time": {"step_s": 300, "steps": steps},
        "equipment_order": [eq.name for eq in equipment],
        "water_heater_properties": properties,
        "battery_arguments": battery_arguments,
        "schedule": schedule,
        "voltage": voltage,
        "indoor_temperature": indoor,
        "control": control,
        "warnings": len(warned),
        "outputs": {
            "dwelling": columns(rows),
            "battery": columns(battery_rows),
            "ebm": columns(ebm_rows),
        },
    }


def case_dwelling_harness_generator():
    steps = 240
    name = "harness"
    rng = np.random.default_rng(67)
    schedule = {}
    for column, high in [("MELs (kW)", 1.5), ("Indoor Lighting (kW)", 0.5)]:
        values = np.repeat(np.round(rng.uniform(0.0, high, steps // 4 + 1), 4), 4)[:steps]
        values[rng.uniform(size=steps) < 0.1] = 0.0
        schedule[column] = values.tolist()

    # Two outages. The generator carries the house where the load is within
    # its capacity and its ramp rate.
    voltage = [1.0] * steps
    for i in list(range(30, 90)) + list(range(150, 200)):
        voltage[i] = 0.0
    voltage = [None if v and rng.uniform() < 0.1 else v for v in voltage]
    signals = control_series(rng, steps, {"P Setpoint": (-2.0, 0.5), "Max Export Limit": (0.0, 0.5)})
    control = []
    for i, signal in enumerate(signals):
        # Leave the generator to itself during the outages and most of the time.
        if signal and voltage[i] != 0.0 and rng.uniform() < 0.3:
            control.append({"Gas Generator": signal})
        else:
            control.append(None if rng.uniform() < 0.5 else {})

    index = pd.date_range(START, periods=steps, freq=STEP)
    common = dict(
        main_sim_name=name,
        start_time=START,
        time_res=STEP,
        duration=STEP * steps,
        schedule=pd.DataFrame(schedule, index=index),
        verbosity=9,
        save_results=False,
    )
    equipment = [
        ScheduledLoad(name="MELs", **common, **ZIP["MELs"]),
        LightingLoad(name="Indoor Lighting", **common),
        # A dwelling moves its generator to the end of the update order.
        GasGenerator(**common, self_consumption_mode=True, capacity=1.6, efficiency=0.3, ramp_rate=0.8),
    ]
    dwelling = harness_dwelling(name, steps, STEP, equipment)
    generator = equipment[2]
    description = generator_description(generator)
    rows, generator_rows = [], []
    for i in range(steps):
        inputs = {} if voltage[i] is None else {"Voltage (-)": voltage[i]}
        signal = None if control[i] is None else {k: dict(v) for k, v in control[i].items()}
        results = dwelling.update(control_signal=signal, schedule_inputs=inputs)
        rows.append({k: plain(v) for k, v in results.items() if k != "Time"})
        generator_rows.append(generator_row(generator))
    return {
        "meta": meta(
            "dwelling_harness_generator",
            "dwelling_harness",
            "OCHRE's Dwelling update methods over two scheduled loads and a gas generator in "
            "self-consumption, through two outages in which it carries the house at some steps and "
            "not at others.",
        ),
        "time": {"step_s": 60, "steps": steps},
        "equipment_order": [eq.name for eq in equipment],
        "generator": description,
        "schedule": schedule,
        "voltage": voltage,
        "control": control,
        "outputs": {"dwelling": columns(rows), "generator": columns(generator_rows)},
    }


def case_dwelling_harness_pv_battery():
    steps = 288
    step = dt.timedelta(minutes=5)
    name = "harness"
    rng = np.random.default_rng(91)
    schedule = {"PV (kW)": sun(rng, steps, 300, 5.5)}
    for column, high in [("MELs (kW)", 2.5), ("Indoor Lighting (kW)", 0.6)]:
        values = np.round(rng.uniform(0.0, high, steps), 4)
        values[rng.uniform(size=steps) < 0.15] = 0.0
        schedule[column] = values.tolist()

    # An outage at night, one around noon and one in the evening.
    voltage = [1.0] * steps
    for i in list(range(20, 30)) + list(range(140, 160)) + list(range(230, 250)):
        voltage[i] = 0.0
    voltage = [None if v and rng.uniform() < 0.1 else v for v in voltage]

    pv_control = pv_signals(rng, steps)
    control = []
    for i, signal in enumerate(pv_control):
        if signal and voltage[i] != 0.0 and rng.uniform() < 0.4:
            # By end use on even steps, by device name on odd ones.
            control.append({"PV": signal})
        elif rng.uniform() < 0.05:
            control.append({"Battery": {"Max Export Limit": float(np.round(rng.uniform(0.0, 3.0), 2))}})
        else:
            control.append(None if rng.uniform() < 0.5 else {})

    index = pd.date_range(START, periods=steps, freq=step)
    common = dict(
        main_sim_name=name,
        start_time=START,
        time_res=step,
        duration=step * steps,
        schedule=pd.DataFrame(schedule, index=index),
        verbosity=9,
        save_results=False,
    )
    pv_arguments = {"capacity": 5.5, "inverter_capacity": 5.0}
    battery_arguments = {
        "self_consumption_mode": True,
        "charge_solar_only": True,
        "capacity_kwh": 8.0,
        "soc_init": 0.4,
        "export_limit": 1.0,
    }
    equipment = [
        ScheduledLoad(name="MELs", **common, **ZIP["MELs"]),
        PV(**common, tilt=30, azimuth=0, **pv_arguments),
        LightingLoad(name="Indoor Lighting", **common),
        Battery(**common, save_ebm_results=True, **battery_arguments),
    ]
    dwelling = harness_dwelling(name, steps, step, equipment)
    pv, battery = equipment[1], equipment[3]
    warned = []
    for eq in (pv, battery):
        eq.warn = lambda *msg: warned.append(msg)

    rows, battery_rows, pv_rows = [], [], []
    for i in range(steps):
        inputs = {} if voltage[i] is None else {"Voltage (-)": voltage[i]}
        signal = None if control[i] is None else {k: dict(v) for k, v in control[i].items()}
        results = dwelling.update(control_signal=signal, schedule_inputs=inputs)
        rows.append({k: plain(v) for k, v in results.items() if k != "Time"})
        battery_rows.append({**battery_row(battery), "ebm": ebm_values(results, "Battery")})
        pv_rows.append(
            {**equipment_row(pv), "p_set_point": float(pv.p_set_point), "q_set_point": float(pv.q_set_point)}
        )

    return {
        "meta": meta(
            "dwelling_harness_pv_battery",
            "dwelling_harness",
            "OCHRE's Dwelling update methods over two scheduled loads, a PV system under control and "
            "a battery in self-consumption that charges from PV only, through three outages.",
        ),
        "time": {"step_s": 300, "steps": steps},
        "equipment_order": [eq.name for eq in equipment],
        "pv_arguments": pv_arguments,
        "battery_arguments": battery_arguments,
        "schedule": schedule,
        "voltage": voltage,
        "control": control,
        "warnings": len(warned),
        "outputs": {
            "dwelling": columns(rows),
            "battery": columns(battery_rows),
            "pv": columns(pv_rows),
        },
    }


def wet_bulb(depression, saturated=(), cold=()):
    """Add a wet bulb temperature `depression` K under the zone temperature.

    In the steps `saturated` the two are equal; in the steps `cold` the zone
    is too cold for a heat pump water heater's heat pump.
    """

    def change(schedule):
        zone = np.array(schedule["Zone Temperature (C)"])
        for i in cold:
            zone[i] = 4.0 + 0.01 * (i % 7)
        wet = zone - depression - 0.5 * np.sin(np.arange(len(zone)) / 11.0)
        for i in saturated:
            wet[i] = zone[i]
        schedule["Zone Temperature (C)"] = np.round(zone, 3).tolist()
        schedule["Zone Wet Bulb Temperature (C)"] = np.round(wet, 3).tolist()

    return change


def case_heat_pump_water_heaters():
    base = {
        "Tank Volume (L)": 189.27,
        "Tank Height (m)": 1.22,
        "UA (W/K)": 2.1,
        "Setpoint Temperature (C)": 51.67,
        "HPWH COP (-)": 3.3,
    }
    hp = dict(cls=HeatPumpWaterHeater)
    runs = [
        water_heater_run(
            "twelve_nodes_thermostat", 111, 60, 200, base, 12.0, 8.0,
            "OCHRE's default heat pump water heater: twelve nodes, thermostat control.",
            surroundings=wet_bulb(6.0, saturated=range(100, 130)), **hp,
        ),
        water_heater_run(
            "two_nodes_thermostat", 112, 60, 300, {**base, "water_nodes": 2}, 14.0, 9.0,
            "Two nodes, with draws large enough to bring on the elements.",
            surroundings=wet_bulb(5.0), **hp,
        ),
        water_heater_run(
            "twelve_nodes_ideal_10min", 113, 600, 100, base, 9.0, 6.0,
            "Ideal capacity: shares of the step for the heat pump and the upper element.",
            surroundings=wet_bulb(6.0), **hp,
        ),
        water_heater_run(
            "heat_pump_only_ideal_5min", 114, 300, 120,
            {**base, "hp_only_mode": True, "HPWH Capacity (W)": 1400.0, "HPWH Interaction Factor (-)": 0.5},
            9.0, 6.0,
            "The elements never run; capacity and interaction factor given.",
            surroundings=wet_bulb(7.0, saturated=range(50, 60)), **hp,
        ),
        water_heater_run(
            "one_node_ideal_15min", 115, 900, 120, {**base, "water_nodes": 1}, 4.0, 2.5,
            "One node at ideal capacity.",
            surroundings=wet_bulb(6.0), **hp,
        ),
        water_heater_run(
            "cold_surroundings_thermostat", 116, 60, 220,
            {**base, "HPWH Minimum On Time (min)": 5, "HPWH Minimum Off Time (min)": 2},
            12.0, 8.0,
            "Surroundings too cold for the heat pump: the elements take over; minimum times.",
            surroundings=wet_bulb(3.0, cold=range(60, 160)), **hp,
        ),
        water_heater_run(
            "cold_surroundings_ideal", 117, 300, 120, base, 9.0, 6.0,
            "The same at ideal capacity.",
            surroundings=wet_bulb(3.0, cold=range(40, 80)), **hp,
        ),
        water_heater_run(
            "external_control", 118, 60, 200,
            {**base, "HPWH COP (-)": 1.8, "HPWH Power (W)": 700.0, "HPWH SHR (-)": 0.8},
            12.0, 8.0,
            "A low nominal COP, with external setpoint, deadband, maximum power and load fraction.",
            control_keys={
                "Setpoint": (46.0, 57.0),
                "Deadband": (3.0, 9.0),
                "Max Power": (2.0, 6.0),
                "Load Fraction": (0.0, 1.0),
            },
            surroundings=wet_bulb(6.0), **hp,
        ),
        water_heater_run(
            "dead_grid", 119, 60, 180, base, 12.0, 8.0,
            "A voltage of zero switches the heater off.",
            dead_grid=set(range(40, 75)) | set(range(140, 143)) | {170},
            surroundings=wet_bulb(6.0), **hp,
        ),
        water_heater_run(
            "ideal_dead_grid", 120, 300, 90, base, 9.0, 6.0,
            "A voltage of zero at ideal capacity.",
            dead_grid=set(range(30, 42)) | {70},
            surroundings=wet_bulb(6.0), **hp,
        ),
    ]
    return {
        "meta": meta(
            "heat_pump_water_heaters",
            "public",
            "Heat pump water heaters; each run names how it was driven.",
        ),
        "runs": runs,
    }


def case_humidity():
    rng = np.random.default_rng(130)
    # The psychrometric functions OCHRE calls, over the conditions a dwelling meets.
    points = []
    for t in [-20.0, -5.0, 0.0, 0.01, 0.02, 5.0, 12.5, 20.0, 26.0, 35.0, 45.0]:
        for rh in [0.0, 0.05, 0.3, 0.6, 0.9, 1.0]:
            for pressure in [101325.0, 83000.0]:
                w = psychrolib.GetHumRatioFromRelHum(t, rh, pressure)
                points.append(
                    {
                        "t": t,
                        "rh": rh,
                        "pressure": pressure,
                        "sat_vap_pres": float(psychrolib.GetSatVapPres(t)),
                        "hum_ratio": float(w),
                        "rel_hum": float(psychrolib.GetRelHumFromHumRatio(t, w, pressure)),
                        "density": float(psychrolib.GetMoistAirDensity(t, w, pressure)),
                        "wet_bulb": float(psychrolib.GetTWetBulbFromHumRatio(t, w, pressure)),
                    }
                )

    def model_run(name, step_s, steps, volume, w0, pressure_kpa, t_zone, gain_scale):
        model = HumidityModel(
            dt.timedelta(seconds=step_s),
            {"Ambient Pressure (kPa)": pressure_kpa, "Ambient Humidity Ratio (-)": w0},
            volume,
            t_zone=t_zone,
        )
        initial = [float(model.w), float(model.rh), float(model.density), float(model.wet_bulb)]
        gains = np.round(gain_scale * np.sin(np.arange(steps) / 9.0) + rng.uniform(-300, 300, steps), 2)
        temps = np.round(t_zone + 3.0 * np.sin(np.arange(steps) / 17.0) + rng.uniform(-0.5, 0.5, steps), 3)
        rows = []
        for gain, temp in zip(gains, temps):
            model.latent_gains = float(gain)
            model.update_humidity(float(temp))
            rows.append(
                {"w": float(model.w), "rh": float(model.rh), "density": float(model.density), "wet_bulb": float(model.wet_bulb)}
            )
        return {
            "name": name,
            "step_s": step_s,
            "volume": volume,
            "humidity_ratio": w0,
            "pressure_kpa": pressure_kpa,
            "t_zone": t_zone,
            "max_latent_flow": float(model.max_latent_flow),
            "initial": initial,
            "latent_gains": gains.tolist(),
            "t_indoor": temps.tolist(),
            "outputs": columns(rows),
        }

    return {
        "meta": meta(
            "humidity",
            "public",
            "The psychrometric functions OCHRE calls, and its zone humidity model under latent gains.",
        ),
        "points": points,
        "models": [
            model_run("living_space", 60, 300, 400.0, 0.008, 101.325, 21.0, 800.0),
            # Gains strong enough to saturate the air and to dry it out completely.
            model_run("saturating_and_drying", 600, 300, 150.0, 0.006, 95.0, 18.0, 12000.0),
            model_run("cold_garage", 900, 200, 80.0, 0.002, 101.325, 2.0, 1500.0),
        ],
    }


SAMPLE_BUILDINGS = [
    # (name, HPXML file, schedule file) among OCHRE's own sample inputs.
    ("resstock_bldg0112631_up11", "bldg0112631-up11.xml", "bldg0112631_schedule.csv"),
    ("beopt_example", "BEopt_example.xml", "BEopt_example_schedule.csv"),
]
SAMPLE_WEATHER = "USA_CO_Denver.Intl.AP.725650_TMY3.epw"
# The boundary properties this comparison passes on, by OCHRE's names.
BOUNDARY_KEYS = [
    "Boundary Label",
    "Area (m^2)",
    "Exterior Zone Label",
    "Interior Zone Label",
    "Resistances",
    "Capacitances",
    "U Factor (W/m^2-K)",
    "SHGC (-)",
    "Shading Fraction (-)",
    "Exterior Emissivity (-)",
    "Interior Emissivity (-)",
    "Exterior Solar Absorptivity (-)",
    "Interior Solar Absorptivity (-)",
    "Exterior Film Resistance (m^2-K/W)",
    "Interior Film Resistance (m^2-K/W)",
    "Tilt (deg)",
    "Azimuth (deg)",
    "Radiant Barrier",
]


def sample_building(hpxml, schedule_file, time_res, duration, start=START):
    """OCHRE's properties, schedule and location for one of its sample buildings."""
    folder = os.path.join(default_input_path, "Input Files")
    house_args = dict(
        start_time=start,
        time_res=time_res,
        duration=duration,
        hpxml_file=os.path.join(folder, hpxml),
        hpxml_schedule_file=os.path.join(folder, schedule_file),
        weather_file=os.path.join(default_input_path, "Weather", SAMPLE_WEATHER),
    )
    with contextlib.redirect_stdout(io.StringIO()):
        properties, station = load_hpxml(**house_args)
        schedule, location = load_schedule(properties, weather_station=station, **house_args)
    return properties, schedule, location


def surface_values(surface):
    return {
        "zone_label": surface.zone_label,
        "is_exterior": bool(surface.is_exterior),
        "node": surface.node,
        "area": float(surface.area),
        "emissivity": float(surface.emissivity),
        "absorptivity": float(surface.absorptivity),
        "transmittance": None if surface.transmittance is None else float(surface.transmittance),
        "res_film": float(surface.res_film),
        "e_factor": None if surface.e_factor is None else float(surface.e_factor),
        "radiation_frac": float(surface.radiation_frac),
        "res_total": float(surface.res_total),
        "radiation_res": float(surface.radiation_res),
        "tilt": None if surface.tilt is None else float(surface.tilt),
        "azimuths": None if surface.azimuths is None else [float(a) for a in surface.azimuths],
        "sky_view_factor": float(surface.sky_view_factor),
        "iterations": int(surface.iterations),
    }


def boundary_values(boundary, same_zones):
    return {
        "area": float(boundary.area),
        "nodes": list(boundary.all_nodes),
        "capacitors": [[node, float(c)] for node, c in boundary.capacitors.items()],
        "resistors": [[a, b, float(r)] for (a, b), r in boundary.resistors.items()],
        "ext_surface": surface_values(boundary.ext_surface),
        "int_surface": None if same_zones else surface_values(boundary.int_surface),
    }


def case_envelope_boundaries():
    buildings = []
    for name, hpxml, schedule_file in SAMPLE_BUILDINGS:
        for minutes in (1, 15):
            time_res = dt.timedelta(minutes=minutes)
            properties, _, location = sample_building(hpxml, schedule_file, time_res, dt.timedelta(days=1))
            with contextlib.redirect_stdout(io.StringIO()):
                resolved = envelope_utils.get_boundary_rc_values(
                    copy.deepcopy(properties["boundaries"]), time_res=time_res
                )
            boundaries = []
            for bd_name, bd in resolved.items():
                same_zones = bd["Exterior Zone Label"] == bd["Interior Zone Label"]
                # Boundary drops layers without capacitance from the list it is
                # given, so each one is built from a copy of its own.
                build = lambda linear: boundary_values(
                    Boundary(bd_name, location, linearize_ext_radiation=linear, **copy.deepcopy(bd)),
                    same_zones,
                )
                boundaries.append(
                    {
                        "name": bd_name,
                        "properties": copy.deepcopy({key: bd[key] for key in BOUNDARY_KEYS if key in bd}),
                        "full": build(False),
                        "linear_exterior_radiation": build(True),
                    }
                )
            buildings.append(
                {
                    "name": f"{name}_{minutes}min",
                    "step_s": minutes * 60,
                    "location": {
                        key: float(location[key])
                        for key in [
                            "Average Wind Speed (m/s)",
                            "Average Ambient Temperature (C)",
                            "Average Ground Temperature (C)",
                        ]
                    },
                    "boundaries": boundaries,
                }
            )
    return {
        "meta": meta(
            "envelope_boundaries",
            "public",
            "The boundaries of OCHRE's sample buildings as RC chains with their surfaces, built by "
            "Boundary from the properties get_boundary_rc_values resolves.",
        ),
        "buildings": buildings,
    }


ZONE_KEYS = [
    "Volume (m^3)",
    "Thermal Mass Multiplier",
    "Infiltration Method",
    "inf_n_i",
    "inf_sft",
    "inf_c",
    "inf_Cs",
    "inf_Cw",
    "ELA (cm^2)",
    "ELA stack coefficient (L/s/cm^4/K)",
    "ELA wind coefficient (L/s/cm^4/(m/s))",
    "Air Changes (1/hour)",
    "Balanced Ventilation",
    "Sensible Recovery Efficiency (-)",
    "Latent Recovery Efficiency (-)",
]
OCCUPANCY_KEYS = [
    "Gain per Occupant (W)",
    "Convective Gain Fraction (-)",
    "Radiative Gain Fraction (-)",
    "Latent Gain Fraction (-)",
]
LOCATION_KEYS = [
    "Average Wind Speed (m/s)",
    "Average Ambient Temperature (C)",
    "Average Ground Temperature (C)",
]


def envelope_setup(building, start, minutes, steps, indoor, external="full", internal="full", component_loads=False):
    """OCHRE's `Envelope` for one sample building and what it was built from.

    The indoor temperature at the start is given, so OCHRE draws no random one.
    """
    _, hpxml, schedule_file = building
    time_res = dt.timedelta(minutes=minutes)
    duration = time_res * steps
    properties, schedule, location = sample_building(hpxml, schedule_file, time_res, duration, start)
    sim_args = dict(
        start_time=start,
        time_res=time_res,
        duration=duration,
        schedule=schedule,
        initial_schedule=schedule.loc[start].to_dict(),
        save_results=False,
    )
    with contextlib.redirect_stdout(io.StringIO()):
        resolved = envelope_utils.get_boundary_rc_values(
            copy.deepcopy(properties["boundaries"]), time_res=time_res
        )
        env = Envelope(
            **copy.deepcopy(properties),
            **sim_args,
            location=location,
            initial_temp_setpoint=indoor,
            external_radiation_method=external,
            internal_radiation_method=internal,
            verbosity=7 if component_loads else 3,
        )
    description = {
        "step_s": minutes * 60,
        "steps": steps,
        "initial_indoor_temperature_c": float(indoor),
        "external_radiation": external,
        "internal_radiation": internal,
        "component_loads": component_loads,
        "location": {key: float(location[key]) for key in LOCATION_KEYS},
        "occupancy": {key: properties["occupancy"][key] for key in OCCUPANCY_KEYS if key in properties["occupancy"]},
        "zones": {
            zone_name: {key: zone[key] for key in ZONE_KEYS if key in zone}
            for zone_name, zone in properties["zones"].items()
        },
        "boundaries": [
            {"name": bd_name, "properties": {key: bd[key] for key in BOUNDARY_KEYS if key in bd}}
            for bd_name, bd in resolved.items()
        ],
        "schedule": {
            column: [float(x) for x in env.schedule[column].iloc[:steps]] for column in env.schedule.columns
        },
        "zone_names": [zone.name for zone in env.zones.values()],
        "state_names": list(env.state_names),
        "input_names": list(env.input_names),
    }
    return env, description, properties, location, sim_args


def envelope_run(
    name, building, start, minutes, steps, indoor, description,
    external="full", internal="full", component_loads=False, full_every=10,
):
    """Step OCHRE's `Envelope` for one sample building, without equipment.

    Zone values are recorded at every step; all states, inputs and surface
    values at the first steps and every `full_every`-th after.
    """
    env, setup, _, _, _ = envelope_setup(building, start, minutes, steps, indoor, external, internal, component_loads)
    zones = list(env.zones.values())
    surfaces = []
    for bd in env.boundaries:
        surfaces.append(bd.ext_surface)
        if bd.ext_zone_label != bd.int_zone_label:
            surfaces.append(bd.int_surface)
    number = lambda value: None if value is None else float(value)
    every = {
        key: []
        for key in [
            "zone_temperature", "net_sensible_gain", "inf_flow", "inf_heat", "humidity_ratio",
            "relative_humidity", "forced_vent_flow", "forced_vent_heat", "nat_vent_flow", "nat_vent_heat",
        ]
    }
    full = {key: [] for key in ["states", "inputs", "surface_temperature", "surface_lwr_gain", "radiation_to_zone"]}
    full_steps = []
    initial_states = [float(x) for x in env.states]
    indoor_zone = env.indoor_zone
    with contextlib.redirect_stdout(io.StringIO()):
        for i in range(steps):
            env.update()
            every["zone_temperature"].append([float(z.temperature) for z in zones])
            every["net_sensible_gain"].append([float(env.inputs[z.h_idx]) for z in zones])
            every["inf_flow"].append([float(z.inf_flow) for z in zones])
            every["inf_heat"].append([float(z.inf_heat) for z in zones])
            every["humidity_ratio"].append(float(indoor_zone.humidity.w))
            every["relative_humidity"].append(float(indoor_zone.humidity.rh))
            every["forced_vent_flow"].append(float(indoor_zone.forced_vent_flow))
            every["forced_vent_heat"].append(float(indoor_zone.forced_vent_heat))
            every["nat_vent_flow"].append(float(indoor_zone.nat_vent_flow))
            every["nat_vent_heat"].append(float(indoor_zone.nat_vent_heat))
            if i < 3 or i % full_every == 0 or i == steps - 1:
                full_steps.append(i)
                full["states"].append([float(x) for x in env.states])
                full["inputs"].append([float(x) for x in env.inputs])
                full["surface_temperature"].append([number(s.temperature) for s in surfaces])
                full["surface_lwr_gain"].append([float(s.lwr_gain) for s in surfaces])
                full["radiation_to_zone"].append([float(s.radiation_to_zone) for s in surfaces])
    return {
        "name": name,
        "description": description,
        **setup,
        "initial_states": initial_states,
        "every": every,
        "full_steps": full_steps,
        "full": full,
    }


def case_envelope():
    resstock, beopt = SAMPLE_BUILDINGS
    day = lambda month, day, hour=0: dt.datetime(2018, month, day, hour)
    return {
        "meta": meta(
            "envelope",
            "public",
            "OCHRE's Envelope for its sample buildings in Denver weather, free-floating: no equipment "
            "and no HVAC. Each step is one Envelope.update(). The indoor temperature at the start is "
            "given as initial_temp_setpoint, so nothing is drawn at random.",
        ),
        "runs": [
            envelope_run(
                "resstock_winter_1min", resstock, day(1, 1, 6), 1, 300, 20.0,
                "A winter morning from before sunrise at one minute: four zones, three infiltration methods.",
                full_every=20,
            ),
            envelope_run(
                "resstock_summer_15min_component_loads", resstock, day(7, 10), 15, 288, 25.0,
                "Three summer days with windows opening, and the energy through each surface of the "
                "living space kept as a state (verbosity 7).",
                component_loads=True, full_every=12,
            ),
            envelope_run(
                "beopt_winter_15min_linear_exterior", beopt, day(1, 1), 15, 192, 20.0,
                "Two winter days with unbalanced ventilation, exterior radiation as a resistance and "
                "no interior radiation.",
                external="linear", internal="none", full_every=12,
            ),
            envelope_run(
                "beopt_summer_10min", beopt, day(7, 10), 10, 288, 25.0,
                "Two summer days at ten minutes with unbalanced ventilation and open windows.",
                full_every=12,
            ),
            envelope_run(
                "resstock_spring_60min_no_exterior_radiation", resstock, day(4, 1), 60, 96, 21.0,
                "Four spring days at one hour, where the infiltration limit binds, without exterior "
                "long-wave radiation.",
                external="none", full_every=8,
            ),
        ],
    }


def case_coil():
    """OCHRE's cooling coil functions and the PsychroLib functions they add."""

    def attempt(function, *args):
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                return float(function(*args))
        except (ValueError, ZeroDivisionError):
            return None

    air_states = []
    for t in (-5.0, 4.0, 12.5, 21.0, 26.67, 35.0):
        for w in (0.0, 0.0008, 0.004, 0.009, 0.0135, 0.02):
            for pressure in (83000.0, 101325.0):
                enthalpy = psychrolib.GetMoistAirEnthalpy(t, w)
                air_states.append(
                    {
                        "t": t,
                        "w": w,
                        "pressure": pressure,
                        "enthalpy": float(enthalpy),
                        "dew_point": attempt(psychrolib.GetTDewPointFromHumRatio, t, w, pressure),
                        "w_from_enthalpy": float(psychrolib.GetHumRatioFromEnthalpyAndTDryBulb(enthalpy, t)),
                        "t_from_enthalpy": float(psychrolib.GetTDryBulbFromEnthalpyAndHumRatio(enthalpy, w)),
                        "w_from_wet_bulb": [
                            attempt(psychrolib.GetHumRatioFromTWetBulb, t, t - below, pressure)
                            for below in (0.0, 2.5, 7.0, -1.0)
                        ],
                    }
                )

    # Rated conditions of a cooling coil, as HVAC takes them.
    rated_db = convert(80, "degF", "degC")
    rated_wb = convert(67, "degF", "degC")
    rated_w = psychrolib.GetHumRatioFromTWetBulb(rated_db, rated_wb, 101300.0)
    capacities = (2.5, 9.186020906666667, 20.903297)  # kW
    flows_per_kw = (0.0419, 0.062, 0.075)  # m^3/s per kW
    rated = []
    for capacity in capacities:
        for per_kw in flows_per_kw:
            for shr in (0.65, 0.73, 0.8, 0.9, 1.0):
                args = (rated_db, rated_w, 101.3, capacity, capacity * per_kw, shr)
                rated.append(
                    {
                        "args": list(args),
                        "mass_flow_rate": float(equipment_utils.calculate_mass_flow_rate(*args[:3], args[4])),
                        "bypass_factor": attempt(equipment_utils.coil_bypass_factor, *args),
                        "ao_factor": attempt(equipment_utils.coil_ao_factor, *args),
                    }
                )

    shr_rows = []
    for capacity in capacities[1:]:
        for per_kw in flows_per_kw[::2]:
            flow = capacity * per_kw
            ao = attempt(equipment_utils.coil_ao_factor, rated_db, rated_w, 101.3, capacity, flow, 0.73)
            for coil_ao in (10.0, ao):
                for t in (18.0, 22.0, 25.5, 30.0, 35.0):
                    for w in (0.002, 0.006, 0.010, 0.014, 0.018):
                        for pressure in (83.0, 101.325):
                            args = (t, w, pressure, capacity, flow, coil_ao)
                            shr_rows.append({"args": list(args), "shr": attempt(equipment_utils.calculate_shr, *args)})
    # A coil that is off: no capacity and no flow.
    for t, w in ((21.0, 0.004), (27.0, 0.012)):
        args = (t, w, 101.325, 0.0, 0.0, 10.0)
        shr_rows.append({"args": list(args), "shr": attempt(equipment_utils.calculate_shr, *args)})

    return {
        "meta": meta(
            "coil",
            "public",
            "calculate_mass_flow_rate, coil_bypass_factor, coil_ao_factor and calculate_shr of "
            "ochre.utils.equipment, and the PsychroLib functions they call beyond those of the humidity "
            "model. A null marks a state OCHRE or PsychroLib refuses.",
        ),
        "air_states": air_states,
        "rated": rated,
        "shr": shr_rows,
    }


HVAC_BACKUP_KEYS = [
    "Backup Capacity (W)",
    "Backup EIR (-)",
    "Heat Pump Lockout Temperature (C)",
    "Backup Lockout Temperature (C)",
    "Backup Setpoint Offset (C)",
    "Backup Lockout Time (minutes)",
    "Backup Soft Lockout Time (minutes)",
    "Minimum Backup On Time (minutes)",
]


def hvac_shr(equipment_name, cls, args):
    """The SHR per speed OCHRE uses: the given one, or for several speeds the multispeed table's."""
    n_speeds = args.get("Number of Speeds (-)", 1) if issubclass(cls, DynamicHVAC) else 1
    if n_speeds == 1:
        shr = args.get("SHR (-)")
        return None if shr is None else [float(shr)]
    table = load_csv("HVAC Multispeed Parameters.csv")
    row = table.loc[
        (table["HVAC Name"] == equipment_name)
        & (table["HVAC Efficiency"] == args["Rated Efficiency"])
        & (table["Number of Speeds"] == n_speeds)
    ].iloc[0]
    return [1.0 if np.isnan(row[f"SHR {i + 1}"]) else float(row[f"SHR {i + 1}"]) for i in range(n_speeds)]


def hvac_description(eq, equipment_name, args, shr):
    """One OCHRE heating or cooling device as the crate describes it."""
    end_use = eq.end_use
    dynamic = isinstance(eq, DynamicHVAC)
    backup = None
    if hasattr(eq, "er_capacity_rated"):
        backup = {key: args[key] for key in HVAC_BACKUP_KEYS if key in args}
    return {
        "kind": equipment_name,
        "capacity_w": [float(c) for c in eq.capacity_list[1:]],
        "eir": [float(e) for e in eq.eir_list[1:]],
        "shr": shr,
        "rated_auxiliary_power_w": float(args["Rated Auxiliary Power (W)"]),
        "minimum_capacity_w": float(eq.capacity_min),
        "conditioned_space_fraction": float(eq.space_fraction),
        # What OCHRE computed by ASHRAE 152 where the building gives duct leakage.
        "duct_dse": float(args.get("Ducts", {}).get("DSE (-)") or eq.duct_dse),
        "duct_zone": args.get("Ducts", {}).get("Zone"),
        "basement_airflow_ratio": float(eq.basement_heat_frac),
        "zone_fractions": {zone.name: float(f) for zone, f in eq.zone_fractions.items()},
        "deadband_k": float(eq.temp_deadband),
        "deadband_offset": float(eq.deadband_offset),
        "use_ideal_capacity": bool(eq.use_ideal_capacity),
        "minimum_on_time_min": float(args.get(f"{end_use} Minimum On Time", 0)),
        "minimum_off_time_min": float(args.get(f"{end_use} Minimum Off Time", 0)),
        "two_speed_control": eq.control_type if dynamic else None,
        "minimum_low_time_min": float(args.get("Minimum Low Time (minutes)", 5)),
        "minimum_high_time_min": float(args.get("Minimum High Time (minutes)", 5)),
        "startup_capacity_degradation": float(eq.c_d) if dynamic else 0.0,
        "disable_biquadratics": bool(dynamic and eq.biquad_params is None),
        "disable_part_load_factor": bool(args.get("Disable HVAC Part Load Factor", False)),
        "backup": backup,
        "zip": {key: args[key] for key in ZIP_COLUMNS} if "Zp" in args else None,
    }


def hvac_run(
    name, building, equipment_name, start, minutes, steps, indoor, description,
    setpoint=None, control=None, **overrides,
):
    """Step one OCHRE heating or cooling device that holds an `Envelope`.

    The device is the main simulator and the envelope its sub-simulator, so
    each step is one `update()` of the device. The sample buildings have heat
    pumps; other devices start from the heat pump's properties, with
    `overrides`. `setpoint` gives the setpoint per step in place of the
    building's schedule; `control` an external control signal per step.
    """
    env, setup, properties, location, sim_args = envelope_setup(building, start, minutes, steps, indoor)
    cls = EQUIPMENT_BY_NAME[equipment_name]
    end_use = cls.end_use
    setpoint_column = f"{end_use} Setpoint (C)"
    if setpoint is not None:
        schedule = sim_args["schedule"].copy()
        values = [float(setpoint(i)) for i in range(steps)]
        schedule[setpoint_column] = values + [values[-1]] * (len(schedule) - steps)
        sim_args["schedule"] = schedule
        sim_args["initial_schedule"] = schedule.loc[start].to_dict()
    properties = copy.deepcopy(properties)
    properties["location"] = location
    with contextlib.redirect_stdout(io.StringIO()):
        equipment = equipment_utils.update_equipment_properties(properties, **sim_args)
        args = dict(equipment["ASHP Heater" if end_use == "HVAC Heating" else "ASHP Cooler"])
        # The ZIP data are those of the heat pump; take the device's own.
        for key in ZIP_COLUMNS:
            args.pop(key, None)
        args.update(ZIP.get(equipment_name, {}))
        args.update(overrides)
        shr = hvac_shr(equipment_name, cls, args)
        eq = cls(name=equipment_name, envelope_model=env, **{**sim_args, **args})
    assert eq.main_simulator and eq.sub_simulators == [env]
    hvac = hvac_description(eq, equipment_name, args, shr)
    zones = list(env.zones.values())
    keys = [
        "electric_kw", "reactive_kvar", "gas_therms_per_hour", "capacity", "capacity_ideal", "capacity_max",
        "eir", "shr", "speed", "fan_power", "delivered", "sensible_gain", "latent_gain", "er_capacity",
        "setpoint", "deadband", "humidity_ratio", "unmet_hvac_load",
    ]
    rows = {key: [] for key in keys + ["mode", "time_in_mode_s", "zone_temperature"]}
    with contextlib.redirect_stdout(io.StringIO()):
        for i in range(steps):
            eq.update(control_signal=control[i] if control else None)
            values = [
                eq.electric_kw, eq.reactive_kvar, eq.gas_therms_per_hour, eq.capacity, eq.capacity_ideal,
                eq.capacity_max, eq.eir, eq.shr, eq.speed_idx, eq.fan_power, abs(eq.delivered_heat) * eq.duct_dse,
                eq.sensible_gain, eq.latent_gain, getattr(eq, "er_capacity", 0), eq.temp_setpoint,
                eq.temp_deadband, env.indoor_zone.humidity.w, env.unmet_hvac_load,
            ]
            for key, value in zip(keys, values):
                rows[key].append(float(value))
            rows["mode"].append(eq.mode)
            rows["time_in_mode_s"].append(int(eq.time_in_mode.total_seconds()))
            rows["zone_temperature"].append([float(z.temperature) for z in zones])
    for column in eq.schedule.columns:
        setup["schedule"][column] = [float(x) for x in eq.schedule[column].iloc[:steps]]
    return {
        "name": name,
        "description": description,
        **setup,
        "hvac": hvac,
        "control": control,
        "modes": list(eq.modes),
        "mode_cycles": {mode: int(count) for mode, count in eq.mode_cycles.items()},
        "rows": rows,
    }


def case_hvac_multispeed():
    """Every row of OCHRE's multi-speed table, as the HVAC class it is for resolves it."""
    resstock, _ = SAMPLE_BUILDINGS
    env, _, properties, location, sim_args = envelope_setup(resstock, START, 15, 4, 20.0)
    properties = copy.deepcopy(properties)
    properties["location"] = location
    table = load_csv("HVAC Multispeed Parameters.csv")
    rows = []
    with contextlib.redirect_stdout(io.StringIO()):
        equipment = equipment_utils.update_equipment_properties(properties, **sim_args)
        for _, row in table.iterrows():
            name, efficiency, n_speeds = row["HVAC Name"], row["HVAC Efficiency"], int(row["Number of Speeds"])
            if n_speeds == 1:
                # OCHRE does not look a single-speed device up.
                continue
            cls = EQUIPMENT_BY_NAME[name]
            args = dict(equipment["ASHP Heater" if cls.end_use == "HVAC Heating" else "ASHP Cooler"])
            args.update({"Number of Speeds (-)": n_speeds, "Rated Efficiency": efficiency, "Ducts": {"DSE (-)": 1}})
            eq = cls(name=name, envelope_model=env, **{**sim_args, **args})
            rows.append(
                {
                    "name": name,
                    "rated_efficiency": efficiency,
                    "n_speeds": n_speeds,
                    "rated_capacity_w": float(args["Capacity (W)"]),
                    "capacity_w": [float(c) for c in eq.capacity_list[1:]],
                    "eir": [float(e) for e in eq.eir_list[1:]],
                    "shr": hvac_shr(name, cls, args),
                }
            )
    return {
        "meta": meta(
            "hvac_multispeed",
            "public",
            "The capacity and EIR per speed of an OCHRE heat pump for every row of HVAC Multispeed "
            "Parameters.csv with more than one speed, read from the device OCHRE builds, and the SHR "
            "per speed as DynamicHVAC takes it from the table.",
        ),
        "rows": rows,
    }


def case_hvac():
    resstock, beopt = SAMPLE_BUILDINGS
    day = lambda month, day, hour=0: dt.datetime(2018, month, day, hour)
    rng = np.random.default_rng(4107)

    def some(steps, share, signal):
        """`signal()` at about `share` of the steps, nothing at the others."""
        return [signal() if rng.random() < share else None for _ in range(steps)]

    setback = lambda low, high, down, up: (lambda i: low if down <= i < up else high)
    furnace = {"Capacity (W)": 12000.0, "EIR (-)": 1 / 0.92, "Rated Auxiliary Power (W)": 300.0}
    runs = [
        hvac_run(
            "ashp_heater_thermostat_1min", resstock, "ASHP Heater", day(1, 1), 1, 240, 20.0,
            "A single-speed heat pump behind a thermostat with ducts in the crawlspace: defrost, startup, "
            "and the backup element locked out for a while after the setpoint is raised.",
            setpoint=setback(18.0, 21.0, 60, 120),
            **{"Backup Lockout Time (minutes)": 10, "Backup Soft Lockout Time (minutes)": 30,
               "Minimum Backup On Time (minutes)": 3},
        ),
        hvac_run(
            "ashp_heater_ideal_15min", beopt, "ASHP Heater", day(1, 1), 15, 96, 19.0,
            "A heat pump with ideal capacity, ducts in the attic, and control signals: setpoint, capacity, "
            "capacity limits for pump and element, and a load fraction of zero.",
            control=some(96, 0.5, lambda: [
                {"Setpoint": float(rng.uniform(17, 23))},
                {"Capacity": float(rng.uniform(0, 12000))},
                {"Max Capacity Fraction": float(rng.uniform(0.2, 1))},
                {"Max ER Capacity Fraction": float(rng.choice([0, 0.5, 1]))},
                {"ER Capacity": float(rng.uniform(0, 5000)), "Deadband": float(rng.uniform(0.5, 2))},
                {"Load Fraction": 0},
            ][rng.integers(6)]),
        ),
        hvac_run(
            "ashp_cooler_thermostat_1min", resstock, "ASHP Cooler", day(7, 10, 13), 1, 180, 23.0,
            "A single-speed heat pump cooling behind a thermostat on a summer afternoon.",
            setpoint=setback(24.0, 22.0, 90, 130),
        ),
        hvac_run(
            "ashp_cooler_ideal_15min", beopt, "ASHP Cooler", day(7, 10), 15, 96, 24.0,
            "Cooling with ideal capacity over a summer day, the capacity limited at some steps.",
            setpoint=lambda i: 22.0 if i % 48 < 30 else 23.5,
            control=some(96, 0.3, lambda: {"Max Capacity Fraction": float(rng.uniform(0.1, 1))}),
        ),
        hvac_run(
            "ashp_cooler_two_speed_1min", beopt, "ASHP Cooler", day(7, 10, 14), 1, 180, 25.5,
            "A two-speed heat pump cooling behind a thermostat, the high speed disabled at some steps.",
            setpoint=setback(26.0, 23.0, 80, 110),
            control=some(180, 0.2, lambda: {"Disable Speed 2": bool(rng.random() < 0.7)}),
            **{"Number of Speeds (-)": 2, "Rated Efficiency": "17.0 SEER",
               "Minimum Low Time (minutes)": 3, "Minimum High Time (minutes)": 2},
        ),
        hvac_run(
            "ashp_heater_two_speed_setpoint_1min", resstock, "ASHP Heater", day(1, 1, 5), 1, 180, 20.0,
            "A two-speed heat pump heating with the high speed on a second thermostat band.",
            setpoint=setback(19.0, 21.0, 50, 90), control_type="Setpoint",
            **{"Number of Speeds (-)": 2, "Rated Efficiency": "8.7 HSPF"},
        ),
        hvac_run(
            "ashp_cooler_variable_speed_5min", resstock, "ASHP Cooler", day(7, 10, 8), 5, 144, 23.0,
            "A variable-speed heat pump cooling: four speeds, ideal capacity between them.",
            **{"Number of Speeds (-)": 4, "Rated Efficiency": "22.0 SEER"},
        ),
        hvac_run(
            "mshp_heater_variable_speed_10min", beopt, "MSHP Heater", day(1, 2), 10, 144, 20.0,
            "A minisplit heating with four speeds, its pan heater below freezing, no ducts.",
            **{"Number of Speeds (-)": 4, "Rated Efficiency": "11.0 HSPF", "Ducts": {"DSE (-)": 1}},
        ),
        hvac_run(
            "mshp_cooler_variable_speed_10min", beopt, "MSHP Cooler", day(7, 10, 6), 10, 108, 24.0,
            "A minisplit cooling with four speeds.",
            setpoint=lambda i: 22.0,
            **{"Number of Speeds (-)": 4, "Rated Efficiency": "20.0 SEER", "Ducts": {"DSE (-)": 1}},
        ),
        hvac_run(
            "heat_pump_heater_thermostat_1min", beopt, "Heat Pump Heater", day(1, 1, 3), 1, 150, 20.5,
            "A heat pump without backup element behind a thermostat, with minimum on and off times.",
            **{"HVAC Heating Minimum On Time": 6, "HVAC Heating Minimum Off Time": 4},
        ),
        hvac_run(
            "air_conditioner_thermostat_1min", beopt, "Air Conditioner", day(5, 1, 3), 1, 150, 27.0,
            "A central air conditioner behind a thermostat on a cool night: off at first, with its "
            "crankcase heater running, then cooling.",
            setpoint=lambda i: 28.0 if i < 12 else 20.0,
        ),
        hvac_run(
            "room_ac_thermostat_1min", resstock, "Room AC", day(7, 10, 15), 1, 150, 22.5,
            "A room air conditioner for 40 percent of the space.",
            **{"Capacity (W)": 3500.0, "EIR (-)": 0.33, "Rated Auxiliary Power (W)": 0.0, "Ducts": {},
               "Conditioned Space Fraction (-)": 0.4, "Deadband Temperature (C)": 0.6},
        ),
        hvac_run(
            "generic_cooler_ideal_15min", resstock, "Generic Cooler", day(7, 11), 15, 96, 23.0,
            "OCHRE's ideal cooler, with a minimum capacity.",
            **{"Minimum Capacity (W)": 1500.0, "Ducts": {"DSE (-)": 0.9, "Zone": "Attic"}},
        ),
        hvac_run(
            "gas_furnace_thermostat_1min", resstock, "Gas Furnace", day(1, 1, 2), 1, 150, 20.0,
            "A gas furnace behind a thermostat: gas for heat, electricity for the fan; a fifth of the "
            "heat to the crawlspace, where the ducts are too.",
            **furnace, **{"Ducts": {"DSE (-)": 0.85, "Zone": "Foundation"}, "Basement Airflow Ratio (-)": 0.2},
        ),
        hvac_run(
            "electric_furnace_ideal_15min", beopt, "Electric Furnace", day(1, 1), 15, 96, 19.0,
            "An electric furnace with ideal capacity and a setback at night.",
            **{"Capacity (W)": 14000.0, "EIR (-)": 1.0},
        ),
        hvac_run(
            "electric_baseboard_thermostat_1min", resstock, "Electric Baseboard", day(1, 1, 20), 1, 120, 20.5,
            "Electric baseboards: no fan and no ducts.",
            **{"Capacity (W)": 11000.0, "EIR (-)": 1.0, "Rated Auxiliary Power (W)": 0.0, "Ducts": {"DSE (-)": 1}},
        ),
        hvac_run(
            "gas_boiler_condensing_ideal_15min", beopt, "Gas Boiler", day(1, 1), 15, 72, 20.0,
            "A condensing gas boiler with ideal capacity: efficiency by part load and return temperature.",
            **{"Capacity (W)": 16000.0, "EIR (-)": 1 / 0.95, "Rated Auxiliary Power (W)": 120.0,
               "Ducts": {"DSE (-)": 1}},
        ),
        hvac_run(
            "gas_boiler_thermostat_1min", resstock, "Gas Boiler", day(1, 1, 9), 1, 120, 20.0,
            "A non-condensing gas boiler behind a thermostat.",
            **{"Capacity (W)": 13000.0, "EIR (-)": 1 / 0.8, "Rated Auxiliary Power (W)": 100.0,
               "Ducts": {"DSE (-)": 1}},
        ),
    ]
    return {
        "meta": meta(
            "hvac",
            "public",
            "OCHRE's heating and cooling equipment, each alone with the Envelope of a sample building in "
            "Denver weather. The device is the main simulator and the envelope its sub-simulator; each "
            "step is one update() of the device.",
        ),
        "runs": runs,
    }


def dwelling_run(name, building, start, minutes, steps, indoor, description, voltage=None, control=None):
    """Step a complete OCHRE `Dwelling` built from the files of a sample building.

    Nothing is drawn at random: the indoor temperature at the start is given
    and the initialization run is switched off.
    """
    _, setup, properties, location, sim_args = envelope_setup(building, start, minutes, steps, indoor)
    _, hpxml, schedule_file = building
    folder = os.path.join(default_input_path, "Input Files")
    with contextlib.redirect_stdout(io.StringIO()):
        dwelling = Dwelling(
            name="house",
            start_time=start,
            time_res=dt.timedelta(minutes=minutes),
            duration=dt.timedelta(minutes=minutes * steps),
            hpxml_file=os.path.join(folder, hpxml),
            hpxml_schedule_file=os.path.join(folder, schedule_file),
            weather_file=os.path.join(default_input_path, "Weather", SAMPLE_WEATHER),
            initialization_time=None,
            initial_temp_setpoint=indoor,
            save_results=False,
            verbosity=7,
        )
        # The properties the dwelling derived for its devices.
        properties = copy.deepcopy(properties)
        properties["location"] = location
        equipment_args = equipment_utils.update_equipment_properties(properties, **sim_args)
    env = dwelling.envelope
    equipment = []
    columns_needed = list(env.schedule.columns)
    for eq_name, eq in dwelling.equipment.items():
        args = equipment_args[eq_name]
        entry = {
            "name": eq_name,
            "class": type(eq).__name__,
            "end_use": eq.end_use,
            "zone": eq.zone.name if eq.zone else None,
            "sensible_gain_fraction": float(eq.sensible_gain_fraction),
            "latent_gain_fraction": float(eq.latent_gain_fraction),
        }
        if isinstance(eq, HVAC):
            entry["hvac"] = hvac_description(eq, eq_name, args, hvac_shr(eq_name, type(eq), args))
            columns_needed += list(eq.schedule.columns)
        elif isinstance(eq, WaterHeater):
            entry["properties"] = {
                key: value for key, value in args.items()
                if isinstance(value, (int, float, bool)) and key not in ZIP_COLUMNS
            }
            entry["properties"]["use_ideal_capacity"] = bool(eq.use_ideal_capacity)
            columns_needed += WATER_COLUMNS[:4] + ["Water Heating Setpoint (C)"]
        else:
            columns_needed += [f"{eq_name} (kW)", f"{eq_name} (therms/hour)"]
        equipment.append(entry)
    # The dwelling hands its schedule on to its devices and keeps none; the
    # one read here from the same files is the one it loaded.
    full_schedule = sim_args["schedule"]
    setup["schedule"] = {
        column: [float(x) for x in full_schedule[column].iloc[:steps]]
        for column in dict.fromkeys(columns_needed)
        if column in full_schedule
    }
    setup["zone_names"] = [zone.name for zone in env.zones.values()]
    setup["state_names"] = list(env.state_names)
    setup["input_names"] = list(env.input_names)

    zones = list(env.zones.values())
    names = list(dwelling.equipment)
    heater = next(eq for eq in dwelling.equipment.values() if isinstance(eq, WaterHeater))
    rows = {
        key: []
        for key in [
            "total_p", "total_q", "total_gas", "electric_kw", "reactive_kvar", "gas_therms_per_hour",
            "mode", "zone_temperature", "net_sensible_gain", "humidity_ratio", "tank_temperature",
        ]
    }
    with contextlib.redirect_stdout(io.StringIO()):
        for i in range(steps):
            inputs = None if voltage is None or voltage[i] is None else {"Voltage (-)": voltage[i]}
            signal = None if control is None or control[i] is None else copy.deepcopy(control[i])
            results = dwelling.update(control_signal=signal, schedule_inputs=inputs)
            rows["total_p"].append(float(results["Total Electric Power (kW)"]))
            rows["total_q"].append(float(results["Total Reactive Power (kVAR)"]))
            rows["total_gas"].append(float(results["Total Gas Power (therms/hour)"]))
            rows["electric_kw"].append([float(dwelling.equipment[n].electric_kw) for n in names])
            rows["reactive_kvar"].append([float(dwelling.equipment[n].reactive_kvar) for n in names])
            rows["gas_therms_per_hour"].append([float(dwelling.equipment[n].gas_therms_per_hour) for n in names])
            rows["mode"].append([dwelling.equipment[n].mode for n in names])
            rows["zone_temperature"].append([float(z.temperature) for z in zones])
            rows["net_sensible_gain"].append([float(env.inputs[z.h_idx]) for z in zones])
            rows["humidity_ratio"].append(float(env.indoor_zone.humidity.w))
            rows["tank_temperature"].append([float(x) for x in heater.model.states])
    return {
        "name": name,
        "description": description,
        **setup,
        "equipment": equipment,
        "update_order": [sub.name for sub in dwelling.sub_simulators],
        "voltage": voltage,
        "control": control,
        "rows": rows,
    }


def case_dwelling():
    resstock, beopt = SAMPLE_BUILDINGS
    day = lambda month, day, hour=0: dt.datetime(2018, month, day, hour)
    rng = np.random.default_rng(88)

    def signals(steps, share):
        """Control signals by end use at about `share` of the steps."""
        choices = [
            lambda: {"HVAC Heating": {"Setpoint": float(rng.uniform(17, 22))}},
            lambda: {"HVAC Cooling": {"Setpoint": float(rng.uniform(22, 27))}},
            lambda: {"Water Heating": {"Setpoint": float(rng.uniform(45, 58))}},
            lambda: {"HVAC Heating": {"Max ER Capacity Fraction": float(rng.choice([0, 1]))}},
            lambda: {"Other": {"Load Fraction": 0}, "Lighting": {"Load Fraction": 0.5}},
        ]
        return [choices[rng.integers(len(choices))]() if rng.random() < share else None for _ in range(steps)]

    outage = [0.0 if 30 <= i < 38 else None for i in range(96)]
    return {
        "meta": meta(
            "dwelling",
            "public",
            "Complete OCHRE Dwellings built from the HPXML and schedule files of its two sample buildings, "
            "in Denver weather: envelope, heat pump, water heater, appliances and lighting. Each step is "
            "one Dwelling.update(). The initialization run is off and the indoor temperature at the start "
            "is given, so nothing is drawn at random.",
        ),
        "runs": [
            dwelling_run(
                "resstock_winter_15min", resstock, day(1, 1), 15, 96, 20.0,
                "A winter day at 15 minutes: heat pump with ideal capacity, heat pump water heater.",
            ),
            dwelling_run(
                "beopt_summer_1min", beopt, day(7, 10, 5), 1, 240, 26.5,
                "A summer morning at one minute: washer, dryer and hot water draws, cooling behind a "
                "thermostat, a resistance water heater, a ventilation fan.",
            ),
            dwelling_run(
                "beopt_winter_15min_outage_and_control", beopt, day(1, 1), 15, 96, 20.0,
                "A winter day with a grid outage of two hours and control signals by end use.",
                voltage=outage, control=signals(96, 0.4),
            ),
            dwelling_run(
                "resstock_winter_1min", resstock, day(1, 1, 19), 1, 240, 20.5,
                "A winter evening at one minute: cooking, hot water draws, heat pump and backup element "
                "behind thermostats.",
            ),
            dwelling_run(
                "resstock_summer_15min", resstock, day(7, 10), 15, 96, 24.0,
                "A summer day at 15 minutes: cooling with ideal capacity, the heat pump water heater "
                "cooling and drying the house.",
            ),
        ],
    }


def case_zip_table():
    return {
        "meta": meta(
            "zip_table",
            "none",
            "Every row of ZIP Parameters.csv marked as included in OCHRE, in file order.",
        ),
        "rows": [{"name": name, "zip": row} for name, row in ZIP.items()],
    }


CASES = [
    case_coil,
    case_hvac_multispeed,
    case_gas_generators,
    case_tankless_water_heaters,
    case_gas_water_heaters,
    case_dwelling,
    case_hvac,
    case_envelope,
    case_envelope_boundaries,
    case_humidity,
    case_rc_models,
    case_water_tanks,
    case_water_heaters,
    case_heat_pump_water_heaters,
    case_batteries,
    case_electric_vehicles,
    case_pv,
    case_event_loads,
    case_zip_table,
    case_scheduled_mels,
    case_scheduled_public_voltage,
    case_scheduled_injected_voltage,
    case_lighting_min_times,
    case_scheduled_control,
    case_scheduled_ev,
    case_dwelling_harness,
    case_dwelling_harness_water_heater,
    case_dwelling_harness_battery,
    case_dwelling_harness_generator,
    case_dwelling_harness_pv_battery,
]


def main():
    out = pathlib.Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    # Further arguments name the cases to write; without any, all are written.
    only = set(sys.argv[2:])
    for case in CASES:
        if only and case.__name__.removeprefix("case_") not in only:
            continue
        data = case()
        path = out / f"{data['meta']['case']}.json"
        # Sorted keys: OCHRE holds its end uses in a set, so result columns
        # come in a different order on every run.
        path.write_text(json.dumps(data, separators=(",", ":"), sort_keys=True) + "\n")
        print(f"wrote {path}")


if __name__ == "__main__":
    main()

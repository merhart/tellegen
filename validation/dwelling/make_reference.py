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

import datetime as dt
import json
import pathlib
import sys

import numpy as np
import pandas as pd

import ochre
from ochre import Dwelling, Simulator
from ochre.Equipment import ALL_END_USES, LightingLoad, ScheduledLoad
from ochre.utils import load_csv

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
    case_zip_table,
    case_scheduled_mels,
    case_scheduled_public_voltage,
    case_scheduled_injected_voltage,
    case_lighting_min_times,
    case_scheduled_control,
    case_dwelling_harness,
]


def main():
    out = pathlib.Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    for case in CASES:
        data = case()
        path = out / f"{data['meta']['case']}.json"
        # Sorted keys: OCHRE holds its end uses in a set, so result columns
        # come in a different order on every run.
        path.write_text(json.dumps(data, separators=(",", ":"), sort_keys=True) + "\n")
        print(f"wrote {path}")


if __name__ == "__main__":
    main()

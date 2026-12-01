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
  without `Dwelling.__init__`, holding scheduled loads and no envelope. A
  complete OCHRE Dwelling replaces it once the envelope is translated.

## What the comparison found in OCHRE 0.9.2

- **The voltage input does not reach the devices.** `Simulator.update_inputs`
  copies an external schedule input only when the device lists it, and no
  device lists "Voltage (-)". Power is therefore independent of voltage, except
  that a dead grid (voltage 0) switches electric devices off.
  `scheduled_public_voltage.json` records it.
- **`Equipment.run_zip` uses the coefficients crosswise.** Real power is scaled
  with `Zq, Iq, Pq` and reactive power with `Zp, Ip, Pp`.
  `scheduled_injected_voltage.json` records it.

The crate reproduces both by default and offers each the other way as an
option; see `docs/src/dwelling.md`.

## Agreement

`cargo test -p tellegen-dwelling -- --nocapture` prints the number of values
compared and the largest deviation per case. The tests require a relative
deviation of at most 1e-13. On x86-64 Linux the largest is 2.2e-16, one
rounding step of a 64-bit float: NumPy and Rust round `tan(acos(pf))` and a
three-term dot product differently. Modes, the time in each mode and the
number of mode changes are compared exactly.

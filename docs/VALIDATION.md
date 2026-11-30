# Validation against version 1

Version 1 of Soloptima had its engine in C++. Version 2 has the same engine in Rust. The two give the same results to
within rounding: every number agrees to about 12 significant digits, and most outputs agree to the byte.

## What differs, and why

The last digit or two (the 13th significant digit and beyond) can differ on some machines. The cause is fused
multiply-add: on Apple silicon and other arm64 CPUs the C++ compiler fuses `a * b + c` into one operation with one
rounding, where the Rust engine rounds each step. The C++ engine itself gives slightly different last digits on arm64 and
x86-64 for the same reason. Built with `-ffp-contract=off` (no fusing), the C++ engine and the Rust engine give the same
bytes on the example project, for both `simulate` and `optimize`. Rounding of this size does not change any decision of the
optimiser or the dispatch on the example project, and it is far below the uncertainty of the inputs.

Known deliberate differences, all outside the numbers: a lone surrogate escape in a JSON string is read as U+FFFD, and
hexadecimal floats are refused (details in `docs/ipc.md`).

## Deliberate changes since version 1

Some answers now differ from version 1 on purpose. Where a change moved a parity fixture, the fixture was written again by the
Rust engine (`SOLOPTIMA_BLESS=1`, `engine/tests/common/bless.rs`), so for these cases the parity tests guard against
unplanned change, not against version 1. Year 1 of a project without wind was as in version 1 until the fixes of the 2.2 review: the low-sun DNI moves the
yield of almost every project by a few hundredths of a percent, and projects with the predictive EMS, a grid connection, forced
outages, interpolated sub-hourly steps, an initial state of health below 100 %, tilted-axis trackers or east-west areas move
more (rows below).

| Change | What moves in an existing project |
|---|---|
| Battery PCS replacement (its own year and cost per kW; blank takes the PV inverter values) | A project with a battery pays the PCS replacement in the inverter replacement year: NPC and LCOE rise slightly (example project: NPC +0.02 %) |
| Wind power follows air density (site elevation and hourly temperature, IEC 61400-12-1 [1] equivalent wind speed) | Wind energy of every project with turbines, down in thin or warm air |
| Inverter clipping is given back as the modules degrade (the AC rating does not degrade) | PV energy from year 2 on in projects that clip (high DC/AC ratio); year 1 unchanged |
| Cost per genset start (0 by default) | Nothing until a cost is entered; then O&M, NPC and LCOE. The dispatch does not change: the cost is not part of the EMS plan |
| Features added in 2.1 (grid, sub-hourly steps, mixed fleets, outages, reserve energy) | Nothing while they are off |
| P50/P90 card: a tariff solved for a target IRR is solved on every simulated year, as on the finance page | The revenue amounts of the card under a solved tariff, by the gap between the two tariffs (`resource.json`, case *ppa solved*: +3.0 %). The P90 ÷ P50 ratios do not move |
| PV replaced at its capex when the project outlives it, with salvage of the PV in service, as the turbines; the new modules start their degradation again, and the finance terminal value is that of the PV in service | Projects with a PV life shorter than the project life: replacements, PV energy after them, salvage, NPC, LCOE and the terminal value. No fixture case has one |
| Electrical: the PV MV feeder loses energy on the inverters built, not on as many as its transformers could take; the load flow and the diagram count the inverter cables built on each transformer | PV feeder loss and the AC loss fed back to the model (`fixtures/electrical`: 7 of 9 inverters, feeder loss −39.5 %, `ac_losses` 0.869 % → 0.837 %); load-flow losses up about 7 % with 7 instead of 9 inverter cables in parallel, and the bus name *PV inverters 1 (×7)* |
| Electrical: a string cable drops at Imp, not 1.25 × Isc (still its current rating) | The DC voltage drop, −23.8 % in every electrical fixture; auto-size picks no other cable there |
| Electrical: faults at the head of the PV, BESS and genset feeders are graded against the other source feeders and the incomer | Suggested time multipliers of the genset feeder and breaker and of the incomer go up (base case: genset feeder 0.125 → 0.25, so a PV feeder fault no longer trips it first), and with them the clearing times and cable short-time checks; the grading table has the new rows |
| Electrical: the load flow counts the hours its sweep does not converge (`unconverged`), and a voltage that is no number is a violation | A new result, 0 in every fixture |
| Predictive EMS: PV that the gensets' minimum loading leaves over for the battery counts toward the planned charge; the gensets charged it again on top | Predictive projects: less genset charging and fuel. Example study, predictive, year 1: genset energy to the battery 140 MWh → 14 MWh, fuel −0.001 %, renewable fraction 23.807 % → 23.822 %, NPC −0.005 %. The other predictive fixtures (forecaster runs, the optimiser and resource-year cases) move by about as much |
| Predictive EMS: the plan prices fuel, O&M and the terminal value at each project year's prices (escalated, with the carbon and pollutant prices), as the grid's merit order does; they stayed at year 1 without carbon | Predictive projects from year 2 when fuel or O&M escalate, and from year 1 with a carbon or pollutant price. No fixture case has either (the predictive cases run year 1 without a carbon price) |
| The initial state of charge is a share of the capacity at the initial state of health | Only projects with an initial SOH below 100 %: less stored energy at the start |
| Forced outages of gensets, inverter blocks and PCS units start and end at the nearest step; they were rounded outward, a step longer on average | Projects with forced outages: about one step less time out per outage (a 4 h repair in hourly steps averages 4.1 h, it was 5 h). No fixture case has outages |
| Random grid outages last whole hours drawn from a geometric distribution with the mean set; the rounded exponential held to 1 h ran long (+35 % at 1 h, +1 % at 6 h) | Projects with random grid outages: another draw for the same seed, and shorter outages on average where the mean length is a few hours |
| With genset outages, starts are counted by unit: a unit standing by that replaces one that tripped is a start | Projects with genset outages: more starts, and more start cost where starts are priced |
| Interpolated 15 and 30 minute PV and wind stay within the inverter and turbine ratings, each hour keeping its energy | 15 and 30 minute runs with interpolated hourly data: PV and wind within the hours at or near their rating |
| Grid against gensets: a residual below the units' minimum output is set against the fuel of that whole output | Grid-connected projects: small residuals are imported rather than run a unit at its minimum (a test project with the grid at 5 per kWh, some 20 times genset energy, imports 23 kWh a year where it imported none) |
| Optimiser: objective re ranks by renewable fraction, then NPC (compared, not added); infeasible designs never score above feasible ones in the metaheuristics; sizes are told apart to a thousandth of their range; equal wind bounds fix the turbine count | Optimiser runs with objective re, metaheuristic runs in which an infeasible design led, and grids over small ranges. Fixtures: the convergence values of "hshoa fixed wind re" move by 5e-4 (the cost no longer enters them), its best design is unchanged |
| MLP forecaster: a new network each month (it carried on from the month before, which had trained on this month's hours) | MLP forecasts and every run planned on them: example study, MLP load nMAE 1 h ahead 0.08 % → 0.35 %, 24 h ahead 0.08 % → 0.41 %; PV 20.0 % → 20.3 % and 20.6 % → 21.4 %. The lower skill is the honest one |
| Wind forecasts are capped at the turbines' highest output, loads at 5 × their mean or their peak if higher; both were capped at 5 × the mean | Predictive projects with turbines, where the wind forecast passed the turbines' highest output or, at a capacity factor under 20 %, was held below it. Fixtures: the wind forecaster's hash moves, its sampled values do not |
| Hours with the sun below 5° at mid-hour keep the weather file's own DNI; before, all of their GHI counted as diffuse | Every project whose weather has DNI and DHI (PVGIS and NASA POWER do). Fixed tables at low tilt lose a little, as the low sun is mostly behind them (example project -0.02 %); trackers gain a little (+0.01 to +0.03 %). The *local time weather* PV case, whose weather is an hour off the sun on purpose, moves -0.37 %. This is the only change here that moves the simulation, optimiser, forecast, EMS and P50/P90 fixtures: energy and money within 0.05 %, counts such as genset starts by a few, and the early-morning PV samples of the forecasters, which are small numbers, by up to 20 % |
| Trackers on a tilted axis turn to the sun with the axis rising towards its azimuth, as the help text and the module plane have it; the rotation took the opposite sign | Trackers with an axis tilt: rotation, backtracking and row shading. PV cases *tracker slope* (4° axis, 6° across) +0.29 % and *tracker tilted axis* (10°) +0.02 %, before the low-sun change above |
| East-west pairs are shaded at their real spacing: each face runs at half the GCR, as the pairs stand ridge to ridge at twice the row pitch | East-west areas with row shading lose less beam and, with diffuse row shading, see more sky; most at high GCR. The *east west tables* case (GCR 0.45, 10°, no diffuse row shading) does not move from this, since its rows shade each other only with the sun below 5° |
| Layout positions on the WGS84 ellipsoid (they took equatorial metres per degree); the electrical near-shading models weigh each table by its modules; canopy tables (carports, roof faces) on one plane at their tilt; no shade point below its roof or ground | Projects with objects or own orientations on the layout map. PV cases with objects move by at most 0.002 % (*near objects tables horizon* +0.0015 %, *near objects no tables* -0.0011 %, *own tilt and canopy areas with objects* -0.0005 %), from the positions at 7° N and, in the last, the plane of its canopy; the cases use the linear electrical model |

## How the engine is checked

`cargo test --release` runs the engine's tests. The parity tests compare the Rust engine with answers written by the C++
engine and kept in `engine/tests/fixtures/` (see the README there):

| Test | Compares |
|---|---|
| `pv_fixtures.rs`, `pv.rs` | 34 PV cases: irradiance, shading, temperature, inverter, bifacial, tracker |
| `sim_parity.rs`, `sim_battery.rs` | the hourly dispatch, battery ageing, fuel, NPC and the project finance on the results |
| `optimizer_parity.rs` | grid, PSO, MOPSO and SHO-QAO-GOA, including the example project's `optimize` |
| `forecast_parity.rs`, `ems_parity.rs` | the forecasters (including the MLP) and the EMS schedules |
| `series_import.rs`, `series_qc.rs`, `weather.rs` | series import, data checks, weather providers |
| `outages.rs`, `sim/fleet.rs` | random inverter and PCS outages: off by default changes nothing; over 25 years about 25 blocks lose the share of PV an alternating renewal process predicts (R / (8760 / r + R)) within 0.6 %; the share of time out and the failures a year of one unit over 400 draws; the seed, each kind drawn apart, the EMS and 15 minute steps |
| `finance.rs`, `resource.rs`, `storage.rs`, `model.rs` | finance, P50/P90, the data folder, JSON reading and writing |
| `pv_reconcile.rs` | the comparison with metered PV output: a perfect match gives no error, a model at 90 % of the meter an MBE of -10 %, a meter at 90 % of the model a fitted soiling of 10 %; zeros in good sun counted as outages and left out of the fit; partial years, monthly sums, and bad files and values refused with a message |

## How to check it yourself

1. Run the tests: `cargo test --release`. All must pass.
2. Run the example project and look at the results:

   ```bash
   cargo run --release --bin soloptima -- simulate web/examples/example_study.json sim.json
   cargo run --release --bin soloptima -- optimize web/examples/example_study.json opt.json
   ```

3. To compare with version 1 directly, check out a version 1 source tree (tag `v1.2.0`), build its engine, and run the same
   two commands on the same project file. Compare the two outputs value by value with a tolerance of 1e-12 relative. For
   a byte-identical result, build the C++ engine with `-ffp-contract=off` (clang or GCC: add it to `CXXFLAGS`).
4. Differences larger than that are a defect: report them with the project file.

## Calibrating a model against site data

Parity with version 1 and the PVGIS cross-check say that the engine computes what it should. Neither says that the model fits a
given plant. When a plant is already running, its meter can: before an expansion, load the metered AC output of the existing
array on the PV & wind page (*Measured output against the model*) and compare.

1. Use the weather of the same period as the meter if you can (a PVGIS or NASA POWER year, or a station on site). A typical
   year against one real year mixes the weather of that year into every number below.
2. Set the PV inputs to the plant as built: capacity, orientation, inverters, DC/AC ratio. Check that the meter measures the
   whole array and that its unit is right; the import and the card warn when the peak is far from the capacity.
3. Upload the meter file. A full year is best; a few months give a soiling for that season only.
4. Read the statistics, then the fit. Apply the fitted values only when the gap they close is believable as soiling and
   downtime. Undo puts the old values back.

What the numbers mean (all as model − meter, over the hours present in both):

- **MBE** (mean bias error) is the mean difference. As a share of the mean metered output it is the energy bias: +5 % means
  the model gives 5 % more than the plant over the hours compared. This is the number that matters for an energy yield.
- **RMSE** (root mean square error) adds the hour-to-hour scatter: timing, clouds the weather data place in another hour,
  shading the model does not see. Normalised to the mean metered output, a few tens of percent are common with satellite
  weather; irradiance measured on site brings it well down.
- **R²** = 1 − Σ(model − meter)² ÷ Σ(meter − mean)². It is 1 for a perfect match and falls with both bias and scatter; it can
  be negative for a model worse than the meter's own mean.
- **Monthly deviation** is model ÷ meter − 1 for each month. A deviation that changes with the season points to soiling that
  builds up in a dry season, to snow, or to the weather data, not to a constant loss.
- **Outage hours** are daylight hours with at least 200 W/m² of sun and the meter at 1 % of the model or less. They are left
  out of the soiling fit and give the measured availability: 1 − the share of the modelled energy that falls in them.
- **Fitted soiling** is the constant (or monthly) loss that brings the model closest to the meter in least squares over the
  running hours, kept within 0 and 30 %. It takes every steady shortfall, not only dirt: a wrong capacity, a weather source that
  is too bright, cable losses before the meter, degradation since commissioning, and curtailment by the plant's control. A fit at
  either limit, or far from what the site's dust and cleaning suggest, is a reason to check those first.

The fit changes nothing by itself. Applied, the model's energy over the hours compared matches the meter's, and the RMSE with
the fitted values shows how much of the hourly error a constant loss explains; what remains is scatter the model cannot remove.

## References

[1] *Wind energy generation systems, Part 12-1: Power performance measurements of electricity producing wind turbines*, IEC 61400-12-1:2022, ed. 3.0, Sep. 2022.  

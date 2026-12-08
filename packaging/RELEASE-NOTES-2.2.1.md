# Soloptima 2.2.1

This release fixes the problems found in a full review of 2.2.0. Several of the fixes change results on purpose, so an existing project can give slightly different numbers than in 2.2.0. Every change that moves a result is listed in docs/VALIDATION.md.

## Results that change

- Trackers on a tilted axis now turn towards the sun. The rotation took the axis tilt with the wrong sign, which cost yield that grows with the slope: 0.3 % on a 4° slope in the test case, more on steeper ground.
- East-west tables are shaded at their real spacing. They were shaded as if the rows stood twice as close, which understated their yield at high ground cover ratios.
- Hours with the sun below 5° keep the weather file's direct irradiance instead of counting all of it as diffuse. Most projects move by a few hundredths of a percent.
- The predictive EMS no longer charges the battery from the gensets on top of the PV that the gensets' minimum loading already pushes into it, and it plans with each year's fuel and carbon prices.
- PV that the project outlives is replaced at its capex, and the new modules start their degradation again.
- The optimiser ranks designs by renewable fraction first when that is the objective, also in rupiah; costs in large numbers used to outweigh it. Small systems no longer lose grid points in the ranked table.
- The MLP forecaster is trained anew each month. Its skill in the Forecast Lab was partly measured on data it had trained on, so it now reads lower.

## Electrical design

- Pressing Apply losses no longer adds an inverter each time.
- The load flow includes the PV exported to the grid.
- Faults at the head of the PV, battery and genset feeders are graded against the other feeders, so the suggested relay settings change.
- 11 kV cables are no longer taken for low-voltage ones, and feeder losses count the inverters actually built.

## 3D view

- Tables on a sloped PV area no longer disappear under the satellite map.
- The camera stays put while you drag the largest item, and after an edit.
- Clicking selects the object you see, also on large PV areas. The map no longer shows a dark band at low sun.
- The view frees its graphics memory when you leave it.

## Files and data

- Missing-data codes such as -999 in an uploaded weather file count as gaps, not as values.
- Saves are written to disk before they replace the old file, so a power cut just after a save cannot leave an empty project.
- Clear cache removes only Soloptima's own temporary files.
- A long optimisation is no longer cancelled when several other studies are started.
- Decimal commas are read in tab-separated files.

## Also

- The window may only load maps and search results from the services Soloptima uses.
- Larger changes found in the review, such as sub-hourly inverter clipping and construction-period cash flows, are planned for a later version.

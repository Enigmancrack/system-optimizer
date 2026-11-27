# Compatibility

Honest matrix. "unsupported" is a valid answer and always comes with a reason
in `detect` output — a silently disabled feature is how a tuning tool becomes a
placebo.

## Linux — supported

| capability | probe | behaviour when missing |
|---|---|---|
| governor | `/sys/devices/system/cpu/cpu0/cpufreq/scaling_available_governors` | profiles that need it are disabled |
| EPP | `.../energy_performance_preference` | power hint is skipped |
| boost control | `/sys/devices/system/cpu/intel_pstate/no_turbo` | boost is not touched |
| thermal | `/sys/class/thermal/thermal_zone*/temp`, `hwmon` | the guard stays off |
| RAM relief | `/proc/meminfo`, `/proc/pressure/memory` | disabled under 2 GB |
| battery | `/sys/class/power_supply/BAT*` | desktop rules |

Verified on: Intel i5-8350U (8 threads / 4 cores), 16 GB RAM, `intel_pstate`
with `powersave`/`performance`, EPP and coretemp present.

## Windows — not supported yet

The service layer writes Linux sysfs and sysctl; there is no equivalent code
path. Porting needs:

1. a `platform` trait with `governor`, `epp`, `sysctl`, `ram`, `thermal`, `process_scan`;
2. a Windows backend: power scheme + overlay via `powrprof`, process priority via
   `SetPriorityClass`, temperature via WMI `MSAcpi_ThermalZoneTemperature` (often
   absent on desktops), process scan via `Toolhelp32`;
3. capability probes that return `unsupported` where Windows has no equivalent —
   there is no sysfs, so half the profile simply does not exist.

`detect` on Windows currently reports `unsupported` for every capability rather
than inventing numbers.

## macOS — not supported yet

`pmset`/`sysctl` would be the equivalent, with the same honest-probe rule.

# Compatibility

Honest matrix. "unsupported" is a valid answer and always comes with a reason
in `detect` output — a silently disabled feature is how a tuning tool becomes a
placebo.

## What a machine may not have

Nothing below is assumed. Each row is a probe; a missing item disables exactly
that feature and prints the reason. A desktop without a battery, a VM without
thermal zones and a container without cgroups are all normal.

| optional | desktop without it | effect |
|---|---|---|
| battery / AC | common | battery-only rules off; nothing else changes |
| thermal sensors | VMs, some boards | temperature guard off |
| cpufreq / governor | VMs, containers | profiles that need a governor disabled |
| EPP | older CPUs | power hint skipped |
| boost control (`no_turbo`) | AMD, older kernels | boost untouched |
| PSI (`/proc/pressure`) | older kernels | RAM relief uses free RAM only |
| cgroups v2 | old distros | limits not applied |
| GPU (drm card) | headless servers | GPU power hints skipped |
| RAPL | many AMD/ARM boxes | power limits untouched |
| block scheduler | nvme without sched | IO scheduler untouched |
| systemd | containers | run under your init |

`detect --json` reports all of them, so a bug report can say exactly which
machine produced which behaviour.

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

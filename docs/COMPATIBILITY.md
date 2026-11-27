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

## Windows — via the PowerShell agent

Windows has no sysfs, so the Rust daemon is not used there. The same policy is
implemented in `windows/agent.ps1` against what Windows actually offers:

| idea | Linux | Windows |
|---|---|---|
| profile | cpufreq governor + EPP | power scheme via `powercfg` |
| game watch | `/proc` scan | `Get-Process`, same name list |
| temperature guard | thermal zones | WMI `MSAcpi_ThermalZoneTemperature` (absent on many desktops — then the guard is off) |
| process boost | cgroup/priority | `ProcessPriorityClass.High` |
| RAM relief | `drop_caches` | **not possible** — reported `ram_relief=no` |
| baseline sysctl | `/etc/sysctl.d` | **not applicable** |

Install as a background process (no service, no admin shell):

```powershell
cd windows
.\install.ps1                 # scheduled task at logon, hidden window
.\install.ps1 -Profile performance
.\install.ps1 -Uninstall
```

It runs `powershell.exe -NoProfile -WindowStyle Hidden -File agent.ps1`, keeps
`%LOCALAPPDATA%\system-optimizer\status.json` and restores Balanced on exit.

**STATUS: UNVERIFIED.** The scripts parse (`pwsh` syntax check in CI) and CI
runs install/uninstall on `windows-latest`, but no human has run the agent on a
real Windows desktop and watched the power scheme change. Treat `-Once` as the
acceptance test; if it prints hardware and one `PROFILE:` line, the basic path
works. Nothing here is covered by a test that asserts behaviour. Treat the first run as a test:
`powershell -File agent.ps1 -Once` should print the detected hardware, the
capability line and one `PROFILE:` change.

The Rust `detect` command on Windows still reports `unsupported` for the
Linux-only capabilities instead of inventing numbers.

## macOS — not supported yet

`pmset`/`sysctl` would be the equivalent, with the same honest-probe rule.

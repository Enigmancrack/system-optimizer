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
| GPU (drm card) | headless servers | GPU telemetry and profile control skipped |
| GPU control path | NVIDIA proprietary in some setups, passthrough | telemetry only, the profile leaves clocks alone |
| `memory.reclaim` (cgroup v2, 5.19+) | older kernels | RAM ladder stops at L2 (slab + compact) |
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
| RAM relief | `/proc/meminfo`, `/proc/pressure/memory`, `memory.reclaim` | L1/L2 only without cgroup v2 |
| GPU | `/sys/class/drm/card*` (i915/xe clamp, amdgpu DPM, runtime PM), `nvidia-smi` | telemetry only when no control path exists |
| battery | `/sys/class/power_supply/BAT*` | desktop rules |

Verified on: Intel i5-8350U (8 threads / 4 cores), 16 GB RAM, `intel_pstate`
with `powersave`/`performance`, EPP and coretemp present.

## Windows — via the PowerShell agent

Windows has no sysfs, so the Rust daemon is not used there. The same policy is
implemented in `windows/agent.ps1` against what Windows actually offers:

| idea | Linux | Windows |
|---|---|---|
| profile | cpufreq governor + EPP | agent-owned power scheme via `powercfg /duplicatescheme` |
| CPU tuning | EPP, boost, max_perf_pct | `PROCTHROTTLEMIN/MAX`, `PERFBOOSTMODE`, `SYSCOOLPOL` for AC and DC, verified with `/qh` |
| game watch | `/proc` scan | `Get-Process`, same name list per machine profile |
| temperature guard | thermal zones / coretemp | thermal-zone perf counter → ACPI WMI, plus `nvidia-smi` for the GPU |
| process boost | priority | `ProcessPriorityClass.High`, original value restored |
| battery | `/sys/class/power_supply` | `BatteryStatus.PowerOnline`, cap + saver under 30 % |
| auto boost | EMA of CPU load | smoothed `PerfOS_Processor` load, same enter/exit/hold/cooldown |
| RAM relief | tiered: pagecache → slab+compact → cgroup `memory.reclaim` | tiered: `EmptyWorkingSet` L1/L2 with budgets, foreground process excluded, hysteresis |
| GPU | i915/xe clamp, amdgpu DPM, optional `nvidia-smi` | detection + telemetry for all adapters; optional `nvidia-smi -pl`/`-lgc` when elevated and accepted by the driver |
| baseline sysctl | `/etc/sysctl.d` | **not applicable** |
| drop_caches | `/proc/sys/vm/drop_caches` | **does not exist**; working-set trim is reported as a different operation |

```powershell
cd windows
.\agent.ps1 -Once -DryRun      # show what would happen
.\agent.ps1 -Once              # one tick, then restore
.\agent.ps1 -Restore           # scheme, priorities and GPU limits back
.\install.ps1                  # scheduled task at logon, hidden window
.\install.ps1 -Uninstall
```

No admin is needed for the normal path; `RunLevel Highest` is requested only
from an already elevated shell, and only optional NVIDIA control needs it.

**STATUS: verified on one reference machine** (HP OMEN 17-cm2xxx, Windows 11
26H2, i7-13700HX, RTX 4070 Laptop): scheme create/activate/delete, AC/DC
tuning read-back, watcher + priority restore, battery cap, install/uninstall,
dry-run and `-Restore`. Other PCs are "generic by design" and probe-first, not
measured. The full matrix, the tuning values and the machine-profile format are
in [WINDOWS-OMEN.md](WINDOWS-OMEN.md).

Pester tests cover the pure decision logic (30 tests: watcher matching, guard
hysteresis, battery caps, auto-boost state machine, profile merge). CI runs
them on `windows-latest` and `windows-2022` and syntax-checks both the agent and
the installer with the Windows PowerShell parser.

## macOS — not supported yet

`pmset`/`sysctl` would be the equivalent, with the same honest-probe rule.

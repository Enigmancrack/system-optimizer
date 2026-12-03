# Windows agent — reference machine and verified behaviour

The PowerShell agent (`windows/agent.ps1`) is not a port of the Rust daemon:
Windows has no sysfs, no governor and no EPP. It maps the same policy onto what
Windows actually exposes — power schemes with per-setting AC/DC indexes,
`Get-Process`, WMI thermal zones, `nvidia-smi` and `EmptyWorkingSet` — and
reports everything it cannot do instead of faking it.

## Reference machine

Everything in the "verified" column below was measured on this machine. The
design is generic (probe first, machine profile optional), but "generic by
design" is not the same as "tested everywhere".

| | |
|---|---|
| Model | HP OMEN by HP Laptop 17-cm2xxx |
| OS | Windows 11 Home 26H2, build 26300 |
| CPU | Intel Core i7-13700HX, 8 P + 8 E cores, 16c/24t |
| RAM | 32 GB (2 × 16 GB DDR5-5600) |
| GPU | NVIDIA GeForce RTX 4070 Laptop, 8 GB |
| Disk | Samsung MZVL21T0HDU-00BH1, 1 TB NVMe |
| PowerShell | Windows PowerShell 5.1 (pwsh 7 is syntax-checked in CI, not behaviour-tested) |

### Machine-specific facts found on it

| fact | consequence |
|---|---|
| `powercfg /list` shows only Balanced | built-in schemes are hidden, but their GUIDs can still be duplicated — the agent never relies on the names |
| `MSAcpi_ThermalZoneTemperature` returns null | ACPI WMI is the third temperature source, not the first |
| `\Thermal Zone Information` perf counter works | primary CPU temperature |
| `nvidia-smi` works, `-pl`/`-lgc` rejected | GPU telemetry yes, GPU power control no — and the agent says so |
| `PERFBOOSTMODE` hidden | read back with `powercfg /qh` only |

## What the agent does

| subsystem | mechanism | when the mechanism is missing |
|---|---|---|
| profile | agent-owned power scheme (`powercfg /duplicatescheme` + `/changename "system-optimizer <profile>"`) | `powercfg` ships with Windows, but a failure is logged and the loop continues |
| CPU tuning | `PROCTHROTTLEMIN`, `PROCTHROTTLEMAX`, `PERFBOOSTMODE`, `SYSCOOLPOL` for AC and DC, verified via `/qh` | values that do not read back are reported as a mismatch, never assumed |
| game watcher | `Get-Process` against `watch` from the machine profile | always available |
| temperature guard | max(CPU perf counter → ACPI WMI, GPU `nvidia-smi`), 90/82 °C with hysteresis | guard off, `capabilities.thermal_cpu=false` with a reason |
| battery | `root/WMI BatteryStatus.PowerOnline` → `Win32_Battery` | treated as AC |
| auto boost | smoothed `Win32_PerfFormattedData_PerfOS_Processor` load → `Get-Counter` → `Win32_Processor.LoadPercentage` | falls through the chain |
| priority | `ProcessPriorityClass.High` for watched games, original value snapshotted and restored | refusal on protected processes is logged |
| RAM | tiered `EmptyWorkingSet` trim (see below) | capability `ram_relief=false` if `psapi` cannot be loaded |
| GPU | detection for every adapter, telemetry, control where the driver allows it (see below) | `control=none`, reported with the reason |
| baseline sysctl | not applicable on Windows | `available=false` |

### GPU

Detection: `Win32_VideoController` (all adapters, vendor from the PCI id) plus
`nvidia-smi` inventory. Telemetry: temperature, utilisation, clocks, VRAM,
power draw and power limits.

Control, in order of preference:

| vendor | mechanism | notes |
|---|---|---|
| Intel i915 | not exposed on Windows | detect only |
| AMD | not exposed on Windows | detect only |
| NVIDIA | `nvidia-smi -pl <W>` and `-lgc <min,max>` | **opt-in** (`gpu.power_limit_w`, `gpu.clock_lock`, `game_*`, `guard_power_limit_w`), elevated shell only, power limit verified by read-back; a clock lock is applied but the driver does not report it back, so the log marks it `UNVERIFIED` |

The reference laptop's driver rejects both `-pl` and `-lgc`; the capability
line says `gpu: control available: False/False (driver exposes no power/clock
range (typical on laptop GPUs))` instead of pretending. On a desktop card that
accepts a power limit, the guard can lower it (`guard_power_limit_w`) and
`-Restore` puts the original back.

MUX switches, Optimus routing and per-app GPU preference are BIOS/driver
features with no supported CLI — not attempted.

### RAM relief v2 (Windows)

`EmptyWorkingSet` moves pages to the standby list; the process faults them back
in if it needs them. It is a trim, not a cache purge, and the agent treats it
as such:

| level | what it trims | budget |
|---|---|---|
| L1 | processes above `min_process_mb` (300 MB default) | 24 processes / 1.5 GB |
| L2 | also processes above `deep_process_mb` (100 MB), used only when L1 did not relieve the pressure | 4 GB |

Rules: the foreground window's process is never trimmed, the protected list
holds Windows core processes, the current process is never trimmed, there is a
120 s cooldown, and after one pass the agent stays quiet until available memory
recovers above `release_pct` (16 %) — otherwise it would trim in a loop.

Trigger: available memory below `min_avail_pct` (10 %) **or** commit charge at
or above `commit_pct` (92 %).

### Verified on the reference machine

| capability | verified | note |
|---|---|---|
| scheme creation/activation | yes | unique GUID, name `system-optimizer *`, active scheme confirmed |
| CPU tuning AC/DC | yes | values read back with `powercfg /qh` |
| game watcher + priority | yes | test process `cs2.exe`, High → Normal on restore |
| thermal guard (read) | yes | trip/clear not forced with artificial heat |
| battery cap | yes | performance capped on battery, saver under 30 % |
| auto boost | code path only | no long sustained-load run |
| RAM relief | code path only | 32 GB machine, free RAM never crossed the threshold |
| GPU detection/telemetry | yes | RTX 4070 via `nvidia-smi` |
| GPU power/clock control | refused by driver | reported as unavailable |
| install/uninstall cycle | yes | clean, no task, no process, no leftover scheme |
| dry-run | yes | changes nothing |
| `-Restore` | yes | original scheme active, agent schemes deleted, priority restored |

Not verified anywhere: other Windows versions, AC-powered runs (the reference
machine was on battery for most tests), Pester on Windows PowerShell 5.1 (CI
syntax-checks 5.1; tests run on pwsh 7).

## Usage

```powershell
cd windows

.\agent.ps1 -Once -DryRun          # decide, change nothing
.\agent.ps1 -Once                  # one real tick, then restore
.\agent.ps1 -Profile performance -Once -Keep
.\agent.ps1 -Restore               # original scheme, priorities and GPU limits back
.\install.ps1                      # scheduled task at logon, hidden window
.\install.ps1 -Uninstall
```

No admin is required for profiles, watcher, guard, priority or RAM relief.
Admin is required only for optional `nvidia-smi` control; the installer
requests `RunLevel Highest` only when the shell is already elevated.

## Adding another machine

1. Copy `windows/machines/omen-17-cm2.json` to `windows/machines/<your-pc>.json`.
2. Set `match.model` and `match.cpu` wildcards (CIM `Win32_ComputerSystem.Model`
   and `Win32_Processor.Name`).
3. Adjust `thermal.limit_c/recover_c`, `power.tuning.*`, `watch`, `auto`,
   `ram_relief` and `gpu`.
4. Check `.\agent.ps1 -Once -DryRun` — the log must contain
   `profile: machine profile '<your-pc>' matched`.
5. No match means safe defaults; nothing breaks, the log says so.

## Known limits

1. No PL1/PL2: Intel does not expose it; the OEM tool does, through its own driver.
2. No GPU power limit on most laptops: the driver rejects it (reported, not faked).
3. `drop_caches` does not exist; working-set trimming is a different operation and is named as such.
4. The guard measures an ACPI thermal zone, not CPU package temperature.
5. Localised Windows: decisions use GUIDs, but human-readable `powercfg` output may be translated; the parsers only rely on the GUID and hex indexes.
6. A window of a few seconds exists between writing `agent.pid` and checking it (theoretical PID reuse).
7. `javaw` in the watch list is broad; narrow it per machine with `watch`.
8. A power-limit write is clamped to the driver's reported range before it is attempted.

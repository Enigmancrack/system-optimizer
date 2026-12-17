# system-optimizer

**English** · [Čeština](README.cs.md)

Hardware-aware CPU/RAM profile manager. It watches for games and heavy
workloads, switches the system into a performance profile, keeps a temperature
guard and RAM pressure relief, and reverts everything on exit.

The point of this version is that it **detects the machine first**: a CPU
without EPP, a board without thermal sensors or a laptop on battery gets a
different plan instead of sysfs writes that silently fail.
Automatic mode switches profiles for sustained workloads and uses a configurable
power-saving profile on battery. CPU governor, EPP and frequency targets are
adapted to the options and limits exposed by each hardware policy; manual
profile selection still takes precedence.

```
$ system-optimizerd detect
system-optimizer 4.2 — linux x86_64
  cpu     Intel(R) Core(TM) i5-8350U CPU @ 1.70GHz (GenuineIntel, 8 threads / 4 cores)
  memory  15839 MB RAM, 24145 MB swap
  governor powersave (available: performance powersave)
  profile  performance (recommended)
  governor       yes  performance powersave available
  epp            yes  energy_performance_preference = balance_performance
  thermal        yes  thermal sensors found: guard enabled
  battery        yes  battery present: AC-only rules apply on AC
```

`--json` gives the same data, never translated, for scripts.

## What it notices

Beyond the CPU profile, `detect` reads what decides whether a tweak is even
worth doing and turns the surprises into plain sentences:

```
system  Kali GNU/Linux Rolling / kernel 7.2.15 / systemd
cpu     aes avx2 bmi2 sse4_2 / smt on / hybrid no / numa 1
disk    nvme0n1 931 GB ssd/nvme
advice  transparent hugepages = always: measurable latency spikes in some games
advice  gamemoderun not installed: it already does governor + priority per game
```

Distro and kernel, init system, CPU features (AVX2/AVX-512/SMT, hybrid P+E
cores), NUMA nodes, transparent hugepages, zswap, storage type and size per
disk, and whether `gamemoderun`/`thermald` are installed. Every fact is also in
`--json`.

## Features

| feature | what it does | requires |
|---|---|---|
| profiles | `eco` / `normal` / `performance`: CPU governor, EPP, boost, PCIe/GPU power | cpufreq |
| watchers | detects running games (Steam, Minecraft, …) and holds `performance` while they run | procfs |
| temperature guard | above the limit falls back to `normal`, returns at the lower threshold | thermal sensors |
| RAM relief v2 | tiered under pressure: pagecache → slab+compact → `cgroup memory.reclaim`, with hysteresis so it cannot loop | ≥2 GB RAM |
| GPU control | detects Intel/AMD/NVIDIA, reads temp/util/clocks/power; applies the profile where the driver allows it (i915 clamp, amdgpu DPM, optional NVIDIA power limit), restores on stop | a DRM card |
| baseline sysctl | applies a small tuning set and reverts it on stop | procfs |
| snapshot/restore | every written value is remembered and restored on stop | — |
| hardware profile | `detect --json` for scripts, `detect` for humans | — |
| MCP wing | reports agent-spawned MCP servers and terminates the ones nothing owns (`so mcp`, see [docs/MCP-WING.md](docs/MCP-WING.md)) | procfs |
| LSP wing | language servers per project (rust-analyzer, clangd, tsserver, …), RSS per project, reaps orphans and idle duplicates (`so lsp`) | procfs |
| Obsidian wing | lowers Obsidian's priority while it is in the background, restores it on focus; reporting only, never kills or trims (`so obsidian`) | procfs, X11 for focus |
| read-only diagnostics | `so security`, `so health`, `so alerts`, `so doctor`: firewall/AppArmor/updates, disk/temperature/memory/failed units, recent kernel I/O errors and repeated service crashes with severity and actionable advice; missing tools or privileges report unknown, never raw logs | procfs, sysfs, optional `ufw`/`nft`/`iptables`/`systemctl`/`journalctl` |
| monitor | daemon detects new kernel I/O errors and repeated service crashes on an adaptive interval and can send deduplicated critical Telegram alerts within the telemetry budget | `journalctl`/`systemctl`, opt-in Telegram token |

## Install

| Way | Command |
|---|---|
| Debian / Ubuntu | `packaging/deb/build-deb.sh && sudo apt install ./build/system-optimizer_*.deb` |
| Arch | `cd packaging/aur && makepkg -si` |
| From source | `cargo build --release && sudo ./install.sh` |

`install.sh` builds the daemon, installs the CLI (`so`), the config and the
systemd unit, then enables the service. The daemon must run as root because it
writes to sysfs.

## Diagnostics and monitoring

Four read-only CLI commands inspect the machine without changing anything. Each probe is
bounded by a 5 s timeout and exits 0 even when a tool or permission is missing; such checks
report `NEZNÁMÉ` (unknown) instead of guessing. Output never includes raw logs.

```bash
so security   # firewall (ufw/nft/iptables), AppArmor, pending updates
so health     # disk /, CPU temperature, memory, failed units, kernel I/O errors
so alerts     # recent kernel I/O errors and repeated crashes, with severity
so doctor     # summary across the three plus concrete advice
```

`so health` and `so alerts` read the daemon's `status.json` and fall back to `/proc/meminfo`
or sysfs when the daemon is not running. Severity is shown as `KRITICKÉ`, `VAROVÁNÍ`,
`V POŘÁDKU` or `NEZNÁMÉ`.

The daemon runs a cheap read-only monitor on its tick (`[monitor]` in `config.conf`):
`journalctl -k -p err` for new kernel I/O errors in the last `window_s` seconds and
`systemctl show --type=service -p Id,NRestarts,ActiveState` for services whose `NRestarts`
reaches `crash_threshold`. The scan runs in a single background job (`so-monitor`), so a
tick starts at most one scan and only collects a finished result non-blockingly; while a
scan is in flight the regular telemetry sample is skipped. The scan is shell-free, bounded,
and stores only counts and issue keys — no raw log text. The interval starts at
`interval_s` (30 s by default) and backs off by doubling up to `max_interval_s` (300 s),
resetting when something new is found. Its state lives in `runtime_dir/monitor.state`
(mode 0600) and its summary in the status JSON `monitor` field.

Critical findings can be pushed to the same Telegram chat as telemetry (`so telemetry`),
through the shared token and send budget, but only as an explicit opt-in: both
`[telemetry] enabled = 1` and `[monitor] telegram_enabled = 1` are required, and
`telegram_enabled` defaults to `0`. Otherwise the monitor still records state locally and
sends nothing; `status_json` reports the effective `telegram_enabled` value. The same issue
is not alerted twice within `alert_cooldown_s` (1800 s), at most `max_alerts_per_scan` (3)
per scan and `max_alerts_per_hour` (4) per hour. `[monitor]` clamps `interval_s` to 5–3600 s,
`max_interval_s` to 30–86400 s (never below `interval_s`), `crash_threshold` to 2–100,
`window_s` and `alert_cooldown_s` to 60–86400 s, `max_alerts_per_hour` to 1–60 and
`max_alerts_per_scan` to 1–10.

## Quick start (Linux)

```bash
cargo build --release
sudo ./target/release/system-optimizerd --check     # validates the config
sudo ./target/release/system-optimizerd             # runs the daemon
sudo ./install.sh                                   # systemd unit + CLI wrapper
system-optimizer status                             # `so` is the short alias
```

In a terminal, `so` opens the interactive dashboard; `so status` prints a
single snapshot and `so watch` refreshes continuously. The dashboard adapts to
terminal width, and `NO_COLOR=1` disables ANSI colors for readable output and
scripts.

Language of the CLI output is English by default:

```bash
system-optimizerd detect --lang cs      # also: de, es
SO_LANG=de system-optimizerd detect
```

Automatic behavior is configurable in `/etc/system-optimizer/config.conf` under
`[auto]`: `profile` selects the sustained-load profile and `battery_profile`
selects the battery profile (`eco` by default, or `off`). Manual profile
selection takes precedence. Apply edits with `so reload`.

## Windows

`windows/agent.ps1` implements the same policy with what Windows actually has:
an agent-owned power scheme (never a built-in one), per-setting CPU tuning
verified with `powercfg /qh`, a `Get-Process` watcher, a thermal guard from the
thermal-zone perf counter plus `nvidia-smi`, battery caps, auto-boost,
priority snapshot/restore, tiered working-set trimming and GPU detection with
control where the driver allows it.

Verified on one reference machine (HP OMEN 17-cm2xxx, i7-13700HX, RTX 4070):
scheme cycles, AC/DC tuning, watcher, priority restore, battery cap,
install/uninstall and dry-run. On other PCs the behaviour is probe-first and
reported, not assumed — details and the verification matrix live in
[docs/WINDOWS-OMEN.md](docs/WINDOWS-OMEN.md).

```powershell
cd windows
.\agent.ps1 -Once -DryRun      # decide, change nothing
.\agent.ps1 -Once              # one real tick, then put the machine back
.\install.ps1                  # scheduled task at logon, hidden, no admin
```

## Compatibility

| OS | daemon | detection |
|---|---|---|
| Linux | yes (sysfs/sysctl, systemd unit) | yes |
| Windows | yes via `windows/agent.ps1` (power scheme + CPU tuning, watcher, priority, thermal guard, GPU control where the driver allows it, RAM relief v2) | `detect` not ported (the agent reports capabilities itself) |
| macOS | not yet | no |

The tool refuses to pretend: a capability that is missing is reported as `no`
with the reason, and the daemon disables that part instead of writing into a
file that does not exist. See `docs/COMPATIBILITY.md`.

## Verification

```
cargo test --offline   92 passed
bash tests/cli.sh      ok (includes offline security/health/alerts/doctor fixtures)
cargo build --release   ok
system-optimizerd detect --json   valid JSON on this machine
```

Style lints from the original v4 sysfs code are allowed crate-wide for this
release (documented in `src/main.rs`); correctness lints are not.

## Telemetry

On by default since 4.8.0: the daemon spools a small status sample locally and, once a
bot token is present, sends it to your own Telegram chat. A sample carries a 4-digit
machine id, hostname, OS and specs, so one feed read from several machines still says
which box it describes (`so telemetry id`). Delivery is activity-driven — a profile
switch, a thermal trip or a RAM relief goes out at once, a quiet machine only sends the
heartbeat — and capped at 30 messages/hour and 400/day, so a stolen token cannot be used
to spam you. The bot token can be kept out of plaintext with `so telemetry seal`: the
sealed file is machine-bound and never prints the token.

A machine that should stay quiet opts out with `so telemetry off` — the shipped default
is `enabled = 1`, and off means no network, no spool, no file. `so telemetry` shows the
state. The exact field list, the spool location (with `gzip`-packed archive), the token
rules and what is never sent are in [docs/TELEMETRY.md](docs/TELEMETRY.md).

## Licence

MIT. See `LICENSE`.

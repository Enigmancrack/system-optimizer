# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the version numbers
follow [Semantic Versioning](https://semver.org/).

## [4.10.0] — 2026-12-17

### Added

- Read-only diagnostics in `bin/system-optimizer`: `so security` (firewall ufw/nft/iptables,
  AppArmor, pending updates via apt/apt-get/dnf/checkupdates), `so health` (disk `/`, CPU
  temperature, memory, failed systemd units, kernel I/O errors), `so alerts` (recent kernel
  I/O errors and repeated service crashes with severity) and `so doctor` (summary plus
  actionable advice). Probes are bounded by 5 s timeouts, exit 0 when a tool or privilege
  is missing and report `NEZNÁMÉ`; no raw logs are printed. Help and shell completion
  extended.
- Daemon monitor (`src/monitor.rs`, `[monitor]` in `config.conf`): adaptive periodic
  detection of new kernel I/O errors (`journalctl -k -p err -o short-unix`) and repeated
  service crashes (`systemctl show -p Id,NRestarts,ActiveState`), shell-free with bounded
  timeouts and no raw log storage. Scans run in one background job (`so-monitor`); the
  daemon tick starts at most one scan, collects finished results via non-blocking
  `try_recv`, and skips the regular telemetry sample while a scan is in flight. State in
  `runtime_dir/monitor.state` (0600), summary in the status JSON `monitor` field.
- Critical Telegram alerts (`telemetry::send_critical`) reuse the existing opt-in token,
  chat and send budget, and require both `[telemetry] enabled = 1` and the new explicit
  `[monitor] telegram_enabled = 1` (default `0`). Without both, alerts stay local and are
  only recorded in `monitor.state` / `status.json`; `status_json` reports the effective
  `telegram_enabled`. Per-issue cooldown (`alert_cooldown_s`), hourly cap
  (`max_alerts_per_hour`) and per-scan cap (`max_alerts_per_scan`) deduplicate and bound
  them.
- `[monitor]` settings with clamps and defaults: `enabled = 1`, `telegram_enabled = 0`,
  `interval_s = 30`, `max_interval_s = 300`, `crash_threshold = 3`, `window_s = 900`,
  `alert_cooldown_s = 1800`, `max_alerts_per_hour = 4`, `max_alerts_per_scan = 3`;
  `max_interval_s` is always clamped to at least `interval_s`.
- Diagnostics fixes: decimal memory `used_pct` from `status.json` is preserved (with an
  integer fallback when missing), firewall parsing recognizes `nft`/`iptables` inbound
  filters, crash records deduplicate `Main process exited` plus `Failed with result`,
  journal permission errors are detected from the header even on successful reads,
  `so doctor` never reports healthy while any area is unknown, kernel I/O checks are
  scoped to the dmesg ring buffer, and `checkupdates` has a bounded timeout.
- Offline CLI fixture tests for the diagnostics (ok/warn/unknown states, fake sysfs/proc,
  fake nft/iptables, decimal memory, permission fallback, duplicate crash records,
  IO/crash fixtures, doctor advice, no-raw-log assertions) and unit tests for monitor
  parsers, dedup, caps, adaptive interval, background single-flight collection, Telegram
  opt-in gating, config clamps and state roundtrip.

## [4.9.0] — 2026-12-17

### Changed

- Daemon main loop is event-driven: `poll(2)` on the control socket with a tick-deadline
  timeout instead of a 50 ms sleep loop (no idle wakeups).
- Adaptive sampling: light tick every 1000 ms (CPU/temp/RAM/PSI), full `/proc` process scan
  only every 5 s under load / 15 s idle (configurable via `proc_idle_interval_ms`,
  `proc_active_interval_ms`, `proc_activity_pct`). Process scan reads RSS directly from
  `/proc/<pid>/stat` and caches cmdline/name per PID.
- Auto-boost detects single-thread load from cheap `/proc/stat` `max_core_pct` (proc scan
  no longer drives boost entry).

## [4.8.0] — 2026-12-14

### Changed

- Telemetry ships **enabled by default**: the `[telemetry]` block in `config/config.conf`
  and the compiled defaults both say `enabled = 1`, so a freshly installed machine with a
  bot token starts reporting without an extra step. A machine that should stay quiet opts
  out with `so telemetry off` (which keeps every comment and the rest of the section
  intact); `enabled = 0` still means no curl, no spool file, no directory. Documentation
  now leads with the opt-out instead of the opt-in.

## [4.7.0] — 2026-12-14

### Added

- The Telegram report is graphical instead of a wall of numbers: `█░` gauges for CPU and
  memory, a `▁▂▃▄▅▆▇█` sparkline of the last eight CPU samples from the archive, a `TOP`
  leaderboard with bars scaled to the busiest process, and a temperature face
  (🟢/🟡/🔴 at 65 °C and 80 °C). Sections are bold headings rendered with
  `parse_mode=HTML`, and the message stays under 3900 characters.
- `so telemetry show` prints the newest sample as the rendered report followed by pretty
  JSON, so a terminal shows what the chat received.
- The archive keeps itself small and readable: after 200 samples, or as soon as a file is
  no longer today's, it is packed to `archive/<date>-NN.jsonl.gz` (via `gzip -9`), so a
  month of reports is a couple of files. Archive files are 0644 and the directory 0755 —
  they carry no secrets and are meant to be read locally.

## [4.6.1] — 2026-12-14

### Fixed

- The delivery archive is named by date (`archive/2026-12-14.jsonl`) instead of a raw
  day counter (`day-20801.jsonl`), so a spool directory can be read without arithmetic.
- `docs/TELEMETRY.md` is the full reference again: key table, sample shape, identity,
  activity, spool layout, sealing, transport, budget and commands.

## [4.6.0] — 2026-12-14

### Added

- Opt-in Telegram telemetry. The daemon spools a periodic status sample (profile and
  its reason, auto state, CPU/GPU/memory numbers, thermal guard, RAM relief, wing
  counters, fired watcher rules, top consumers, config summary) under
  `~/.local/state/system-optimizer/telemetry` and, only when `[telemetry] enabled = 1`,
  sends it to the operator's own chat with `curl`. Off by default — no network calls
  and no spool files unless enabled. The bot token and chat id come from a 0600 file
  outside the repository (`token_file`, default
  `~/.config/system-optimizer/telemetry.env`) and are never logged or sent. New
  `so telemetry` subcommand: `status`, `show`, `tail`, `flush`, `test`, `on`, `off`,
  `export <path>`, `id [--regen]`, `seal`, `unseal --check`. See `docs/TELEMETRY.md`.
- Every telemetry sample carries a 4-digit machine id, hostname, OS, kernel and
  CPU/RAM/GPU specs, so one feed from several machines stays attributable.
- Delivery is activity-driven: profile change, thermal trip/clear, RAM level change
  and watcher holds are sent immediately (coalesced by `event_min_gap_s`), the
  `interval_s` heartbeat only covers quiet machines.
- Send budget of 30 messages/hour and 400/day, Telegram `429` `retry_after` honoured,
  `401`/`403` stops retrying; `so telemetry test` is limited to once a minute.
- The Telegram message is a short human-readable report, not raw JSON: header with
  version/host/machine id, then date · profile (reason) · auto state · uptime, and
  aligned CPU / RAM / HW / OS / TOP / CONF / AKCE blocks under 3900 characters.
- The send budget is enforced on the delivery path itself: a full hourly or daily
  window stops flushing, keeps the samples queued and reports
  `rozpočet vyčerpán (X/h · Y/den)`; nothing is dropped.
- `so telemetry seal` stores the bot token obfuscated and machine-bound
  (`~/.config/system-optimizer/telemetry.sealed`); the token is passed to curl on
  stdin, scrubbed from every message and never printed by any subcommand.

## [4.5.3] — 2026-12-03

### Added

- `so status` shows the CPU frequency as **current / hardware maximum**
  (`0.65/3.60 GHz`) instead of average/current, which read like a 0.8 GHz cap.
  When the active profile lowers `scaling_max_freq`, the reduced ceiling is
  printed next to it (`(strop 2.30)`), so a deliberate limit is not mistaken for
  the CPU's capability.
- `status.json.cpu` gains `hw_max_mhz`, `hw_min_mhz` and `limit_mhz`
  (`cpuinfo_max_freq` / `cpuinfo_min_freq` / `scaling_max_freq`).

---

## [4.5.2] — 2026-12-03

### Fixed

- RAM relief reported a negative "freed" amount right after `drop_caches`,
  because `MemAvailable` drops for a few milliseconds before the kernel
  recomputes it. The measurement now waits 300 ms and never reports below zero.

---

## [4.5.1] — 2026-12-03

### Fixed

- Obsidian wing matched on the command line, so `so obsidian` and the shell
  that ran it were detected as Obsidian and would have been reniced. Detection
  now uses the process name (`comm`) only; a unit test pins the distinction.

---

## [4.5.0] — 2026-12-03

### Added

- **LSP wing** (`src/lsp.rs`, `[lsp]`, `so lsp [now|on|off]`): language servers
  (rust-analyzer, clangd, basedpyright, tsserver, gopls, …) grouped by server
  type **and project** (`/proc/<pid>/cwd`), RSS per project in `so lsp` and
  `status.json.lsp`.
  - `policy = orphans` (default): terminates only servers whose ancestor chain
    no longer contains a live editor/agent (`opencode`, `code`, `zed`, `nvim`,
    `idea`, …). A wrapper and its child are one server.
  - `policy = duplicates`: additionally trims idle extras above
    `keep_per_project`, using CPU delta since the previous scan.
  - The wing activates itself only when servers are detected; with none running
    it reports `processes: 0` and does nothing.
- **Obsidian wing** (`src/obsidian.rs`, `[obsidian]`, `so obsidian
  [on|off|now|restore]`): lowers the nice value (+10 default) of Obsidian while
  it is in the background and idle, restores it on focus or activity. No kill,
  no working-set trim — an Electron renderer that must be re-read from disk
  stutters. Foreground detection through `xdotool`/`xprop`
  (`_NET_ACTIVE_WINDOW`), CPU-delta fallback; without any focus information the
  wing does nothing instead of guessing. Priorities are restored on
  `obsidian off`, `obsidian restore` and daemon stop.
  - Activates itself only when Obsidian is running; `detected: false` otherwise.
- `so status` shows an `LSP` line when servers run and an `OBS` line when
  Obsidian is detected; the menu gained `p` (LSP) and `o` (Obsidian).
- 15 new unit tests (50 total): orphan/duplicate planning per project, project
  grouping, wrapper dedupe, idle detection for both wings, restore paths.

### Changed

- `mcp.rs` process helpers (`stat_fields`, `rss_kb`, `cmdline`, `ancestors`)
  are `pub(crate)` and shared by the new wings instead of duplicated.
- Config parser accepts `[lsp]` and `[obsidian]`; unknown keys stay ignored.

---

## [4.4.0] — 2026-12-03

### Added

- **Windows agent rewrite** (`windows/agent.ps1`, 197 → ~1350 lines) — the
  version verified on the HP OMEN 17-cm2xxx reference machine:
  - agent-owned power schemes (`powercfg /duplicatescheme` + `/changename`),
    never a built-in scheme; GUID tracked in `state.json` and deleted on restore;
  - CPU tuning `PROCTHROTTLEMIN/MAX`, `PERFBOOSTMODE`, `SYSCOOLPOL` for AC and
    DC, verified by reading the values back with `powercfg /qh`;
  - three-source CPU temperature chain (thermal-zone perf class → perf counter →
    ACPI WMI) and `nvidia-smi` for the GPU, guard at 90/82 °C with hysteresis;
  - battery logic (`BatteryStatus.PowerOnline`), performance capped on battery,
    `saver` under 30 %, `-AllowPerformanceOnBattery` to opt out;
  - auto-boost state machine with the Linux enter/exit/hold/cooldown semantics;
  - priority snapshot/restore, `agent.pid` + `stop.flag` graceful stop;
  - log rotation at 1 MB, JSON status with capabilities and reasons;
  - `-Once` leaves the machine as it found it unless `-Keep`, `-Restore` undoes
    schemes, priorities and GPU limits.
- **GPU detection and control** on both platforms (`src/gpu.rs`):
  - Linux: every `/sys/class/drm/card*` (Intel i915/xe clamp, AMD amdgpu DPM
    level, runtime PM), telemetry from hwmon/`gpu_busy_percent`/`pp_dpm_sclk`;
    optional `nvidia-smi -pl`/`-lgc` behind config; snapshot/restore.
  - Windows: all adapters via `Win32_VideoController` + `nvidia-smi`; power
    limit and clock lock only when elevated and accepted by the driver, power
    limit verified by read-back, clock lock marked unverified.
  - `status.json` gains `gpu.cards[]` and `gpu.nvidia`, keeping the legacy
    `cur_mhz`/`min_mhz`/`max_mhz` keys the CLI reads.
- **RAM relief v2** on both platforms:
  - Linux (`src/ram.rs`): ladder L1 pagecache → L2 slab+compact → L3
    `memory.reclaim` on the three biggest user cgroups (budgeted, own cgroup
    skipped), `SO_SYSFS_ROOT`/`SO_CGROUP_ROOT` test roots, hysteresis latch,
    escalation after repeated weak passes.
  - Windows: L1/L2 `EmptyWorkingSet` with process and byte budgets, foreground
    process and protected list excluded, commit-charge trigger, hysteresis.
  - `so ram` shows the level, hysteresis, budget and cumulative freed MB.

### Changed

- `socket_group` and `disk_device` are no longer hardcoded to the author's
  machine: `auto` resolves to the invoking user's primary group and the block
  device behind `/` (`nvme0n1p2` → `nvme0n1`); empty `disk_device` disables IO
  metrics instead of measuring `sda` on a machine that has no `sda`.
- `windows/install.ps1`: `-DryRun`/`-NoTest`, `RunLevel Highest` only from an
  elevated shell, graceful stop (30 s, then that PID only), uninstall calls
  `agent.ps1 -Restore`.
- Windows CI: matrix `windows-latest` + `windows-2022`, parser check in Windows
  PowerShell 5.1, machine-profile JSON validation, Pester run and
  `install.ps1 -NoTest -DryRun` instead of a real scheme switch.

---

## [4.3.0] — 2026-12-03

### Added

- **MCP wing** (`src/mcp.rs`, `[mcp]` config section, `so mcp [now|on|off]`):
  reports MCP servers spawned by coding agents, keeps a per-name RSS total in
  `status.json`, and terminates servers nothing owns any more.
  - `policy = orphans` (default) only touches processes whose ancestry no longer
    contains a live engine — a wrapper chain (`npx` → `sh` → `node`) is walked up to
    12 levels, so live servers are never mistaken for orphans.
  - `policy = duplicates` additionally trims idle extras, using **CPU delta since
    the previous scan** rather than cumulative CPU time, and never touches a process
    that used CPU in that window.
  - A wrapper and its child are treated as one logical server.
  - `MCP` line in `so status`, block in `status.json`, `so mcp` / `so mcp now` /
    `so mcp on|off`, `patterns` list editable without a rebuild.
  - 7 unit tests for the planner (`plan()` is pure: it takes the process table,
    engine pids, previous CPU counters and an ancestor map).

### Changed

- Clippy clean under `-D warnings` on current stable: fixed `manual_checked_division`
  in `daemon.rs` and `manual_checked_division`, `manual_is_multiple_of` and
  `manual_pattern_char_comparison` in `sampler.rs`.
- Test suite grew from 8 to 21 tests.

### Documentation

- `docs/MCP-WING.md`: what the wing does, both policies, safety rules, configuration
  and the exported JSON.
- `README.md` / `README.cs.md`: feature-table row and pointer to the new document.

## [4.2.0]

Baseline: profiles, watchers, temperature guard, RAM relief, baseline sysctl,
snapshot/restore, hardware detection, i18n.

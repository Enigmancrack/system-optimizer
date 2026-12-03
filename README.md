# system-optimizer

**English** · [Čeština](README.cs.md)

Hardware-aware CPU/RAM profile manager. It watches for games and heavy
workloads, switches the system into a performance profile, keeps a temperature
guard and RAM pressure relief, and reverts everything on exit.

The point of this version is that it **detects the machine first**: a CPU
without EPP, a board without thermal sensors or a laptop on battery gets a
different plan instead of sysfs writes that silently fail.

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
| RAM relief | frees clean page cache and compacts memory when free RAM or PSI crosses the line | ≥2 GB RAM |
| baseline sysctl | applies a small tuning set and reverts it on stop | procfs |
| snapshot/restore | every written value is remembered and restored on stop | — |
| hardware profile | `detect --json` for scripts, `detect` for humans | — |
| MCP wing | reports agent-spawned MCP servers and terminates the ones nothing owns (`so mcp`, see [docs/MCP-WING.md](docs/MCP-WING.md)) | procfs |

## Install

| Way | Command |
|---|---|
| Debian / Ubuntu | `packaging/deb/build-deb.sh && sudo apt install ./build/system-optimizer_*.deb` |
| Arch | `cd packaging/aur && makepkg -si` |
| From source | `cargo build --release && sudo ./install.sh` |

`install.sh` builds the daemon, installs the CLI (`so`), the config and the
systemd unit, then enables the service. The daemon must run as root because it
writes to sysfs.

## Quick start (Linux)

```bash
cargo build --release
sudo ./target/release/system-optimizerd --check     # validates the config
sudo ./target/release/system-optimizerd             # runs the daemon
sudo ./install.sh                                   # systemd unit + CLI wrapper
system-optimizer status                             # `so` is the short alias
```

Language of the CLI output is English by default:

```bash
system-optimizerd detect --lang cs      # also: de, es
SO_LANG=de system-optimizerd detect
```

> **Windows disclaimer.** The PowerShell agent (`windows/agent.ps1`) has never
> been executed on a real Windows machine — it parses, and CI runs
> install/uninstall, but the actual behaviour is unverified. Run
> `powershell -File agent.ps1 -Once` first and read the output. The Linux
> daemon is the tested path.

## Compatibility

| OS | daemon | detection |
|---|---|---|
| Linux | yes (sysfs/sysctl, systemd unit) | yes |
| Windows | **yes** via `windows/agent.ps1` (power scheme, watcher, priority, temp guard; no RAM relief) | no (returns `unsupported`, never guesses) |
| macOS | not yet | no |

The tool refuses to pretend: a capability that is missing is reported as `no`
with the reason, and the daemon disables that part instead of writing into a
file that does not exist. See `docs/COMPATIBILITY.md`.

## Verification

```
cargo test           14 passed
cargo build --release   ok
system-optimizerd detect --json   valid JSON on this machine
```

Style lints from the original v4 sysfs code are allowed crate-wide for this
release (documented in `src/main.rs`); correctness lints are not.

## Licence

MIT. See `LICENSE`.

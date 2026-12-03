# MCP wing

`system-optimizerd` can watch the MCP (Model Context Protocol) servers that coding
agents spawn, report their memory, and clean up the ones nothing owns any more.

It is **off by nothing else**: the wing never touches CPU profiles, governors,
sysfs or systemd. It reads `/proc` and sends `SIGTERM` — that is the whole surface.

## Why it exists

Every agent run spawns its own set of MCP servers (`playwright-mcp`, `scrapling`,
`context7-mcp`, …). When the run ends or the agent restarts, those servers can stay
resident, idle, holding hundreds of megabytes. On a laptop with 16 GB and a swap
file, that is the difference between a quiet machine and one that swaps.

## Policies

| policy | what it kills | when to use |
|---|---|---|
| `orphans` **(default)** | only servers whose ancestry contains no live `opencode serve` process | always; a process without an engine has no stdio peer and is useless |
| `duplicates` | additionally trims idle extras beyond `keep_per_name` per name | when you deliberately want one instance per name |

Safety rules that hold in **both** policies:

* a process is never killed if any ancestor (up to 12 levels) is a live engine —
  MCP servers are started through wrappers (`npx` → `sh` → `node`), so checking only
  the immediate parent would mark live servers as orphans;
* a wrapper and its child count as **one** logical server, never as duplicates;
* `pid <= 1` and the daemon's own pid are never touched;
* in `duplicates`, idleness is measured as **CPU ticks since the previous scan**
  (not cumulative since start), so a server that worked an hour ago is still
  eligible while one that is working right now never is.

## Configuration

```ini
[mcp]
enabled = 1
policy = orphans            # orphans | duplicates
interval_s = 120
keep_per_name = 1
idle_ticks_max = 100        # 1 s of CPU between two scans
pause_in_performance = 0    # 1 = do nothing while the machine is in TURBO
patterns = playwright-mcp, scrapling, context7-mcp, crawl4ai_server
```

`patterns` are case-insensitive substrings matched against
`/proc/<pid>/cmdline`. Adding a new MCP server means adding a name here — no code
change, no rebuild.

## Commands

```bash
so mcp            # state: processes, groups, orphans, memory, total killed
so mcp now        # clean up immediately (ignores the interval)
so mcp on|off     # enable/disable at runtime (memory only, reverts on reload)
```

`so status` prints a one-line summary when any MCP process is running:

```
MCP   3 procesů / 2 skupin · 0 osiřelých · 101 MB
```

The full block is exported in `status.json` (`so json`):

```json
{"enabled": true, "paused": false, "policy": "orphans", "interval_s": 120,
 "keep_per_name": 1, "processes": 3, "groups": 2, "orphans": 0, "rss_mb": 101,
 "runs": 1, "killed_total": 1, "freed_mb_total": 25,
 "last_run_ts": 1796286375, "last_reason": "…", "patterns": 6}
```

## What it does not do

* It does not restart anything. If an agent loses its MCP servers, only an agent
  restart brings them back — a stdio MCP server cannot be reattached.
* It does not manage MCP servers that run as their own systemd units; those have a
  lifecycle of their own.
* `so mcp on|off` is a runtime switch; the configuration file stays the source of
  truth after `so reload`.

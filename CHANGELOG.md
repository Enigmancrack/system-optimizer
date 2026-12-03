# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the version numbers
follow [Semantic Versioning](https://semver.org/).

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

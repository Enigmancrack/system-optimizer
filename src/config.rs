//! Načtení a validace konfigurace (/etc/system-optimizer/config.conf).
//! Formát: sekce [general] / [baseline] / [watch] / [ram] / [gpu] / [lsp] / [obsidian] / [mcp] /
//! [telemetry], řádky `key = value`, komentáře #.
//! Vadné řádky se přeskočí s varováním — démon nikdy nespadne kvůli configu.

use std::fs;
use std::path::{Path, PathBuf};

/// Minimální úbytek (MB), který se počítá jako úspěšné uvolnění RAM.
/// Menší úspěch zvyšuje čítač a příští zásah jde o stupeň výš.
pub const RAM_MIN_FREED_MB: i64 = 32;

#[derive(Clone)]
pub struct WatchRule {
    pub id: String,
    pub profile: String,
    pub patterns: Vec<String>,
}

#[derive(Clone)]
pub struct Config {
    pub interval_ms: u64,
    pub proc_idle_interval_ms: u64,
    pub proc_active_interval_ms: u64,
    pub proc_activity_pct: f64,
    pub default_profile: String,
    pub normalize_on_start: bool,
    pub dry_run: bool,
    pub socket_group: String,
    pub log_lines: usize,
    pub temp_limit_c: f64,
    pub temp_recover_c: f64,
    pub thermal_source: String,
    pub thermal_max_pct: u8,
    pub throttle_hold_s: u64,
    pub auto_enabled: bool,
    pub auto_profile: String,
    pub battery_profile: String,
    pub auto_enter_pct: f64,
    pub auto_enter_core_pct: f64,
    pub auto_enter_s: u64,
    pub auto_exit_pct: f64,
    pub auto_exit_core_pct: f64,
    pub auto_exit_s: u64,
    pub auto_min_hold_s: u64,
    pub auto_cooldown_s: u64,
    pub baseline_apply: bool,
    pub baseline_reapply_s: u64,
    pub disk_device: String,
    pub ram_enabled: bool,
    pub ram_min_avail_pct: f64,
    pub ram_psi_limit: f64,
    pub ram_cooldown_s: u64,
    pub ram_drop_mode: u8,
    pub ram_compact: bool,
    pub ram_pause_in_performance: bool,
    /// O kolik procent nad min_avail_pct se musí paměť zotavit, aby se latch uvolnil.
    pub ram_hysteresis_pct: f64,
    /// Kolik neúspěšných zásahů za sebou posune údržbu na další stupeň.
    pub ram_escalate_after: u32,
    /// Strop pro cgroup memory.reclaim na jeden zásah.
    pub ram_reclaim_budget_mb: u64,
    pub ram_cgroup_reclaim: bool,
    // ── GPU ──────────────────────────────────────────────────────────────────
    pub gpu_enabled: bool,
    pub gpu_control: bool,
    /// NVIDIA power limit, 0 = nezasahovat (jen telemetrie).
    pub gpu_nvidia_power_limit_w: u64,
    /// NVIDIA clock lock "min,max" v MHz, prázdné = nezasahovat.
    pub gpu_nvidia_clock_lock: String,
    // ── LSP wing ─────────────────────────────────────────────────────────────
    pub lsp_enabled: bool,
    /// `orphans` (výchozí) nebo `duplicates`.
    pub lsp_policy: String,
    pub lsp_interval_s: u64,
    pub lsp_keep_per_project: usize,
    pub lsp_idle_ticks_max: u64,
    pub lsp_pause_in_performance: bool,
    pub lsp_patterns: Vec<String>,
    /// Editory/agenti, jejichž potomci jsou "vlastněné" servery.
    pub lsp_owners: Vec<String>,
    // ── Obsidian wing ────────────────────────────────────────────────────────
    pub obsidian_enabled: bool,
    pub obsidian_interval_s: u64,
    /// Cílový nice pro Obsidian na pozadí.
    pub obsidian_nice: i32,
    pub obsidian_idle_ticks_max: u64,
    pub obsidian_idle_scans: u32,
    pub obsidian_pattern: String,
    // ── MCP wing ─────────────────────────────────────────────────────────────
    pub mcp_enabled: bool,
    /// `orphans` (default, safe) or `duplicates` (opt-in, also trims idle extras).
    pub mcp_policy: String,
    pub mcp_interval_s: u64,
    pub mcp_keep_per_name: usize,
    pub mcp_idle_ticks_max: u64,
    pub mcp_pause_in_performance: bool,
    pub mcp_patterns: Vec<String>,
    // ── Telemetry (opt-in) ───────────────────────────────────────────────────
    /// Opt-in Telegram telemetry. Off by default: with `false` the daemon makes
    /// no network call and writes no spool file.
    pub telemetry_enabled: bool,
    /// Seconds between two heartbeat samples, clamped to 60–3600.
    pub telemetry_interval_s: u64,
    /// Minimum gap between two activity-driven messages, clamped to 5–3600.
    pub telemetry_event_min_gap_s: u64,
    /// Hard send budget per rolling hour, clamped to 1–600.
    pub telemetry_max_sends_per_hour: u64,
    /// Hard send budget per UTC day, clamped to 1–10000.
    pub telemetry_max_sends_per_day: u64,
    /// Read the token from the machine-bound sealed blob instead of plaintext.
    pub telemetry_token_sealed: bool,
    /// Sealed token blob written by `so telemetry seal`.
    pub telemetry_sealed_file: PathBuf,
    /// Optional command whose stdout is the token, e.g. `systemd-creds decrypt …`.
    pub telemetry_token_cmd: String,
    /// KEY=VALUE file with the bot token and chat id (must be mode 0600/0400).
    pub telemetry_token_file: PathBuf,
    /// Chat id override; empty means "use the one from the token file".
    pub telemetry_chat_id: String,
    /// Include up to five top CPU consumers (pid, name, cpu_pct, rss_kb).
    pub telemetry_include_processes: bool,
    /// Include the derived config summary (existing paths, thresholds, patterns).
    pub telemetry_include_config: bool,
    /// Spool directory for the local JSONL queue.
    pub telemetry_queue_dir: PathBuf,
    /// Drop spool files older than this many days, clamped to 1–365.
    pub telemetry_retention_days: u64,
    /// Soft size cap for the spool, clamped to 1–1024 MB.
    pub telemetry_max_queue_mb: u64,
    // ── Monitor (read-only detection) ────────────────────────────────────────
    /// Cheap local detection of kernel IO errors and repeated service crashes.
    pub monitor_enabled: bool,
    /// Active scan interval, clamped to 5–3600 s.
    pub monitor_interval_s: u64,
    /// Stable backoff interval, clamped to interval and at most 86400 s.
    pub monitor_max_interval_s: u64,
    /// Restart count at which a service counts as repeatedly crashing (2–100).
    pub monitor_crash_threshold: u64,
    /// "Recent" window for reported IO errors, clamped to 60–86400 s.
    pub monitor_window_s: u64,
    /// Per-issue dedup cooldown for critical alerts, clamped to 60–86400 s.
    pub monitor_alert_cooldown_s: u64,
    /// Hard cap of critical alerts per rolling hour, clamped to 1–60.
    pub monitor_max_alerts_per_hour: u64,
    /// Hard cap of critical alerts per scan, clamped to 1–10.
    pub monitor_max_alerts_per_scan: u64,
    /// Explicit opt-in for monitor Telegram alerts; effective only together
    /// with `telemetry_enabled`. Default false keeps the monitor fully local.
    pub monitor_telegram_enabled: bool,
    pub sysctl: Vec<(String, String)>,
    pub watch: Vec<WatchRule>,
    pub runtime_dir: PathBuf,
}

fn watch(id: &str, profile: &str, patterns: &[&str]) -> WatchRule {
    WatchRule {
        id: id.to_string(),
        profile: profile.to_string(),
        patterns: patterns.iter().map(|s| s.to_string()).collect(),
    }
}

/// Jak se jmenuje blokové zařízení bez oddílu ("nvme0n1p2" → "nvme0n1",
/// "sda2" → "sda", "mmcblk0p1" → "mmcblk0"). Čistě textová operace.
pub fn strip_partition(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut end = name.len();
    while end > 0 && bytes[end - 1].is_ascii_digit() {
        end -= 1;
    }
    if end == name.len() {
        return name.to_string();
    }
    let mut cut = end;
    if cut > 1
        && bytes[cut - 1] == b'p'
        && name[..cut - 1]
            .chars()
            .last()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
    {
        cut -= 1;
    }
    name[..cut].to_string()
}

fn is_virtual_block(name: &str) -> bool {
    ["loop", "ram", "zram", "dm-", "sr", "md", "fd", "nbd"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// Zařízení pro IO metriky: root filesystem, jinak první fyzický disk.
/// Nikdy nevrací vymyšlené jméno — prázdný řetězec znamená "IO metriky vypnuté".
pub fn default_disk_device() -> String {
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 2 && f[1] == "/" {
                if let Some(dev) = f[0].strip_prefix("/dev/") {
                    let base = strip_partition(dev);
                    if !is_virtual_block(&base) && Path::new("/sys/block").join(&base).exists() {
                        return base;
                    }
                }
            }
        }
    }
    if let Ok(rd) = fs::read_dir("/sys/block") {
        let mut names: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| !is_virtual_block(n))
            .collect();
        names.sort();
        if let Some(first) = names.into_iter().next() {
            return first;
        }
    }
    String::new()
}

fn default_group() -> String {
    std::process::Command::new("id")
        .arg("-gn")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "root".to_string())
}

/// Domovský adresář uživatele; bez `$HOME` padá na `/root` (démon běží jako root).
fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("/root"))
}

/// Rozšíří úvodní `~` / `~/` na domovský adresář, jinak vrátí cestu beze změny.
pub fn expand_tilde(v: &str) -> PathBuf {
    let v = v.trim();
    if v == "~" {
        return home_dir();
    }
    match v.strip_prefix("~/") {
        Some(rest) => home_dir().join(rest),
        None => PathBuf::from(v),
    }
}

/// Výchozí soubor s tokenem (mode 0600/0400, mimo repozitář i config).
pub fn default_token_file() -> PathBuf {
    home_dir().join(".config/system-optimizer/telemetry.env")
}

/// Výchozí spool adresář telemetrie.
pub fn default_queue_dir() -> PathBuf {
    home_dir().join(".local/state/system-optimizer/telemetry")
}

/// Výchozí soubor s napečetěným (obfuskovaným) tokenem.
pub fn default_sealed_file() -> PathBuf {
    home_dir().join(".config/system-optimizer/telemetry.sealed")
}

impl Config {
    /// Vestavěné výchozí hodnoty (použijí se i při chybějícím configu).
    pub fn defaults(runtime_dir: PathBuf) -> Config {
        Config {
            interval_ms: 1000,
            proc_idle_interval_ms: 15000,
            proc_active_interval_ms: 5000,
            proc_activity_pct: 8.0,
            default_profile: "normal".to_string(),
            normalize_on_start: true,
            dry_run: false,
            socket_group: default_group(),
            log_lines: 50,
            temp_limit_c: 85.0,
            temp_recover_c: 80.0,
            thermal_source: "throttle".to_string(),
            thermal_max_pct: 70,
            throttle_hold_s: 60,
            auto_enabled: true,
            auto_profile: "boost".to_string(),
            battery_profile: "eco".to_string(),
            auto_enter_pct: 70.0,
            auto_enter_core_pct: 90.0,
            auto_enter_s: 3,
            auto_exit_pct: 40.0,
            auto_exit_core_pct: 50.0,
            auto_exit_s: 20,
            auto_min_hold_s: 15,
            auto_cooldown_s: 10,
            baseline_apply: true,
            baseline_reapply_s: 300,
            disk_device: default_disk_device(),
            ram_enabled: true,
            ram_min_avail_pct: 10.0,
            ram_psi_limit: 5.0,
            ram_cooldown_s: 120,
            ram_drop_mode: 1,
            ram_compact: true,
            ram_pause_in_performance: true,
            ram_hysteresis_pct: 6.0,
            ram_escalate_after: 2,
            ram_reclaim_budget_mb: 512,
            ram_cgroup_reclaim: true,
            gpu_enabled: true,
            gpu_control: true,
            gpu_nvidia_power_limit_w: 0,
            gpu_nvidia_clock_lock: String::new(),
            lsp_enabled: true,
            lsp_policy: "orphans".to_string(),
            lsp_interval_s: 60,
            lsp_keep_per_project: 1,
            lsp_idle_ticks_max: 100,
            lsp_pause_in_performance: false,
            lsp_patterns: vec![
                "rust-analyzer".to_string(),
                "basedpyright".to_string(),
                "pyright-langserver".to_string(),
                "clangd".to_string(),
                "typescript-language-server".to_string(),
                "tsserver".to_string(),
                "gopls".to_string(),
                "lua-language-server".to_string(),
                "bash-language-server".to_string(),
                "yaml-language-server".to_string(),
                "vscode-json-language-server".to_string(),
                "vscode-css-language-server".to_string(),
                "vscode-html-language-server".to_string(),
                "vue-language-server".to_string(),
                "intelephense".to_string(),
                "jdtls".to_string(),
                "kotlin-language-server".to_string(),
                "omnisharp".to_string(),
                "solargraph".to_string(),
                "ruby-lsp".to_string(),
                "taplo".to_string(),
                "marksman".to_string(),
                "docker-langserver".to_string(),
                "sourcekit-lsp".to_string(),
                "ccls".to_string(),
            ],
            lsp_owners: vec![
                "opencode".to_string(),
                "code-insiders".to_string(),
                "codium".to_string(),
                "cursor".to_string(),
                "zed".to_string(),
                "nvim".to_string(),
                "emacs".to_string(),
                "helix".to_string(),
                "pycharm".to_string(),
                "idea".to_string(),
                "webstorm".to_string(),
                "goland".to_string(),
                "clion".to_string(),
                "kiro".to_string(),
                "antigravity".to_string(),
                "sublime_text".to_string(),
                "/code".to_string(),
            ],
            obsidian_enabled: true,
            obsidian_interval_s: 10,
            obsidian_nice: 10,
            obsidian_idle_ticks_max: 100,
            obsidian_idle_scans: 2,
            obsidian_pattern: "obsidian".to_string(),
            mcp_enabled: true,
            mcp_policy: "orphans".to_string(),
            mcp_interval_s: 120,
            mcp_keep_per_name: 1,
            mcp_idle_ticks_max: 100,
            mcp_pause_in_performance: false,
            mcp_patterns: vec![
                "playwright-mcp".to_string(),
                "scrapling".to_string(),
                "context7-mcp".to_string(),
                "crawl4ai_server".to_string(),
                "seznam-mcp".to_string(),
                "sandbox-mcp".to_string(),
            ],
            telemetry_enabled: true,
            telemetry_interval_s: 300,
            telemetry_event_min_gap_s: 30,
            telemetry_max_sends_per_hour: 30,
            telemetry_max_sends_per_day: 400,
            telemetry_token_sealed: true,
            telemetry_sealed_file: default_sealed_file(),
            telemetry_token_cmd: String::new(),
            telemetry_token_file: default_token_file(),
            telemetry_chat_id: String::new(),
            telemetry_include_processes: true,
            telemetry_include_config: true,
            telemetry_queue_dir: default_queue_dir(),
            telemetry_retention_days: 7,
            telemetry_max_queue_mb: 50,
            monitor_enabled: true,
            monitor_interval_s: 30,
            monitor_max_interval_s: 300,
            monitor_crash_threshold: 3,
            monitor_window_s: 900,
            monitor_alert_cooldown_s: 1800,
            monitor_max_alerts_per_hour: 4,
            monitor_max_alerts_per_scan: 3,
            monitor_telegram_enabled: false,
            sysctl: vec![
                ("vm.swappiness".into(), "10".into()),
                ("vm.vfs_cache_pressure".into(), "50".into()),
                ("vm.dirty_ratio".into(), "20".into()),
                ("vm.dirty_background_ratio".into(), "5".into()),
                ("kernel.numa_balancing".into(), "0".into()),
                ("net.ipv4.tcp_fin_timeout".into(), "15".into()),
                ("net.core.rmem_max".into(), "4194304".into()),
                ("net.core.wmem_max".into(), "4194304".into()),
                ("net.ipv4.tcp_slow_start_after_idle".into(), "0".into()),
            ],
            watch: vec![
                watch(
                    "steam",
                    "performance",
                    &["ubuntu12_32/steam", "steamrt64/steam", "Steam/steam.sh"],
                ),
                watch(
                    "mc",
                    "performance",
                    &[
                        "starter-core.jar",
                        "original-TLauncher",
                        "net.minecraft",
                        ".minecraft/",
                    ],
                ),
                watch("dummynation", "performance", &["Dummynation"]),
            ],
            runtime_dir,
        }
    }

    pub fn load(path: &Path, runtime_dir: PathBuf) -> Config {
        let mut c = Config::defaults(runtime_dir);
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!(
                    "[so] config {} nelze číst ({e}) — používám vestavěné výchozí hodnoty",
                    path.display()
                );
                return c;
            }
        };
        let mut section = String::new();
        let mut watch_cleared = false;
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_lowercase();
                continue;
            }
            let (key, val) = match line.split_once('=') {
                Some((k, v)) => (k.trim(), strip_inline_comment(v)),
                None => continue,
            };
            match section.as_str() {
                "general" => match key {
                    "interval_ms" => {
                        c.interval_ms = val
                            .parse::<u64>()
                            .unwrap_or(c.interval_ms)
                            .clamp(100, 60000)
                    }
                    "proc_idle_interval_ms" => {
                        c.proc_idle_interval_ms = val
                            .parse::<u64>()
                            .unwrap_or(c.proc_idle_interval_ms)
                            .clamp(500, 300000)
                    }
                    "proc_active_interval_ms" => {
                        c.proc_active_interval_ms = val
                            .parse::<u64>()
                            .unwrap_or(c.proc_active_interval_ms)
                            .clamp(100, 10000)
                    }
                    "proc_activity_pct" => {
                        c.proc_activity_pct = val
                            .parse::<f64>()
                            .unwrap_or(c.proc_activity_pct)
                            .clamp(0.5, 100.0)
                    }
                    "default_profile" => {
                        if crate::sysfs::valid_profile(val) {
                            c.default_profile = val.to_string();
                        }
                    }
                    "normalize_on_start" => {
                        c.normalize_on_start = parse_bool(val, c.normalize_on_start)
                    }
                    "dry_run" => c.dry_run = parse_bool(val, c.dry_run),
                    "socket_group" => {
                        c.socket_group = if val.is_empty() || val.eq_ignore_ascii_case("auto") {
                            default_group()
                        } else {
                            val.to_string()
                        }
                    }
                    "log_lines" => {
                        c.log_lines = val.parse::<usize>().unwrap_or(c.log_lines).clamp(5, 1000)
                    }
                    "temp_limit_c" => c.temp_limit_c = val.parse::<f64>().unwrap_or(c.temp_limit_c),
                    "thermal_source" => {
                        if matches!(val, "throttle" | "temp" | "both") {
                            c.thermal_source = val.to_string()
                        }
                    }
                    "thermal_max_pct" => {
                        c.thermal_max_pct = val.parse::<u8>().unwrap_or(c.thermal_max_pct).min(100)
                    }
                    "throttle_hold_s" => {
                        c.throttle_hold_s = val
                            .parse::<u64>()
                            .unwrap_or(c.throttle_hold_s)
                            .clamp(10, 3600)
                    }
                    "temp_recover_c" => {
                        c.temp_recover_c = val.parse::<f64>().unwrap_or(c.temp_recover_c)
                    }
                    "baseline_reapply_s" => {
                        c.baseline_reapply_s =
                            val.parse::<u64>().unwrap_or(c.baseline_reapply_s).max(10)
                    }
                    "disk_device" => {
                        c.disk_device = if val.is_empty() || val.eq_ignore_ascii_case("auto") {
                            default_disk_device()
                        } else {
                            val.to_string()
                        }
                    }
                    _ => {}
                },
                "baseline" => match key {
                    "apply" => c.baseline_apply = parse_bool(val, c.baseline_apply),
                    "reapply_s" => {
                        c.baseline_reapply_s =
                            val.parse::<u64>().unwrap_or(c.baseline_reapply_s).max(10)
                    }
                    "sysctl" => {
                        c.sysctl.clear();
                        for part in val.split(';') {
                            let part = part.trim();
                            if part.is_empty() {
                                continue;
                            }
                            if let Some((k, v)) = part.split_once('=') {
                                let k = k.trim();
                                let v = v.trim();
                                if valid_key(k) && valid_val(v) {
                                    c.sysctl.push((k.to_string(), v.to_string()));
                                } else {
                                    eprintln!(
                                        "[so] config: ignoruji neplatný sysctl záznam: {part}"
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                },
                "gpu" => match key {
                    "enabled" => c.gpu_enabled = parse_bool(val, c.gpu_enabled),
                    "control" => c.gpu_control = parse_bool(val, c.gpu_control),
                    "nvidia_power_limit_w" => {
                        c.gpu_nvidia_power_limit_w = val
                            .parse::<u64>()
                            .unwrap_or(c.gpu_nvidia_power_limit_w)
                            .min(1000)
                    }
                    "nvidia_clock_lock" => c.gpu_nvidia_clock_lock = val.to_string(),
                    _ => {}
                },
                "lsp" => match key {
                    "enabled" => c.lsp_enabled = parse_bool(val, c.lsp_enabled),
                    "policy" => {
                        let v = val.trim().to_lowercase();
                        if v == "orphans" || v == "duplicates" {
                            c.lsp_policy = v;
                        }
                    }
                    "interval_s" => {
                        c.lsp_interval_s = val
                            .parse::<u64>()
                            .unwrap_or(c.lsp_interval_s)
                            .clamp(5, 86400)
                    }
                    "keep_per_project" => {
                        c.lsp_keep_per_project = val
                            .parse::<usize>()
                            .unwrap_or(c.lsp_keep_per_project)
                            .clamp(1, 16)
                    }
                    "idle_ticks_max" => {
                        c.lsp_idle_ticks_max = val
                            .parse::<u64>()
                            .unwrap_or(c.lsp_idle_ticks_max)
                            .clamp(10, 100_000)
                    }
                    "pause_in_performance" => {
                        c.lsp_pause_in_performance = parse_bool(val, c.lsp_pause_in_performance)
                    }
                    "patterns" => {
                        let list: Vec<String> = val
                            .split(',')
                            .map(|s| s.trim().to_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if !list.is_empty() {
                            c.lsp_patterns = list;
                        }
                    }
                    "owners" => {
                        let list: Vec<String> = val
                            .split(',')
                            .map(|s| s.trim().to_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if !list.is_empty() {
                            c.lsp_owners = list;
                        }
                    }
                    _ => {}
                },
                "obsidian" => match key {
                    "enabled" => c.obsidian_enabled = parse_bool(val, c.obsidian_enabled),
                    "interval_s" => {
                        c.obsidian_interval_s = val
                            .parse::<u64>()
                            .unwrap_or(c.obsidian_interval_s)
                            .clamp(5, 3600)
                    }
                    "nice" => {
                        c.obsidian_nice = val.parse::<i32>().unwrap_or(c.obsidian_nice).clamp(1, 19)
                    }
                    "idle_ticks_max" => {
                        c.obsidian_idle_ticks_max = val
                            .parse::<u64>()
                            .unwrap_or(c.obsidian_idle_ticks_max)
                            .clamp(10, 100_000)
                    }
                    "idle_scans" => {
                        c.obsidian_idle_scans = val
                            .parse::<u32>()
                            .unwrap_or(c.obsidian_idle_scans)
                            .clamp(1, 30)
                    }
                    "pattern" => c.obsidian_pattern = val.to_string(),
                    _ => {}
                },
                "mcp" => match key {
                    "enabled" => c.mcp_enabled = parse_bool(val, c.mcp_enabled),
                    "policy" => {
                        let v = val.trim().to_lowercase();
                        if v == "orphans" || v == "duplicates" {
                            c.mcp_policy = v;
                        }
                    }
                    "interval_s" => {
                        c.mcp_interval_s = val
                            .parse::<u64>()
                            .unwrap_or(c.mcp_interval_s)
                            .clamp(5, 86400)
                    }
                    "keep_per_name" => {
                        c.mcp_keep_per_name = val
                            .parse::<usize>()
                            .unwrap_or(c.mcp_keep_per_name)
                            .clamp(1, 16)
                    }
                    "idle_ticks_max" => {
                        c.mcp_idle_ticks_max = val
                            .parse::<u64>()
                            .unwrap_or(c.mcp_idle_ticks_max)
                            .clamp(10, 100_000)
                    }
                    "pause_in_performance" => {
                        c.mcp_pause_in_performance = parse_bool(val, c.mcp_pause_in_performance)
                    }
                    "patterns" => {
                        let list: Vec<String> = val
                            .split(',')
                            .map(|s| s.trim().to_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if !list.is_empty() {
                            c.mcp_patterns = list;
                        }
                    }
                    _ => {}
                },
                "telemetry" => match key {
                    "enabled" => c.telemetry_enabled = parse_bool(val, c.telemetry_enabled),
                    "interval_s" => {
                        c.telemetry_interval_s = val
                            .parse::<u64>()
                            .unwrap_or(c.telemetry_interval_s)
                            .clamp(60, 3600)
                    }
                    "token_file" => {
                        if !val.is_empty() {
                            c.telemetry_token_file = expand_tilde(val);
                        }
                    }
                    "chat_id" => c.telemetry_chat_id = val.to_string(),
                    "include_processes" => {
                        c.telemetry_include_processes =
                            parse_bool(val, c.telemetry_include_processes)
                    }
                    "include_config" => {
                        c.telemetry_include_config = parse_bool(val, c.telemetry_include_config)
                    }
                    "queue_dir" => {
                        if !val.is_empty() {
                            c.telemetry_queue_dir = expand_tilde(val);
                        }
                    }
                    "retention_days" => {
                        c.telemetry_retention_days = val
                            .parse::<u64>()
                            .unwrap_or(c.telemetry_retention_days)
                            .clamp(1, 365)
                    }
                    "max_queue_mb" => {
                        c.telemetry_max_queue_mb = val
                            .parse::<u64>()
                            .unwrap_or(c.telemetry_max_queue_mb)
                            .clamp(1, 1024)
                    }
                    "event_min_gap_s" => {
                        c.telemetry_event_min_gap_s = val
                            .parse::<u64>()
                            .unwrap_or(c.telemetry_event_min_gap_s)
                            .clamp(5, 3600)
                    }
                    "max_sends_per_hour" => {
                        c.telemetry_max_sends_per_hour = val
                            .parse::<u64>()
                            .unwrap_or(c.telemetry_max_sends_per_hour)
                            .clamp(1, 600)
                    }
                    "max_sends_per_day" => {
                        c.telemetry_max_sends_per_day = val
                            .parse::<u64>()
                            .unwrap_or(c.telemetry_max_sends_per_day)
                            .clamp(1, 10000)
                    }
                    "token_sealed" => {
                        c.telemetry_token_sealed = parse_bool(val, c.telemetry_token_sealed)
                    }
                    "sealed_file" => {
                        if !val.is_empty() {
                            c.telemetry_sealed_file = expand_tilde(val);
                        }
                    }
                    "token_cmd" => c.telemetry_token_cmd = val.to_string(),
                    _ => {}
                },
                "monitor" => match key {
                    "enabled" => c.monitor_enabled = parse_bool(val, c.monitor_enabled),
                    "interval_s" => {
                        c.monitor_interval_s = val
                            .parse::<u64>()
                            .unwrap_or(c.monitor_interval_s)
                            .clamp(5, 3600)
                    }
                    "max_interval_s" => {
                        c.monitor_max_interval_s = val
                            .parse::<u64>()
                            .unwrap_or(c.monitor_max_interval_s)
                            .clamp(30, 86_400)
                    }
                    "crash_threshold" => {
                        c.monitor_crash_threshold = val
                            .parse::<u64>()
                            .unwrap_or(c.monitor_crash_threshold)
                            .clamp(2, 100)
                    }
                    "window_s" => {
                        c.monitor_window_s = val
                            .parse::<u64>()
                            .unwrap_or(c.monitor_window_s)
                            .clamp(60, 86_400)
                    }
                    "alert_cooldown_s" => {
                        c.monitor_alert_cooldown_s = val
                            .parse::<u64>()
                            .unwrap_or(c.monitor_alert_cooldown_s)
                            .clamp(60, 86_400)
                    }
                    "max_alerts_per_hour" => {
                        c.monitor_max_alerts_per_hour = val
                            .parse::<u64>()
                            .unwrap_or(c.monitor_max_alerts_per_hour)
                            .clamp(1, 60)
                    }
                    "max_alerts_per_scan" => {
                        c.monitor_max_alerts_per_scan = val
                            .parse::<u64>()
                            .unwrap_or(c.monitor_max_alerts_per_scan)
                            .clamp(1, 10)
                    }
                    "telegram_enabled" => {
                        c.monitor_telegram_enabled = parse_bool(val, c.monitor_telegram_enabled)
                    }
                    _ => {}
                },
                "auto" => match key {
                    "enabled" => c.auto_enabled = parse_bool(val, c.auto_enabled),
                    "profile" => {
                        if crate::sysfs::valid_profile(val) {
                            c.auto_profile = val.to_string();
                        }
                    }
                    "battery_profile" => {
                        let profile = val.trim().to_lowercase();
                        if profile == "off" || crate::sysfs::valid_profile(&profile) {
                            c.battery_profile = profile;
                        }
                    }
                    "enter_pct" => {
                        c.auto_enter_pct = val
                            .parse::<f64>()
                            .unwrap_or(c.auto_enter_pct)
                            .clamp(1.0, 100.0)
                    }
                    "enter_core_pct" => {
                        c.auto_enter_core_pct = val
                            .parse::<f64>()
                            .unwrap_or(c.auto_enter_core_pct)
                            .clamp(1.0, 100.0)
                    }
                    "enter_s" => {
                        c.auto_enter_s = val.parse::<u64>().unwrap_or(c.auto_enter_s).clamp(1, 600)
                    }
                    "exit_pct" => {
                        c.auto_exit_pct = val
                            .parse::<f64>()
                            .unwrap_or(c.auto_exit_pct)
                            .clamp(0.0, 100.0)
                    }
                    "exit_core_pct" => {
                        c.auto_exit_core_pct = val
                            .parse::<f64>()
                            .unwrap_or(c.auto_exit_core_pct)
                            .clamp(0.0, 100.0)
                    }
                    "exit_s" => {
                        c.auto_exit_s = val.parse::<u64>().unwrap_or(c.auto_exit_s).clamp(1, 3600)
                    }
                    "min_hold_s" => {
                        c.auto_min_hold_s = val
                            .parse::<u64>()
                            .unwrap_or(c.auto_min_hold_s)
                            .clamp(0, 600)
                    }
                    "cooldown_s" => {
                        c.auto_cooldown_s = val
                            .parse::<u64>()
                            .unwrap_or(c.auto_cooldown_s)
                            .clamp(0, 600)
                    }
                    _ => {}
                },
                "ram" => match key {
                    "enabled" => c.ram_enabled = parse_bool(val, c.ram_enabled),
                    "min_avail_pct" => {
                        c.ram_min_avail_pct = val
                            .parse::<f64>()
                            .unwrap_or(c.ram_min_avail_pct)
                            .clamp(0.5, 50.0)
                    }
                    "psi_limit" => {
                        c.ram_psi_limit = val
                            .parse::<f64>()
                            .unwrap_or(c.ram_psi_limit)
                            .clamp(0.0, 100.0)
                    }
                    "cooldown_s" => {
                        c.ram_cooldown_s = val
                            .parse::<u64>()
                            .unwrap_or(c.ram_cooldown_s)
                            .clamp(5, 86400)
                    }
                    "drop_mode" => {
                        c.ram_drop_mode = val.parse::<u8>().unwrap_or(c.ram_drop_mode).min(3)
                    }
                    "compact" => c.ram_compact = parse_bool(val, c.ram_compact),
                    "pause_in_performance" => {
                        c.ram_pause_in_performance = parse_bool(val, c.ram_pause_in_performance)
                    }
                    "hysteresis_pct" => {
                        c.ram_hysteresis_pct = val
                            .parse::<f64>()
                            .unwrap_or(c.ram_hysteresis_pct)
                            .clamp(0.0, 50.0)
                    }
                    "escalate_after" => {
                        c.ram_escalate_after = val
                            .parse::<u32>()
                            .unwrap_or(c.ram_escalate_after)
                            .clamp(1, 16)
                    }
                    "reclaim_budget_mb" => {
                        c.ram_reclaim_budget_mb = val
                            .parse::<u64>()
                            .unwrap_or(c.ram_reclaim_budget_mb)
                            .clamp(0, 65536)
                    }
                    "cgroup_reclaim" => {
                        c.ram_cgroup_reclaim = parse_bool(val, c.ram_cgroup_reclaim)
                    }
                    _ => {}
                },
                "watch" => {
                    if !watch_cleared {
                        c.watch.clear();
                        watch_cleared = true;
                    }
                    if val.is_empty() {
                        continue;
                    }
                    if let Some((prof, pats)) = val.split_once(':') {
                        let prof = prof.trim();
                        if crate::sysfs::valid_profile(prof) {
                            let patterns: Vec<String> = pats
                                .split('|')
                                .map(|p| p.trim().to_string())
                                .filter(|p| !p.is_empty())
                                .collect();
                            if !patterns.is_empty() {
                                c.watch.push(WatchRule {
                                    id: key.to_string(),
                                    profile: prof.to_string(),
                                    patterns,
                                });
                            }
                        } else {
                            eprintln!("[so] config: watch {key}: neznámý profil '{prof}'");
                        }
                    }
                }
                _ => {}
            }
        }
        if c.monitor_max_interval_s < c.monitor_interval_s {
            c.monitor_max_interval_s = c.monitor_interval_s;
        }
        c
    }
}

/// Odstraní inline komentář (mezera + #) a okolní mezery.
fn strip_inline_comment(v: &str) -> &str {
    let bytes = v.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return v[..i].trim();
        }
    }
    v.trim()
}

pub fn parse_bool(v: &str, d: bool) -> bool {
    match v.to_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => d,
    }
}

fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && k.len() < 96
        && k.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        })
}

fn valid_val(v: &str) -> bool {
    !v.is_empty() && v.len() < 128 && v.chars().all(|ch| ch.is_ascii_graphic() && ch != ';')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn feature_sections_and_battery_profile_are_loaded() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "system-optimizer-config-{}-{unique}.conf",
            std::process::id()
        ));
        fs::write(
            &path,
            "[gpu]\nenabled = 0\ncontrol = 0\n\
             [lsp]\nenabled = 0\npolicy = duplicates\npatterns = clangd, rust-analyzer\n\
             [obsidian]\nnice = 15\n\
             [mcp]\nenabled = 0\npolicy = duplicates\n\
             [auto]\nbattery_profile = performance\n",
        )
        .unwrap();

        let cfg = Config::load(&path, PathBuf::from("/tmp/system-optimizer-test"));
        fs::remove_file(path).unwrap();

        assert!(!cfg.gpu_enabled);
        assert!(!cfg.gpu_control);
        assert!(!cfg.lsp_enabled);
        assert_eq!(cfg.lsp_policy, "duplicates");
        assert_eq!(cfg.lsp_patterns, ["clangd", "rust-analyzer"]);
        assert_eq!(cfg.obsidian_nice, 15);
        assert!(!cfg.mcp_enabled);
        assert_eq!(cfg.mcp_policy, "duplicates");
        assert_eq!(cfg.battery_profile, "performance");
    }

    /// Zapíše config do unikátního temp souboru, načte ho a soubor smaže.
    fn load_text(body: &str) -> Config {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "system-optimizer-telemetry-{}-{unique}-{seq}.conf",
            std::process::id()
        ));
        fs::write(&path, body).unwrap();
        let cfg = Config::load(&path, PathBuf::from("/tmp/system-optimizer-test"));
        fs::remove_file(path).unwrap();
        cfg
    }

    fn telemetry_interval_for(value: Option<&str>) -> u64 {
        let body = match value {
            Some(v) => format!("[telemetry]\ninterval_s = {v}\n"),
            None => "".to_string(),
        };
        load_text(&body).telemetry_interval_s
    }

    #[test]
    fn telemetry_interval_is_clamped() {
        assert_eq!(telemetry_interval_for(Some("5")), 60);
        assert_eq!(telemetry_interval_for(Some("99999")), 3600);
        assert_eq!(telemetry_interval_for(Some("120")), 120);
        assert_eq!(telemetry_interval_for(None), 300);
        assert_eq!(telemetry_interval_for(Some("60")), 60);
        assert_eq!(telemetry_interval_for(Some("3600")), 3600);
    }

    #[test]
    fn telemetry_defaults_when_section_is_missing() {
        let cfg = load_text("[general]\ninterval_ms = 500\n");
        assert!(
            cfg.telemetry_enabled,
            "telemetrie je od 4.8.0 ve výchozím stavu zapnutá"
        );
        assert_eq!(cfg.telemetry_interval_s, 300);
        assert_eq!(cfg.telemetry_token_file, default_token_file());
        assert_eq!(cfg.telemetry_queue_dir, default_queue_dir());
        assert!(cfg.telemetry_chat_id.is_empty());
        assert!(cfg.telemetry_include_processes);
        assert!(cfg.telemetry_include_config);
        assert_eq!(cfg.telemetry_retention_days, 7);
        assert_eq!(cfg.telemetry_max_queue_mb, 50);
    }

    #[test]
    fn telemetry_enabled_and_include_flags_are_parsed() {
        assert!(load_text("").telemetry_enabled);

        let on = load_text("[telemetry]\nenabled = 1\ninclude_processes = 0\ninclude_config = 0\n");
        assert!(on.telemetry_enabled);
        assert!(!on.telemetry_include_processes);
        assert!(!on.telemetry_include_config);

        let off =
            load_text("[telemetry]\nenabled = 0\ninclude_processes = 1\ninclude_config = 1\n");
        assert!(!off.telemetry_enabled);
        assert!(off.telemetry_include_processes);
        assert!(off.telemetry_include_config);
    }

    #[test]
    fn telemetry_malformed_values_fall_back_to_defaults() {
        let cfg = load_text(
            "[telemetry]\nenabled = maybe\ninterval_s = soon\nretention_days = x\n\
             max_queue_mb = lots\ninclude_processes = perhaps\ntoken_file =\n",
        );
        assert!(cfg.telemetry_enabled);
        assert_eq!(cfg.telemetry_interval_s, 300);
        assert_eq!(cfg.telemetry_retention_days, 7);
        assert_eq!(cfg.telemetry_max_queue_mb, 50);
        assert!(cfg.telemetry_include_processes);
        assert_eq!(cfg.telemetry_token_file, default_token_file());
    }

    #[test]
    fn telemetry_retention_and_queue_size_are_clamped() {
        let cfg = load_text("[telemetry]\nretention_days = 0\nmax_queue_mb = 0\n");
        assert_eq!(cfg.telemetry_retention_days, 1);
        assert_eq!(cfg.telemetry_max_queue_mb, 1);

        let big = load_text("[telemetry]\nretention_days = 9999\nmax_queue_mb = 99999\n");
        assert_eq!(big.telemetry_retention_days, 365);
        assert_eq!(big.telemetry_max_queue_mb, 1024);
    }

    #[test]
    fn telemetry_tilde_paths_expand_and_absolute_paths_stay() {
        // token_file may point at an existing bot config elsewhere.
        let reused = load_text(
            "[telemetry]\ntoken_file = ~/.config/tg-voice/config\n\
             queue_dir = ~/.local/state/system-optimizer/telemetry\n",
        );
        assert_eq!(
            reused.telemetry_token_file,
            home_dir().join(".config/tg-voice/config")
        );
        assert_eq!(reused.telemetry_queue_dir, default_queue_dir());

        let abs = load_text("[telemetry]\ntoken_file = /etc/so/telemetry.env\n");
        assert_eq!(
            abs.telemetry_token_file,
            PathBuf::from("/etc/so/telemetry.env")
        );
    }

    #[test]
    fn telemetry_chat_id_override_is_kept_verbatim() {
        let cfg = load_text("[telemetry]\nchat_id = 123456789\n");
        assert_eq!(cfg.telemetry_chat_id, "123456789");
        assert!(load_text("[telemetry]\n").telemetry_chat_id.is_empty());
    }

    #[test]
    fn battery_profile_accepts_off_and_rejects_unknown_values() {
        for (setting, expected) in [("off", "off"), ("not-a-profile", "eco")] {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("system-optimizer-battery-{unique}.conf"));
            fs::write(&path, format!("[auto]\nbattery_profile = {setting}\n")).unwrap();
            let cfg = Config::load(&path, PathBuf::from("/tmp/system-optimizer-test"));
            fs::remove_file(path).unwrap();
            assert_eq!(cfg.battery_profile, expected);
        }
    }

    #[test]
    fn monitor_section_parses_clamps_and_orders_intervals() {
        let cfg = load_text(
            "[monitor]\nenabled = 0\ninterval_s = 1\nmax_interval_s = 5\n\
             crash_threshold = 99\nwindow_s = 1\nalert_cooldown_s = 999999\n\
             max_alerts_per_hour = 0\nmax_alerts_per_scan = 99\n",
        );
        assert!(!cfg.monitor_enabled);
        assert_eq!(cfg.monitor_interval_s, 5);
        assert_eq!(cfg.monitor_max_interval_s, 30);
        assert_eq!(cfg.monitor_crash_threshold, 99);
        assert_eq!(cfg.monitor_window_s, 60);
        assert_eq!(cfg.monitor_alert_cooldown_s, 86_400);
        assert_eq!(cfg.monitor_max_alerts_per_hour, 1);
        assert_eq!(cfg.monitor_max_alerts_per_scan, 10);
        // max_interval nikdy nesmí být menší než interval
        let swapped = load_text("[monitor]\ninterval_s = 120\nmax_interval_s = 40\n");
        assert_eq!(swapped.monitor_interval_s, 120);
        assert_eq!(swapped.monitor_max_interval_s, 120);
        let d = Config::defaults(PathBuf::from("/tmp/so"));
        assert!(d.monitor_enabled);
        assert_eq!(d.monitor_interval_s, 30);
        assert_eq!(d.monitor_max_interval_s, 300);
        assert!(!d.monitor_telegram_enabled);
        assert!(!load_text("[monitor]\n").monitor_telegram_enabled);
        assert!(load_text("[monitor]\ntelegram_enabled = 1\n").monitor_telegram_enabled);
    }
}

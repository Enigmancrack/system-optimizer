//! Obsidian wing — priorita na pozadí a reporting, nic víc.
//!
//! Obsidian je Electron aplikace: v klidu drží stovky MB a při každém
//! přepnutí okna soutěží o CPU s hrou nebo kompilací. Zabíjet ho nebo trimovat
//! jeho pracovní sadu je špatný nápad (renderer by se musel načíst z disku a
//! UI by škytalo). Proto wing dělá jen dvě věci:
//!
//!  • když Obsidian není v popředí a od minulého scanu nespotřeboval CPU,
//!    sníží mu nice (výchozí +10) — plánovač ho pustí později;
//!  • když se vrátí do popředí (nebo začne pracovat), vrátí původní nice.
//!
//! Detekce popředí: `xdotool getactivewindow getwindowpid`, fallback
//! `xprop -root _NET_ACTIVE_WINDOW` + `_NET_WM_PID`. Na Waylandu, kde obojí
//! chybí, se použije konzervativní heuristika podle CPU: dokud Obsidian
//! spotřebovává CPU, bere se jako aktivní a nic se mu nesnižuje.
//!
//! Wing se aktivuje sám, jen když Obsidian skutečně běží. Když neběží, jen
//! hlásí `detected: false` a nic nedělá.

use crate::config::Config;
use std::collections::HashMap;
use std::fs;
use std::process::Command;

#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: i32,
    /// Současný nice z /proc/<pid>/stat (sloupec 19).
    pub nice: i32,
    pub cpu_ticks: u64,
    pub rss_kb: u64,
}

pub struct ObsidianState {
    pub detected: bool,
    pub processes: usize,
    pub rss_mb: i64,
    pub background: bool,
    pub nice: i32,
    /// pid → původní nice, který wing změnil a musí vrátit.
    pub adjusted: HashMap<i32, i32>,
    pub idle_streak: u32,
    pub prev_cpu: HashMap<i32, u64>,
    pub last_action: String,
    pub runs: u64,
    pub last_run_ts: u64,
}

pub fn init(_cfg: &Config) -> ObsidianState {
    ObsidianState {
        detected: false,
        processes: 0,
        rss_mb: 0,
        background: false,
        nice: 0,
        adjusted: HashMap::new(),
        idle_streak: 0,
        prev_cpu: HashMap::new(),
        last_action: String::new(),
        runs: 0,
        last_run_ts: 0,
    }
}

/// `(ppid, nice, utime + stime)` z /proc/<pid>/stat; comm může obsahovat mezery.
fn stat_extra(pid: i32) -> Option<(i32, i32, u64)> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = raw.rfind(')')?;
    let rest: Vec<&str> = raw[close + 1..].split_whitespace().collect();
    // po comm: state(0) ppid(1) … utime(12) stime(13) … nice(17)
    let ppid: i32 = rest.get(1)?.parse().ok()?;
    let utime: u64 = rest.get(12)?.parse().ok()?;
    let stime: u64 = rest.get(13)?.parse().ok()?;
    let nice: i32 = rest.get(17)?.parse().ok()?;
    Some((ppid, nice, utime + stime))
}

fn comm_of(pid: i32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Rozhoduje název procesu (`comm`), ne command line. Jinak by wing "našel"
/// i vlastní CLI (`so obsidian` má v cmdline slovo obsidian) nebo shell, který
/// ho spustil — a snižoval by prioritu sám sobě.
pub fn is_obsidian_process(comm: &str, pattern: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    if pattern.is_empty() {
        return false;
    }
    let comm = comm.trim().to_ascii_lowercase();
    comm == pattern || comm.starts_with(&pattern)
}

fn matches_obsidian(cfg: &Config, pid: i32) -> bool {
    is_obsidian_process(&comm_of(pid), &cfg.obsidian_pattern)
}

/// Běžící procesy Obsidianu (všechny: hlavní, renderery, utility).
pub fn scan(cfg: &Config) -> Vec<Proc> {
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else {
        return out;
    };
    let mut pids: Vec<i32> = dir
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()))
        .collect();
    pids.sort_unstable();
    for pid in pids {
        if pid <= 1 || pid == std::process::id() as i32 {
            continue;
        }
        if !matches_obsidian(cfg, pid) {
            continue;
        }
        let Some((_ppid, nice, cpu_ticks)) = stat_extra(pid) else {
            continue;
        };
        out.push(Proc {
            pid,
            nice,
            cpu_ticks,
            rss_kb: crate::mcp::rss_kb(pid),
        });
    }
    out
}

/// PID okna v popředí, pokud to jde zjistit bez závislostí.
pub fn foreground_pid() -> Option<i32> {
    if let Ok(out) = Command::new("xdotool")
        .args(["getactivewindow", "getwindowpid"])
        .output()
    {
        if out.status.success() {
            if let Ok(pid) = String::from_utf8_lossy(&out.stdout).trim().parse::<i32>() {
                if pid > 0 {
                    return Some(pid);
                }
            }
        }
    }
    // fallback: _NET_ACTIVE_WINDOW → id → _NET_WM_PID
    let root = Command::new("xprop")
        .args(["-root", "_NET_ACTIVE_WINDOW"])
        .output()
        .ok()?;
    if !root.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&root.stdout);
    let id = text.split_whitespace().last()?.to_string();
    if !id.starts_with("0x") || id == "0x0" {
        return None;
    }
    let win = Command::new("xprop")
        .args(["-id", &id, "_NET_WM_PID"])
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&win.stdout);
    line.split_whitespace()
        .last()
        .and_then(|s| s.parse::<i32>().ok())
}

/// Je `pid` Obsidian, nebo potomek některého Obsidian procesu?
pub fn is_obsidian_pid(procs: &[Proc], pid: i32) -> bool {
    if procs.iter().any(|p| p.pid == pid) {
        return true;
    }
    let mut cur = pid;
    for _ in 0..12 {
        let Some((ppid, _, _)) = stat_extra(cur) else {
            return false;
        };
        if ppid <= 1 {
            return false;
        }
        if procs.iter().any(|p| p.pid == ppid) {
            return true;
        }
        cur = ppid;
    }
    false
}

#[derive(Debug, Default, PartialEq)]
pub struct Decision {
    pub background: bool,
    /// `(pid, cílový nice)` — snížit prioritu.
    pub lower: Vec<(i32, i32)>,
    /// `(pid, původní nice)` — vrátit prioritu.
    pub restore: Vec<(i32, i32)>,
    pub idle_streak: u32,
}

/// Čisté rozhodnutí. `foreground` = PID okna v popředí (None = neznámé,
/// např. Wayland bez xdotoolu; pak rozhoduje jen CPU delta).
pub fn decide(
    cfg: &Config,
    procs: &[Proc],
    foreground: Option<i32>,
    adjusted: &HashMap<i32, i32>,
    prev: &HashMap<i32, u64>,
    idle_streak: u32,
) -> Decision {
    let mut d = Decision::default();
    if procs.is_empty() {
        d.restore = adjusted.iter().map(|(p, n)| (*p, *n)).collect();
        return d;
    }

    // Bez informace o popředí (Wayland bez xdotoolu/xpropu) se nesnižuje:
    // mohlo by to zpomalit právě to okno, ve kterém uživatel pracuje.
    let Some(fg) = foreground else {
        d.idle_streak = 0;
        return d;
    };
    let active = is_obsidian_pid(procs, fg);
    let busy = procs.iter().any(|p| {
        let was = prev.get(&p.pid).copied().unwrap_or(p.cpu_ticks);
        p.cpu_ticks.saturating_sub(was) > cfg.obsidian_idle_ticks_max
    });

    if active || busy {
        d.idle_streak = 0;
        d.background = false;
        d.restore = adjusted.iter().map(|(p, n)| (*p, *n)).collect();
        return d;
    }

    d.background = true;
    d.idle_streak = idle_streak.saturating_add(1);
    if d.idle_streak < cfg.obsidian_idle_scans.max(1) {
        return d;
    }
    let target = cfg.obsidian_nice.clamp(1, 19);
    for p in procs {
        if adjusted.contains_key(&p.pid) || p.nice >= target {
            continue;
        }
        d.lower.push((p.pid, target));
    }
    d
}

fn renice(pid: i32, nice: i32) -> bool {
    Command::new("renice")
        .args(["-n", &nice.to_string(), "-p", &pid.to_string()])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Rozhodne a jednej. Vrací změněný počet procesů.
pub fn enforce(cfg: &Config, st: &mut ObsidianState, _now: u64, foreground: Option<i32>) -> usize {
    let procs = scan(cfg);
    st.detected = !procs.is_empty();
    st.processes = procs.len();
    st.rss_mb = (procs.iter().map(|p| p.rss_kb).sum::<u64>() / 1024) as i64;
    st.nice = procs.first().map(|p| p.nice).unwrap_or(0);

    // Procesy, které už neexistují, z tabulky zmizí — není co vracet.
    st.adjusted
        .retain(|pid, _| procs.iter().any(|p| p.pid == *pid));

    let d = decide(
        cfg,
        &procs,
        foreground,
        &st.adjusted,
        &st.prev_cpu,
        st.idle_streak,
    );
    st.background = d.background;
    st.idle_streak = d.idle_streak;
    st.prev_cpu = procs.iter().map(|p| (p.pid, p.cpu_ticks)).collect();

    let mut changed = 0usize;
    for (pid, orig) in d.restore {
        if renice(pid, orig) {
            st.adjusted.remove(&pid);
            changed += 1;
            st.last_action = format!("priorita vrácena (pid {pid}, nice {orig})");
        }
    }
    for (pid, target) in d.lower {
        if let Some(p) = procs.iter().find(|p| p.pid == pid) {
            if renice(pid, target) {
                st.adjusted.insert(pid, p.nice);
                changed += 1;
                st.last_action = format!("pozadí → nice {target} (pid {pid})");
            }
        }
    }
    if changed > 0 {
        st.runs += 1;
    }
    changed
}

/// Vrátí všechny upravené procesy (volá se při stopu démona).
pub fn restore_all(st: &mut ObsidianState) -> usize {
    let mut n = 0usize;
    for (pid, orig) in std::mem::take(&mut st.adjusted) {
        if renice(pid, orig) {
            n += 1;
        }
    }
    if n > 0 {
        st.last_action = format!("restore: vrácena priorita {n} procesům");
        st.background = false;
    }
    n
}

pub fn should_run(cfg: &Config, st: &ObsidianState, now: u64) -> bool {
    if !cfg.obsidian_enabled {
        return false;
    }
    if st.last_run_ts > 0 && now.saturating_sub(st.last_run_ts) < cfg.obsidian_interval_s.max(5) {
        return false;
    }
    true
}

pub fn status_json(cfg: &Config, st: &ObsidianState) -> String {
    format!(
        "{{\"enabled\": {}, \"detected\": {}, \"processes\": {}, \"rss_mb\": {}, \"background\": {}, \"nice\": {}, \"adjusted\": {}, \"runs\": {}, \"last_action\": \"{}\", \"interval_s\": {}, \"target_nice\": {}}}",
        cfg.obsidian_enabled,
        st.detected,
        st.processes,
        st.rss_mb,
        st.background,
        st.nice,
        st.adjusted.len(),
        st.runs,
        crate::sysfs::esc(&st.last_action),
        cfg.obsidian_interval_s,
        cfg.obsidian_nice
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cfg() -> Config {
        let mut c = Config::defaults(PathBuf::from("/tmp/so-test"));
        c.obsidian_enabled = true;
        c.obsidian_nice = 10;
        c.obsidian_idle_ticks_max = 100;
        c.obsidian_idle_scans = 2;
        c
    }

    fn proc(pid: i32, _ppid: i32, nice: i32, cpu: u64) -> Proc {
        Proc {
            pid,
            nice,
            cpu_ticks: cpu,
            rss_kb: 100 * 1024,
        }
    }

    #[test]
    fn nothing_running_restores_everything() {
        let mut adj = HashMap::new();
        adj.insert(100, 0);
        let d = decide(&cfg(), &[], Some(1), &adj, &HashMap::new(), 5);
        assert_eq!(d.restore, vec![(100, 0)]);
        assert!(!d.background);
    }

    #[test]
    fn foreground_restores_and_never_lowers() {
        let procs = vec![proc(100, 1, 10, 10)];
        let mut adj = HashMap::new();
        adj.insert(100, 0);
        let d = decide(&cfg(), &procs, Some(100), &adj, &HashMap::new(), 5);
        assert_eq!(d.restore, vec![(100, 0)]);
        assert!(d.lower.is_empty());
    }

    #[test]
    fn busy_background_process_is_left_alone() {
        let procs = vec![proc(100, 1, 0, 500)];
        let mut prev = HashMap::new();
        prev.insert(100, 0);
        let d = decide(&cfg(), &procs, Some(1), &HashMap::new(), &prev, 5);
        assert!(d.lower.is_empty());
        assert_eq!(d.idle_streak, 0);
    }

    #[test]
    fn idle_background_lowers_after_two_scans() {
        let procs = vec![proc(100, 1, 0, 10)];
        let mut prev = HashMap::new();
        prev.insert(100, 10);
        let first = decide(&cfg(), &procs, Some(1), &HashMap::new(), &prev, 0);
        assert!(first.lower.is_empty(), "první scan jen počítá");
        assert_eq!(first.idle_streak, 1);
        let second = decide(&cfg(), &procs, Some(1), &HashMap::new(), &prev, 1);
        assert_eq!(second.lower, vec![(100, 10)]);
    }

    #[test]
    fn already_lowered_process_is_not_lowered_again() {
        let procs = vec![proc(100, 1, 10, 10)];
        let mut adj = HashMap::new();
        adj.insert(100, 0);
        let mut prev = HashMap::new();
        prev.insert(100, 10);
        let d = decide(&cfg(), &procs, Some(1), &adj, &prev, 5);
        assert!(d.lower.is_empty());
    }

    #[test]
    fn unknown_foreground_falls_back_to_cpu_only() {
        let procs = vec![proc(100, 1, 0, 10)];
        let mut prev = HashMap::new();
        prev.insert(100, 10);
        let d = decide(&cfg(), &procs, None, &HashMap::new(), &prev, 5);
        // bez informace o popředí se priorita nesnižuje
        assert!(!d.background);
        assert!(d.lower.is_empty());
    }

    #[test]
    fn process_name_not_command_line_decides() {
        assert!(is_obsidian_process("obsidian", "obsidian"));
        assert!(is_obsidian_process("Obsidian", "obsidian"));
        // `so obsidian` / shell, který ho spustil: comm je bash, ne obsidian
        assert!(!is_obsidian_process("bash", "obsidian"));
        assert!(!is_obsidian_process("so", "obsidian"));
        assert!(!is_obsidian_process("obsidian", ""));
    }

    #[test]
    fn should_run_respects_interval_and_switch() {
        let c = cfg();
        let mut st = init(&c);
        assert!(should_run(&c, &st, 1000));
        st.last_run_ts = 1000;
        assert!(!should_run(&c, &st, 1005));
        let mut c2 = cfg();
        c2.obsidian_enabled = false;
        assert!(!should_run(&c2, &st, 2000));
    }
}

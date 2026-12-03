//! MCP wing — reports MCP server processes and cleans up the ones nothing owns.
//!
//! Every engine run spawns its own MCP set (playwright, scrapling, context7, …).
//! Multiple sets are therefore *normal* while several runs are alive — killing a
//! child of a live engine tears down that run's tools, which is exactly what must
//! not happen. The safe default (`mcp_policy = orphans`) only terminates servers
//! whose ancestry no longer contains a live OpenCode engine.
//!
//! `mcp_policy = duplicates` is an explicit opt-in that additionally trims idle
//! extras. Idle is measured as *CPU delta since the previous scan*, not as the
//! cumulative CPU time since start — a long-running server that did 60 s of work
//! hours ago is idle now, and the cumulative number would hide that forever.
//!
//! Nothing here touches sysfs, profiles or systemd: it reads `/proc` and sends
//! SIGTERM.

use crate::config::Config;
use std::collections::HashMap;
use std::fs;

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

const SIGTERM: i32 = 15;

/// One process that matched an MCP pattern.
#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Pattern index that matched (`cfg.mcp_patterns`).
    pub group: usize,
    /// Start time in clock ticks since boot — smaller means older.
    pub starttime: u64,
    /// Cumulative CPU ticks since start (utime + stime).
    pub cpu_ticks: u64,
    pub rss_kb: u64,
}

/// What the planner decided, before anything is killed.
#[derive(Debug, Default)]
pub struct Plan {
    pub processes: usize,
    pub groups: usize,
    pub orphans: usize,
    pub rss_mb: i64,
    /// `(pid, group, rss_kb, reason)`
    pub victims: Vec<(i32, usize, u64, &'static str)>,
}

/// Aggregated state, exported in `status.json`.
pub struct McpState {
    pub last_run_ts: u64,
    pub runs: u64,
    pub killed_total: u64,
    pub freed_mb_total: i64,
    pub last_reason: String,
    pub groups: usize,
    pub processes: usize,
    pub orphans: usize,
    pub rss_mb: i64,
    /// CPU ticks seen at the previous scan, for delta-based idleness.
    pub prev_cpu: HashMap<i32, u64>,
}

pub fn init(_cfg: &Config) -> McpState {
    McpState {
        last_run_ts: 0,
        runs: 0,
        killed_total: 0,
        freed_mb_total: 0,
        last_reason: String::new(),
        groups: 0,
        processes: 0,
        orphans: 0,
        rss_mb: 0,
        prev_cpu: HashMap::new(),
    }
}

/// `(ppid, starttime, utime + stime)` from `/proc/<pid>/stat`.
///
/// `comm` may contain spaces and parentheses, so parsing starts after the last `)`.
pub(crate) fn stat_fields(pid: i32) -> Option<(i32, u64, u64)> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = raw.rfind(')')?;
    let rest: Vec<&str> = raw[close + 1..].split_whitespace().collect();
    // After comm: state(0) ppid(1) … utime(12) stime(13) starttime(20).
    let ppid: i32 = rest.get(1)?.parse().ok()?;
    let utime: u64 = rest.get(12)?.parse().ok()?;
    let stime: u64 = rest.get(13)?.parse().ok()?;
    let starttime: u64 = rest.get(20)?.parse().ok()?;
    Some((ppid, starttime, utime + stime))
}

pub(crate) fn rss_kb(pid: i32) -> u64 {
    let Ok(raw) = fs::read_to_string(format!("/proc/{pid}/status")) else {
        return 0;
    };
    raw.lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub(crate) fn cmdline(pid: i32) -> Option<String> {
    let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if raw.is_empty() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&raw)
            .replace('\0', " ")
            .trim()
            .to_string(),
    )
}

/// Walks the ppid chain (bounded) and returns the ancestors of `pid`.
///
/// MCP servers are spawned through wrappers (`npx` → `sh` → `node`), so the
/// immediate parent is not the engine. Ownership is checked against the whole chain,
/// otherwise a live server would look orphaned and get killed.
pub(crate) fn ancestors(pid: i32) -> Vec<i32> {
    let mut out = Vec::new();
    let mut cur = pid;
    for _ in 0..12 {
        let Some((ppid, _, _)) = stat_fields(cur) else {
            break;
        };
        if ppid <= 1 || out.contains(&ppid) {
            break;
        }
        out.push(ppid);
        cur = ppid;
    }
    out
}

/// PIDs of live OpenCode engines (`opencode serve …`).
fn live_engine_pids() -> Vec<i32> {
    let Ok(dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()))
        .filter(|pid| {
            cmdline(*pid)
                .map(|c| c.contains("opencode") && c.contains("serve"))
                .unwrap_or(false)
        })
        .collect()
}

/// Processes whose command line matches any configured MCP pattern.
pub fn scan(cfg: &Config) -> Vec<Proc> {
    let mut out = Vec::new();
    if cfg.mcp_patterns.is_empty() {
        return out;
    }
    scan_with(cfg, &mut out);
    out
}

fn scan_with(cfg: &Config, out: &mut Vec<Proc>) {
    let Ok(dir) = fs::read_dir("/proc") else {
        return;
    };
    let mut pids: Vec<i32> = dir
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()))
        .collect();
    pids.sort_unstable();
    for pid in pids {
        if pid <= 1 || pid == std::process::id() as i32 {
            continue;
        }
        let Some(cmd) = cmdline(pid) else { continue };
        let lower = cmd.to_ascii_lowercase();
        let Some(group) = cfg
            .mcp_patterns
            .iter()
            .position(|p| !p.is_empty() && lower.contains(&p.to_ascii_lowercase()))
        else {
            continue;
        };
        let Some((ppid, starttime, cpu_ticks)) = stat_fields(pid) else {
            continue;
        };
        out.push(Proc {
            pid,
            ppid,
            group,
            starttime,
            cpu_ticks,
            rss_kb: rss_kb(pid),
        });
    }
}

/// Pure decision step: no `/proc` reads beyond what the caller passes in, no kills.
///
/// `prev` maps pid → CPU ticks at the previous scan; a process missing from it is
/// treated as *not* idle (conservative, never kill something we have not observed).
pub fn plan(
    cfg: &Config,
    procs: &[Proc],
    engines: &[i32],
    prev: &HashMap<i32, u64>,
    ancestors_cache: &HashMap<i32, Vec<i32>>,
) -> Plan {
    let mut p = Plan {
        processes: procs.len(),
        rss_mb: (procs.iter().map(|x| x.rss_kb).sum::<u64>() / 1024) as i64,
        ..Plan::default()
    };
    let mut groups: Vec<usize> = procs.iter().map(|x| x.group).collect();
    groups.sort_unstable();
    groups.dedup();
    p.groups = groups.len();

    let is_owned = |x: &Proc| {
        engines.contains(&x.ppid)
            || ancestors_cache
                .get(&x.pid)
                .map(|a| a.iter().any(|pid| engines.contains(pid)))
                .unwrap_or(false)
    };
    // The same logical server shows up twice when it is spawned through a wrapper
    // (the wrapper and the node child both match a pattern). A member whose ancestor
    // is another member is the same server, so only the outermost one counts.
    let member_pids: Vec<i32> = procs.iter().map(|x| x.pid).collect();
    let is_inner = |x: &Proc| {
        ancestors_cache
            .get(&x.pid)
            .map(|a| a.iter().any(|pid| member_pids.contains(pid)))
            .unwrap_or(false)
    };

    let orphan_flag: Vec<bool> = procs.iter().map(|x| !is_owned(x)).collect();
    p.orphans = orphan_flag
        .iter()
        .zip(procs.iter())
        .filter(|(o, x)| **o && !is_inner(x))
        .count();

    for (idx, proc) in procs.iter().enumerate() {
        if orphan_flag[idx] && !is_inner(proc) {
            p.victims
                .push((proc.pid, proc.group, proc.rss_kb, "orphan"));
        }
    }

    if cfg.mcp_policy == "duplicates" {
        for group in &groups {
            let mut members: Vec<&Proc> = procs
                .iter()
                .filter(|x| x.group == *group && !is_inner(x))
                .collect();
            let keep = cfg.mcp_keep_per_name.max(1);
            if members.len() <= keep {
                continue;
            }
            members.sort_by_key(|x| x.starttime); // oldest first
            for extra in members.iter().skip(keep) {
                let was = prev.get(&extra.pid).copied().unwrap_or(extra.cpu_ticks);
                let delta = extra.cpu_ticks.saturating_sub(was);
                if delta > cfg.mcp_idle_ticks_max {
                    continue; // used CPU since the last scan: it is working
                }
                if p.victims.iter().any(|v| v.0 == extra.pid) {
                    continue;
                }
                p.victims
                    .push((extra.pid, extra.group, extra.rss_kb, "duplicate-idle"));
            }
        }
    }
    p
}

/// Decide and act. Returns `(killed, freed_mb, detail)`.
pub fn enforce(cfg: &Config, st: &mut McpState, now: u64) -> (usize, i64, String) {
    let procs = scan(cfg);
    let engines = live_engine_pids();
    let anc: HashMap<i32, Vec<i32>> = procs.iter().map(|x| (x.pid, ancestors(x.pid))).collect();
    let decision = plan(cfg, &procs, &engines, &st.prev_cpu, &anc);

    st.processes = decision.processes;
    st.groups = decision.groups;
    st.orphans = decision.orphans;
    st.rss_mb = decision.rss_mb;

    let mut killed = 0usize;
    let mut freed_kb = 0u64;
    let mut details: Vec<String> = Vec::new();
    for (pid, group, rss, reason) in &decision.victims {
        // SAFETY: `kill(2)` with SIGTERM on a pid read moments earlier from /proc.
        // The process may already be gone; the call then fails harmlessly.
        let rc = unsafe { kill(*pid, SIGTERM) };
        if rc == 0 {
            killed += 1;
            freed_kb += *rss;
            details.push(format!(
                "{} pid {} ({} MB, {})",
                cfg.mcp_patterns[*group],
                pid,
                rss / 1024,
                reason
            ));
        }
    }

    let freed_mb = (freed_kb / 1024) as i64;
    if killed > 0 {
        st.runs += 1;
        st.killed_total += killed as u64;
        st.freed_mb_total += freed_mb;
        st.last_reason = format!("ukončeno {killed}: {}", details.join(", "));
    }
    st.last_run_ts = now;
    st.prev_cpu = procs.iter().map(|x| (x.pid, x.cpu_ticks)).collect();
    (killed, freed_mb, details.join(", "))
}

/// True when the wing should run now (interval gate + optional TURBO pause).
pub fn should_run(cfg: &Config, st: &McpState, now: u64, effective_profile: &str) -> bool {
    if !cfg.mcp_enabled {
        return false;
    }
    if cfg.mcp_pause_in_performance && effective_profile == "performance" {
        return false;
    }
    if st.last_run_ts > 0 && now.saturating_sub(st.last_run_ts) < cfg.mcp_interval_s.max(5) {
        return false;
    }
    true
}

pub fn status_json(cfg: &Config, st: &McpState, effective_profile: &str) -> String {
    let paused = cfg.mcp_pause_in_performance && effective_profile == "performance";
    format!(
        "{{\"enabled\": {}, \"paused\": {}, \"policy\": \"{}\", \"interval_s\": {}, \
\"keep_per_name\": {}, \"processes\": {}, \"groups\": {}, \"orphans\": {}, \"rss_mb\": {}, \
\"runs\": {}, \"killed_total\": {}, \"freed_mb_total\": {}, \"last_run_ts\": {}, \
\"last_reason\": \"{}\", \"patterns\": {}}}",
        cfg.mcp_enabled,
        paused,
        crate::sysfs::esc(&cfg.mcp_policy),
        cfg.mcp_interval_s,
        cfg.mcp_keep_per_name,
        st.processes,
        st.groups,
        st.orphans,
        st.rss_mb,
        st.runs,
        st.killed_total,
        st.freed_mb_total,
        st.last_run_ts,
        crate::sysfs::esc(&st.last_reason),
        cfg.mcp_patterns.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn cfg() -> Config {
        let mut c = Config::defaults(std::path::PathBuf::from("/run/system-optimizer-test"));
        c.mcp_enabled = true;
        c.mcp_interval_s = 60;
        c.mcp_keep_per_name = 1;
        c.mcp_idle_ticks_max = 50;
        c.mcp_patterns = vec!["playwright-mcp".into()];
        c
    }

    fn proc(pid: i32, group: usize, start: u64, cpu: u64) -> Proc {
        Proc {
            pid,
            ppid: 4242,
            group,
            starttime: start,
            cpu_ticks: cpu,
            rss_kb: 1024 * 64,
        }
    }

    #[test]
    fn stat_fields_reads_own_process() {
        let pid = std::process::id() as i32;
        let (ppid, start, cpu) = stat_fields(pid).expect("own /proc entry");
        assert!(ppid > 0);
        assert!(start > 0);
        let _ = cpu;
    }

    #[test]
    fn ancestors_of_self_is_non_empty() {
        let a = ancestors(std::process::id() as i32);
        assert!(!a.is_empty(), "every process except init has a parent");
    }

    #[test]
    fn plan_reports_orphans_but_keeps_engine_children() {
        let c = cfg();
        let procs = vec![proc(100, 0, 10, 0), proc(101, 0, 5, 0)];
        // 4242 is the parent of both; when it is a live engine, nothing is an orphan.
        let anc: HashMap<i32, Vec<i32>> =
            [(100, vec![4242]), (101, vec![4242])].into_iter().collect();
        let owned = plan(&c, &procs, &[4242], &HashMap::new(), &anc);
        assert_eq!(owned.orphans, 0);
        assert!(owned.victims.is_empty());
        // Without a live engine both are orphans.
        let orphaned = plan(&c, &procs, &[], &HashMap::new(), &anc);
        assert_eq!(orphaned.orphans, 2);
        assert_eq!(orphaned.victims.len(), 2);
    }

    #[test]
    fn plan_duplicates_keeps_oldest_and_skips_busy() {
        let mut c = cfg();
        c.mcp_policy = "duplicates".into();
        // Same engine parent (owned), two servers: 200 older, 201 newer.
        let procs = vec![proc(200, 0, 10, 500), proc(201, 0, 20, 500)];
        let prev: HashMap<i32, u64> = [(200, 500), (201, 500)].into_iter().collect();
        let anc: HashMap<i32, Vec<i32>> =
            [(200, vec![4242]), (201, vec![4242])].into_iter().collect();
        let p = plan(&c, &procs, &[4242], &prev, &anc);
        assert_eq!(p.victims.len(), 1, "one idle duplicate should be planned");
        assert_eq!(p.victims[0].0, 201, "the newer one is the duplicate");

        // The same setup, but the newer process used CPU since the last scan: keep it.
        let prev_busy: HashMap<i32, u64> = [(200, 500), (201, 400)].into_iter().collect();
        let p2 = plan(&c, &procs, &[4242], &prev_busy, &anc);
        assert!(p2.victims.is_empty(), "busy duplicate must not be planned");
    }

    #[test]
    fn plan_ignores_inner_wrapper_children() {
        let mut c = cfg();
        c.mcp_policy = "duplicates".into();
        // 300 is the wrapper, 301 its child (its parent is 300, also a member).
        let mut child = proc(301, 0, 20, 10);
        child.ppid = 300;
        let procs = vec![proc(300, 0, 10, 10), child];
        let prev: HashMap<i32, u64> = [(300, 10), (301, 10)].into_iter().collect();
        let anc: HashMap<i32, Vec<i32>> = [(300, vec![4242]), (301, vec![4242, 300])]
            .into_iter()
            .collect();
        let p = plan(&c, &procs, &[4242], &prev, &anc);
        assert!(
            p.victims.iter().all(|v| v.0 == 300),
            "only the outermost member may be a victim"
        );
    }

    #[test]
    fn should_run_respects_disabled_interval_and_turbo() {
        let c = cfg();
        let mut st = init(&c);
        assert!(should_run(&c, &st, 1000, "normal"));
        st.last_run_ts = 1000;
        assert!(!should_run(&c, &st, 1030, "normal"));
        assert!(should_run(&c, &st, 1061, "normal"));
        let mut paused = cfg();
        paused.mcp_pause_in_performance = true;
        assert!(!should_run(&paused, &init(&paused), 1000, "performance"));
        let mut off = cfg();
        off.mcp_enabled = false;
        assert!(!should_run(&off, &init(&off), 1000, "normal"));
    }

    #[test]
    fn scan_never_returns_self() {
        let c = cfg();
        let procs = scan(&c);
        assert!(procs.iter().all(|p| p.pid != std::process::id() as i32));
    }
}

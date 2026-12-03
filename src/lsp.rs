//! LSP wing — jazykové servery, po projektech, s úklidem osiřelých a duplicit.
//!
//! Editor nebo agent spustí na každý projekt vlastní jazykový server
//! (rust-analyzer, clangd, basedpyright, tsserver, gopls, …). Ty procesy jsou
//! často drahé (rust-analyzer běžně 300 MB–2 GB) a po zavření projektu nebo
//! pádu editoru zůstávají viset.
//!
//! Politika je stejná jako u MCP wing a ze stejného důvodu:
//!  • `orphans` (výchozí) ukončí jen server, jehož ancestrální řetěz už
//!    neobsahuje živý editor/agent. Živému stroji se nic nedělá.
//!  • `duplicates` navíc ukončí nečinné nadbytečné servery stejného typu nad
//!    stejným projektem — nečinnost se měří jako CPU delta od minulého scanu,
//!    ne kumulativní CPU čas (server, který před hodinou něco počítal, je dnes
//!    klidný a kumulativní číslo to nikdy nepřizná).
//!  • `keep_per_project` (výchozí 1) říká, kolik serverů daného typu nad daným
//!    projektem se má nechat.
//!
//! Skupina je dvojice (typ serveru, projekt = cwd procesu). Díky tomu se
//! nepletou dva rust-analyzer procesy nad dvěma různými repozitáři.
//!
//! Nikdy se nezabíjí aktivní server, nikdy se nesahá na sysfs ani profily:
//! jen /proc a SIGTERM.

use crate::config::Config;
use std::collections::HashMap;
use std::fs;

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

const SIGTERM: i32 = 15;

#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Index patternu v `cfg.lsp_patterns`.
    pub group: usize,
    pub starttime: u64,
    pub cpu_ticks: u64,
    pub rss_kb: u64,
    /// Pracovní adresář = projekt. Prázdný, když ho nelze přečíst.
    pub project: String,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub processes: usize,
    pub groups: usize,
    pub orphans: usize,
    pub rss_mb: i64,
    /// `(pid, group, rss_kb, reason)`
    pub victims: Vec<(i32, usize, u64, &'static str)>,
}

pub struct LspState {
    pub last_run_ts: u64,
    pub runs: u64,
    pub killed_total: u64,
    pub freed_mb_total: i64,
    pub last_reason: String,
    pub processes: usize,
    pub groups: usize,
    pub orphans: usize,
    pub rss_mb: i64,
    /// Největší projekty: `(projekt, počet serverů, MB)`.
    pub top_projects: Vec<(String, usize, i64)>,
    pub prev_cpu: HashMap<i32, u64>,
}

pub fn init(_cfg: &Config) -> LspState {
    LspState {
        last_run_ts: 0,
        runs: 0,
        killed_total: 0,
        freed_mb_total: 0,
        last_reason: String::new(),
        processes: 0,
        groups: 0,
        orphans: 0,
        rss_mb: 0,
        top_projects: Vec::new(),
        prev_cpu: HashMap::new(),
    }
}

fn project_of(pid: i32) -> String {
    fs::read_link(format!("/proc/{pid}/cwd"))
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Zkrátí cestu pro výpis: poslední dvě komponenty.
pub fn short_project(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "?".to_string();
    }
    let parts: Vec<&str> = trimmed.rsplit('/').take(2).collect();
    match parts.len() {
        0 => "?".to_string(),
        1 => parts[0].to_string(),
        _ => format!("{}/{}", parts[1], parts[0]),
    }
}

/// PIDy živých editorů/agentů. Slouží jen k určení vlastnictví, nic se v nich nehledá.
fn live_owner_pids(cfg: &Config) -> Vec<i32> {
    let Ok(dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        if pid <= 1 || pid == std::process::id() as i32 {
            continue;
        }
        let Some(cmd) = crate::mcp::cmdline(pid) else {
            continue;
        };
        let lower = cmd.to_ascii_lowercase();
        if cfg
            .lsp_owners
            .iter()
            .any(|o| !o.is_empty() && lower.contains(&o.to_ascii_lowercase()))
        {
            out.push(pid);
        }
    }
    out
}

/// Procesy, jejichž command line odpovídá některému LSP patternu.
pub fn scan(cfg: &Config) -> Vec<Proc> {
    let mut out = Vec::new();
    if cfg.lsp_patterns.is_empty() {
        return out;
    }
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
        let Some(cmd) = crate::mcp::cmdline(pid) else {
            continue;
        };
        let lower = cmd.to_ascii_lowercase();
        let Some(group) = cfg
            .lsp_patterns
            .iter()
            .position(|p| !p.is_empty() && lower.contains(&p.to_ascii_lowercase()))
        else {
            continue;
        };
        let Some((ppid, starttime, cpu_ticks)) = crate::mcp::stat_fields(pid) else {
            continue;
        };
        // Editor sám může mít v cmdline "rust-analyzer" (např. nvim + plugin),
        // ale jazykový server poznáme podle toho, že není vlastníkem.
        out.push(Proc {
            pid,
            ppid,
            group,
            starttime,
            cpu_ticks,
            rss_kb: crate::mcp::rss_kb(pid),
            project: project_of(pid),
        });
    }
    out
}

/// Skupinový klíč: (typ serveru, projekt).
fn group_key(p: &Proc) -> (usize, String) {
    (p.group, p.project.clone())
}

/// Čisté rozhodnutí: jen data, žádné /proc čtení nad rámec vstupů, žádné kill.
pub fn plan(
    cfg: &Config,
    procs: &[Proc],
    owners: &[i32],
    prev: &HashMap<i32, u64>,
    ancestors_cache: &HashMap<i32, Vec<i32>>,
) -> Plan {
    let mut p = Plan {
        processes: procs.len(),
        rss_mb: (procs.iter().map(|x| x.rss_kb).sum::<u64>() / 1024) as i64,
        ..Plan::default()
    };

    let mut groups: Vec<(usize, String)> = procs.iter().map(group_key).collect();
    groups.sort();
    groups.dedup();
    p.groups = groups.len();

    let is_owned = |x: &Proc| {
        owners.contains(&x.ppid)
            || ancestors_cache
                .get(&x.pid)
                .map(|a| a.iter().any(|pid| owners.contains(pid)))
                .unwrap_or(false)
    };

    // Wrapper (npx/sh/node) a jeho dítě jsou jeden server: počítej jen vnějšího.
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

    if cfg.lsp_policy == "duplicates" {
        for key in &groups {
            let mut members: Vec<&Proc> = procs
                .iter()
                .filter(|x| group_key(x) == *key && !is_inner(x))
                .collect();
            let keep = cfg.lsp_keep_per_project.max(1);
            if members.len() <= keep {
                continue;
            }
            members.sort_by_key(|x| x.starttime); // nejstarší zůstává
            for extra in members.iter().skip(keep) {
                let was = prev.get(&extra.pid).copied().unwrap_or(extra.cpu_ticks);
                let delta = extra.cpu_ticks.saturating_sub(was);
                if delta > cfg.lsp_idle_ticks_max {
                    continue; // od minulého scanu počítal: pracuje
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

/// Souhrn projektů pro status.json.
fn project_summary(procs: &[Proc]) -> Vec<(String, usize, i64)> {
    let mut map: HashMap<String, (usize, u64)> = HashMap::new();
    for p in procs {
        let key = short_project(&p.project);
        let e = map.entry(key).or_insert((0, 0));
        e.0 += 1;
        e.1 += p.rss_kb;
    }
    let mut out: Vec<(String, usize, i64)> = map
        .into_iter()
        .map(|(k, (n, kb))| (k, n, (kb / 1024) as i64))
        .collect();
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out.truncate(6);
    out
}

/// Rozhodne a jednej. Vrací `(killed, freed_mb, detail)`.
pub fn enforce(cfg: &Config, st: &mut LspState, now: u64) -> (usize, i64, String) {
    let procs = scan(cfg);
    let owners = live_owner_pids(cfg);
    let anc: HashMap<i32, Vec<i32>> = procs
        .iter()
        .map(|x| (x.pid, crate::mcp::ancestors(x.pid)))
        .collect();
    let decision = plan(cfg, &procs, &owners, &st.prev_cpu, &anc);

    st.processes = decision.processes;
    st.groups = decision.groups;
    st.orphans = decision.orphans;
    st.rss_mb = decision.rss_mb;
    st.top_projects = project_summary(&procs);

    let mut killed = 0usize;
    let mut freed_kb = 0u64;
    let mut details: Vec<String> = Vec::new();
    for (pid, group, rss, reason) in &decision.victims {
        // SAFETY: SIGTERM na pid přečtený o pár řádků výš z /proc; když proces
        // mezitím zmizel, volání jen vrátí chybu.
        let rc = unsafe { kill(*pid, SIGTERM) };
        if rc == 0 {
            killed += 1;
            freed_kb += *rss;
            details.push(format!(
                "{} pid {} ({} MB, {})",
                cfg.lsp_patterns[*group],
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

/// Má se wing spustit teď? (interval + volitelná pauza v TURBO)
pub fn should_run(cfg: &Config, st: &LspState, now: u64, effective_profile: &str) -> bool {
    if !cfg.lsp_enabled {
        return false;
    }
    if cfg.lsp_pause_in_performance && effective_profile == "performance" {
        return false;
    }
    if st.last_run_ts > 0 && now.saturating_sub(st.last_run_ts) < cfg.lsp_interval_s.max(5) {
        return false;
    }
    true
}

/// Stav pro status.json.
pub fn status_json(cfg: &Config, st: &LspState, effective_profile: &str) -> String {
    let paused = cfg.lsp_pause_in_performance && effective_profile == "performance";
    let projects: Vec<String> = st
        .top_projects
        .iter()
        .map(|(name, n, mb)| format!("[\"{}\", {}, {}]", crate::sysfs::esc(name), n, mb))
        .collect();
    format!(
        "{{\"enabled\": {}, \"paused\": {}, \"policy\": \"{}\", \"processes\": {}, \"groups\": {}, \"orphans\": {}, \"rss_mb\": {}, \"runs\": {}, \"killed_total\": {}, \"freed_mb_total\": {}, \"last_reason\": \"{}\", \"interval_s\": {}, \"keep_per_project\": {}, \"projects\": [{}]}}",
        cfg.lsp_enabled,
        paused,
        crate::sysfs::esc(&cfg.lsp_policy),
        st.processes,
        st.groups,
        st.orphans,
        st.rss_mb,
        st.runs,
        st.killed_total,
        st.freed_mb_total,
        crate::sysfs::esc(&st.last_reason),
        cfg.lsp_interval_s,
        cfg.lsp_keep_per_project,
        projects.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cfg() -> Config {
        let mut c = Config::defaults(PathBuf::from("/tmp/so-test"));
        c.lsp_enabled = true;
        c.lsp_policy = "orphans".to_string();
        c.lsp_keep_per_project = 1;
        c.lsp_idle_ticks_max = 100;
        c.lsp_patterns = vec!["rust-analyzer".to_string(), "clangd".to_string()];
        c.lsp_owners = vec!["opencode".to_string(), "code".to_string()];
        c
    }

    fn proc(pid: i32, ppid: i32, group: usize, project: &str) -> Proc {
        Proc {
            pid,
            ppid,
            group,
            starttime: pid as u64,
            cpu_ticks: 10,
            rss_kb: 100 * 1024,
            project: project.to_string(),
        }
    }

    #[test]
    fn owned_server_is_never_a_victim() {
        let procs = vec![proc(100, 50, 0, "/home/u/a")];
        let mut anc = HashMap::new();
        anc.insert(100, vec![50]);
        let p = plan(&cfg(), &procs, &[50], &HashMap::new(), &anc);
        assert_eq!(p.orphans, 0);
        assert!(p.victims.is_empty());
    }

    #[test]
    fn orphan_is_a_victim() {
        let procs = vec![proc(100, 1, 0, "/home/u/a")];
        let p = plan(&cfg(), &procs, &[], &HashMap::new(), &HashMap::new());
        assert_eq!(p.orphans, 1);
        assert_eq!(p.victims[0].0, 100);
        assert_eq!(p.victims[0].3, "orphan");
    }

    #[test]
    fn wrapper_child_is_not_double_counted() {
        // node je dítě wrapperu, oba matchují pattern
        let procs = vec![proc(100, 1, 0, "/p"), proc(101, 100, 0, "/p")];
        let mut anc = HashMap::new();
        anc.insert(100, vec![]);
        anc.insert(101, vec![100]);
        let p = plan(&cfg(), &procs, &[], &HashMap::new(), &anc);
        assert_eq!(p.orphans, 1);
        assert_eq!(p.victims.len(), 1);
        assert_eq!(p.victims[0].0, 100);
    }

    #[test]
    fn same_server_over_two_projects_is_two_groups() {
        let procs = vec![
            proc(100, 50, 0, "/home/u/repo-a"),
            proc(101, 50, 0, "/home/u/repo-b"),
        ];
        let mut anc = HashMap::new();
        anc.insert(100, vec![50]);
        anc.insert(101, vec![50]);
        let p = plan(&cfg(), &procs, &[50], &HashMap::new(), &anc);
        assert_eq!(p.groups, 2);
        assert!(p.victims.is_empty());
    }

    #[test]
    fn duplicates_policy_keeps_oldest_and_spares_busy_extras() {
        let mut c = cfg();
        c.lsp_policy = "duplicates".to_string();
        let procs = vec![
            proc(100, 50, 0, "/p"), // nejstarší, zůstává
            proc(101, 50, 0, "/p"), // nečinný → victim
            proc(102, 50, 0, "/p"), // od minulého scanu počítal → zůstává
        ];
        let mut anc = HashMap::new();
        for pid in [100, 101, 102] {
            anc.insert(pid, vec![50]);
        }
        let mut prev = HashMap::new();
        prev.insert(101, 10);
        prev.insert(102, 0);
        let mut busy = procs.clone();
        busy[2].cpu_ticks = 5_000;
        let p = plan(&c, &busy, &[50], &prev, &anc);
        assert_eq!(p.victims.len(), 1);
        assert_eq!(p.victims[0].0, 101);
        assert_eq!(p.victims[0].3, "duplicate-idle");
    }

    #[test]
    fn short_project_keeps_last_two_components() {
        assert_eq!(short_project("/home/u/projekty/so"), "projekty/so");
        assert_eq!(short_project("/"), "?");
        assert_eq!(short_project(""), "?");
    }

    #[test]
    fn project_summary_sorts_by_memory() {
        let procs = vec![
            proc(1, 0, 0, "/a/small"),
            proc(2, 0, 0, "/a/big"),
            proc(3, 0, 0, "/a/big"),
        ];
        let s = project_summary(&procs);
        assert_eq!(s[0].0, "a/big");
        assert_eq!(s[0].1, 2);
    }

    #[test]
    fn should_run_respects_interval_and_pause() {
        let c = cfg();
        let mut st = init(&c);
        st.last_run_ts = 0;
        assert!(should_run(&c, &st, 1000, "normal"));
        st.last_run_ts = 1000;
        assert!(!should_run(&c, &st, 1010, "normal"));
        let mut c2 = cfg();
        c2.lsp_pause_in_performance = true;
        assert!(!should_run(&c2, &st, 9999, "performance"));
    }
}

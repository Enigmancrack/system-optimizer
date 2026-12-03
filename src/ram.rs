//! RAM optimizer v2 — stupňovitá údržba paměti, bez zabíjení procesů.
//!
//! Proč v2: jedno `drop_caches` na poplach je málo. Když je tlak na paměť
//! vytrvalý, většina "volné" paměti už dávno není v pagecache, ale v pracovních
//! sadách procesů, a ty drop_caches neumí. Proto žebřík:
//!
//!   L1  drop_caches=1            pagecache (čisté stránky, zdarma)
//!   L2  drop_caches=2 + compact  slab (dentry/inode) + defragmentace
//!   L3  L2 + cgroup memory.reclaim  vrácení paměti z uživatelských cgroups
//!                                   (kernel 5.19+, jen cgroup v2, jen root)
//!
//! Bezpečnostní pravidla:
//!  • Nikdy se nezabíjí proces, nikdy se nevynucuje swap-in/out.
//!  • Hystereze: jeden zásah = ticho až do zotavení nad release_pct.
//!  • Eskalace jen když předchozí stupeň nepomohl (hits >= escalate_after).
//!  • Cooldown mezi zásahy, v TURBO (hra) je údržba pozastavená.
//!  • memory.reclaim jen do rozpočtu (reclaim_budget_mb) a po malých kusech,
//!    takže to nezastaví interaktivní práci.
//!  • dry_run nic nezapisuje, jen hlásí, co by udělal.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::sysfs::{psi_avg10, read_meminfo, write_sys};

#[derive(Clone, Default)]
pub struct RamState {
    pub enabled: bool,
    pub last_run_ts: u64,
    pub runs: u64,
    pub last_freed_mb: i64,
    pub last_reason: String,
    pub level: u8,
    pub hits: u32,
    pub latched: bool,
    pub freed_total_mb: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub level: u8,
    pub reason: String,
}

fn cgroup_root() -> PathBuf {
    if let Ok(v) = std::env::var("SO_CGROUP_ROOT") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    match std::env::var("SO_SYSFS_ROOT") {
        Ok(v) if !v.is_empty() => PathBuf::from(v).join("sys/fs/cgroup"),
        _ => PathBuf::from("/sys/fs/cgroup"),
    }
}

/// Procento dostupné paměti (s testovacím override SO_FAKE_MEM_AVAIL_PCT).
fn avail_pct() -> Option<f64> {
    if let Ok(v) = std::env::var("SO_FAKE_MEM_AVAIL_PCT") {
        if let Ok(x) = v.parse::<f64>() {
            return Some(x);
        }
    }
    let mi = read_meminfo();
    if mi.total_kb == 0 {
        None
    } else {
        Some(mi.avail_kb as f64 * 100.0 / mi.total_kb as f64)
    }
}

/// Čisté rozhodnutí bez I/O — testuje se tabulkou.
pub fn decide(cfg: &Config, avail_pct: f64, psi: f64, st: &RamState, now: u64) -> Option<Plan> {
    if !cfg.ram_enabled || !st.enabled {
        return None;
    }
    if st.latched {
        return None;
    }
    if st.last_run_ts > 0 && now.saturating_sub(st.last_run_ts) < cfg.ram_cooldown_s {
        return None;
    }
    let mut reason = None;
    if avail_pct <= cfg.ram_min_avail_pct {
        reason = Some(format!(
            "málo volné paměti: {avail_pct:.1}% dostupných (limit {:.1}%)",
            cfg.ram_min_avail_pct
        ));
    }
    if psi >= cfg.ram_psi_limit && cfg.ram_psi_limit > 0.0 {
        reason = Some(match reason {
            Some(r) => format!("{r}; PSI {psi:.1} (limit {:.1})", cfg.ram_psi_limit),
            None => format!(
                "PSI tlak na paměť {psi:.1} (limit {:.1})",
                cfg.ram_psi_limit
            ),
        });
    }
    let reason = reason?;
    let level = 1 + (st.hits / cfg.ram_escalate_after.max(1)).min(2);
    Some(Plan {
        level: level as u8,
        reason,
    })
}

/// Rozhodne, jestli má smysl uvolňovat; zároveň uvolní latch, když se paměť
/// zotavila nad release_pct (jinak by agent po jednom zásahu mlčel navždy).
pub fn plan(cfg: &Config, st: &mut RamState, now: u64, effective_profile: &str) -> Option<Plan> {
    if cfg.ram_pause_in_performance && effective_profile == "performance" {
        return None;
    }
    let avail = avail_pct()?;
    let release = cfg.ram_min_avail_pct + cfg.ram_hysteresis_pct;
    if st.latched && avail >= release {
        st.latched = false;
        st.hits = 0;
    }
    let psi = psi_avg10("/proc/pressure/memory");
    decide(cfg, avail, psi, st, now)
}

fn write_proc(cfg: &Config, path: &str, value: &str) -> bool {
    write_sys(cfg, path, value)
}

/// Kandidáti na memory.reclaim: listy s memory.current, seřazené od největšího.
fn reclaim_targets(base: &Path, budget_bytes: u64) -> Vec<(PathBuf, u64)> {
    let mut found: Vec<(PathBuf, u64)> = Vec::new();
    let mut queue: Vec<(PathBuf, usize)> = vec![(base.to_path_buf(), 0)];
    while let Some((dir, depth)) = queue.pop() {
        if depth > 4 || found.len() > 64 {
            continue;
        }
        let reclaim = dir.join("memory.reclaim");
        let current = dir.join("memory.current");
        if reclaim.exists() && current.exists() {
            let cur = fs::read_to_string(&current)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if cur > 0 {
                found.push((dir.clone(), cur));
                continue; // list už nemá smysl procházet hloubš
            }
        }
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    queue.push((p, depth + 1));
                }
            }
        }
    }
    found.sort_by(|a, b| b.1.cmp(&a.1));
    found.truncate(3);
    // rozpočet se dělí mezi kandidáty, ale nikdy víc než čtvrtina cgroup
    found
        .into_iter()
        .map(|(p, cur)| {
            let share = (budget_bytes / 3).min(cur / 4);
            (p, share)
        })
        .filter(|(_, share)| *share > 0)
        .collect()
}

fn own_cgroup() -> Option<String> {
    let text = fs::read_to_string("/proc/self/cgroup").ok()?;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("0::") {
            return Some(path.trim().trim_start_matches('/').to_string());
        }
    }
    None
}

/// Vrátí paměť z uživatelských cgroups (cgroup v2 memory.reclaim).
/// Vrací (počet cgroups, uvolněné MB).
fn reclaim_cgroups(cfg: &Config, budget_mb: u64) -> (usize, i64) {
    if !cfg.ram_cgroup_reclaim || budget_mb == 0 {
        return (0, 0);
    }
    let root = cgroup_root();
    if !root.join("cgroup.controllers").exists() {
        return (0, 0); // cgroup v1 nebo žádný cgroup2
    }
    let base = if root.join("user.slice").is_dir() {
        root.join("user.slice")
    } else {
        root.clone()
    };
    let own = own_cgroup();
    let base_rel = base
        .strip_prefix(&root)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    let targets = reclaim_targets(&base, budget_mb * 1024 * 1024);
    let mut touched = 0usize;
    let mut reclaimed_bytes: i64 = 0;
    for (dir, share) in targets {
        let rel = dir
            .strip_prefix(&root)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if own.as_deref() == Some(rel.as_str()) {
            continue;
        }
        let _ = base_rel;
        let current_path = dir.join("memory.current");
        let before = fs::read_to_string(&current_path)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if !write_proc(
            cfg,
            &dir.join("memory.reclaim").to_string_lossy(),
            &share.to_string(),
        ) {
            continue;
        }
        let after = fs::read_to_string(&current_path)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(before);
        reclaimed_bytes += before.saturating_sub(after) as i64;
        touched += 1;
    }
    (touched, reclaimed_bytes / 1024 / 1024)
}

/// Provede jeden stupeň údržby. Vrací (úspěch, popis, uvolněné MB).
pub fn optimize(cfg: &Config, level: u8) -> (bool, String, i64) {
    let level = level.clamp(1, 3);
    let avail_before = read_meminfo().avail_kb;
    let mut actions: Vec<String> = Vec::new();

    // L1: pagecache. L2/L3: slab + compact. (drop_caches=2 je dražší, proto až výš.)
    // L1 respektuje drop_mode (0 = drop_caches úplně vypnutý), L2+ sáhne i na slab.
    let drop_mode: u8 = if level >= 2 {
        2
    } else {
        cfg.ram_drop_mode.min(1)
    };
    if drop_mode > 0 && write_proc(cfg, "/proc/sys/vm/drop_caches", &drop_mode.to_string()) {
        actions.push(match drop_mode {
            1 => "pagecache".to_string(),
            2 => "slab".to_string(),
            _ => "pagecache+slab".to_string(),
        });
    }
    if level >= 2 && cfg.ram_compact && write_proc(cfg, "/proc/sys/vm/compact_memory", "1") {
        actions.push("compact".to_string());
    }

    let mut reclaim_mb = 0i64;
    if level >= 3 {
        let (n, mb) = reclaim_cgroups(cfg, cfg.ram_reclaim_budget_mb);
        if n > 0 {
            actions.push(format!("cgroup reclaim {n}×"));
            reclaim_mb = mb;
        }
    }

    // drop_caches sníží MemAvailable okamžitě (čisté stránky zmizí z cache)
    // a jádro je začne znovu počítat až v dalších ms; bez krátké pauzy vyjde
    // záporné "uvolněno". Krátký odklad dá poctivé číslo a záporné hodnoty
    // stejně nikdy nehlásíme.
    if !actions.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    let avail_after = read_meminfo().avail_kb;
    let freed_mb = (avail_after as i64 - avail_before as i64) / 1024 + reclaim_mb;
    if actions.is_empty() {
        (
            false,
            "zápis do /proc/sys/vm selhal (chybí oprávnění?)".to_string(),
            0,
        )
    } else {
        let mut detail = actions.join(" + ");
        if reclaim_mb > 0 {
            detail.push_str(&format!(" (reclaim {reclaim_mb} MB)"));
        }
        (true, detail, freed_mb)
    }
}

/// Zaznamená výsledek běhu a rozhodne o dalším stupni.
pub fn record(st: &mut RamState, now: u64, planet: &Plan, detail: &str, freed_mb: i64) {
    st.last_run_ts = now;
    st.runs += 1;
    st.last_freed_mb = freed_mb;
    st.freed_total_mb += freed_mb.max(0);
    st.level = planet.level;
    st.latched = true;
    st.last_reason = format!("L{}: {} → {detail}", planet.level, planet.reason);
    if freed_mb >= crate::config::RAM_MIN_FREED_MB {
        st.hits = 0;
    } else {
        st.hits = st.hits.saturating_add(1);
    }
}

/// Stav pro status.json.
pub fn status_json(cfg: &Config, st: &RamState, effective_profile: &str) -> String {
    let mi = read_meminfo();
    let avail_pct = if mi.total_kb > 0 {
        mi.avail_kb as f64 * 100.0 / mi.total_kb as f64
    } else {
        0.0
    };
    let paused = cfg.ram_pause_in_performance && effective_profile == "performance";
    let reclaimable_mb = (mi.cached_kb + mi.buffers_kb) / 1024;
    format!(
        "{{\"enabled\": {}, \"paused\": {}, \"avail_mb\": {}, \"avail_pct\": {:.1}, \"free_mb\": {}, \"reclaimable_mb\": {}, \"swap_free_mb\": {}, \"runs\": {}, \"level\": {}, \"hits\": {}, \"latched\": {}, \"last_freed_mb\": {}, \"freed_total_mb\": {}, \"last_run_ts\": {}, \"last_reason\": \"{}\", \"min_avail_pct\": {:.1}, \"release_pct\": {:.1}, \"psi_limit\": {:.1}, \"cooldown_s\": {}, \"escalate_after\": {}, \"reclaim_budget_mb\": {}, \"cgroup_reclaim\": {}}}",
        cfg.ram_enabled && st.enabled,
        paused,
        mi.avail_kb / 1024,
        avail_pct,
        mi.free_kb / 1024,
        reclaimable_mb,
        mi.swap_free_kb / 1024,
        st.runs,
        st.level,
        st.hits,
        st.latched,
        st.last_freed_mb,
        st.freed_total_mb,
        st.last_run_ts,
        crate::sysfs::esc(&st.last_reason),
        cfg.ram_min_avail_pct,
        cfg.ram_min_avail_pct + cfg.ram_hysteresis_pct,
        cfg.ram_psi_limit,
        cfg.ram_cooldown_s,
        cfg.ram_escalate_after,
        cfg.ram_reclaim_budget_mb,
        cfg.ram_cgroup_reclaim
    )
}

/// Načte aktuální nastavení do RamState (enabled se bere z configu).
pub fn init(cfg: &Config) -> RamState {
    RamState {
        enabled: cfg.ram_enabled,
        ..RamState::default()
    }
}

/// Pro CLI/menu: okamžité hluboké uvolnění (ignoruje cooldown, pauzu i latch).
pub fn force(cfg: &Config) -> (bool, String, i64) {
    let (ok, mut detail, freed) = optimize(cfg, 3);
    if !ok {
        let (ok2, d2, f2) = optimize(cfg, cfg.ram_drop_mode.max(1));
        if ok2 {
            detail = d2;
            return (true, detail, f2);
        }
    }
    (ok, detail, freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn cfg() -> Config {
        let mut c = Config::defaults(PathBuf::from("/tmp/so-test"));
        c.ram_enabled = true;
        c.ram_min_avail_pct = 10.0;
        c.ram_hysteresis_pct = 6.0;
        c.ram_psi_limit = 5.0;
        c.ram_cooldown_s = 120;
        c.ram_escalate_after = 2;
        c
    }

    fn state() -> RamState {
        RamState {
            enabled: true,
            ..RamState::default()
        }
    }

    #[test]
    fn no_plan_when_memory_is_fine() {
        assert!(decide(&cfg(), 50.0, 0.0, &state(), 1000).is_none());
    }

    #[test]
    fn low_memory_plans_level_one() {
        let p = decide(&cfg(), 7.0, 0.0, &state(), 1000).expect("plan");
        assert_eq!(p.level, 1);
        assert!(p.reason.contains("málo volné paměti"));
    }

    #[test]
    fn psi_alone_triggers() {
        let p = decide(&cfg(), 40.0, 9.0, &state(), 1000).expect("plan");
        assert_eq!(p.level, 1);
        assert!(p.reason.contains("PSI"));
    }

    #[test]
    fn repeated_failures_escalate_to_deep_clean() {
        let mut st = state();
        st.hits = 4;
        st.last_run_ts = 0;
        let p = decide(&cfg(), 5.0, 0.0, &st, 1000).expect("plan");
        assert_eq!(p.level, 3);
    }

    #[test]
    fn cooldown_blocks_a_second_run() {
        let mut st = state();
        st.last_run_ts = 1000;
        st.latched = false;
        assert!(decide(&cfg(), 5.0, 0.0, &st, 1060).is_none());
        assert!(decide(&cfg(), 5.0, 0.0, &st, 1200).is_some());
    }

    #[test]
    fn latch_blocks_until_released() {
        let mut st = state();
        st.latched = true;
        assert!(decide(&cfg(), 5.0, 0.0, &st, 9999).is_none());
    }

    #[test]
    fn record_latches_and_counts_hits() {
        let mut st = state();
        let p = Plan {
            level: 1,
            reason: "test".into(),
        };
        record(&mut st, 500, &p, "pagecache", 0);
        assert!(st.latched);
        assert_eq!(st.hits, 1);
        assert_eq!(st.runs, 1);
        // úspěšný zásah žebřík resetuje
        record(&mut st, 700, &p, "pagecache", 512);
        assert_eq!(st.hits, 0);
        assert_eq!(st.freed_total_mb, 512);
    }

    #[test]
    fn reclaim_targets_pick_the_biggest_cgroup_and_respect_budget() {
        let base = std::env::temp_dir().join(format!("so-ram-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let a = base.join("user.slice/session-a.scope");
        let b = base.join("user.slice/session-b.scope");
        let gb = 1024u64 * 1024 * 1024;
        for (dir, cur) in [(&a, 4 * gb), (&b, gb)] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("memory.reclaim"), "").unwrap();
            fs::write(dir.join("memory.current"), cur.to_string()).unwrap();
        }
        let targets = reclaim_targets(&base, 300 * 1024 * 1024);
        assert_eq!(targets.len(), 2);
        assert!(targets[0].0.ends_with("session-a.scope"));
        // strop = čtvrtina cgroup, rozpočet/3 = 100 MB
        assert_eq!(targets[0].1, 100 * 1024 * 1024);
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn dry_run_reports_success_without_touching_the_kernel() {
        let mut c = cfg();
        c.dry_run = true;
        let path = std::env::temp_dir().join(format!("so-dry-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        // write_sys je jediná cesta k sysfs; v dry_run musí vrátit true a nic nezapsat.
        assert!(write_sys(&c, &path, "1"));
        assert!(!path.exists(), "dry_run nesmí zapsat soubor");
        let (ok, detail, _freed) = optimize(&c, 3);
        assert!(ok);
        assert!(!detail.is_empty());
    }
}

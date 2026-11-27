//! RAM optimizer — průběžná údržba paměti bez zabíjení procesů.
//!
//! Princip (bezpečný, "bez mazání"):
//!  • Sleduje dostupnou paměť a PSI tlak na paměť.
//!  • Při nedostatku: drop_caches (jen čisté cache) + compact_memory + madvise.
//!  • Nikdy nekilluje procesy, nikdy nevynucuje swap-in/out.
//!  • V TURBO režimu (hra) je ve výchozím stavu pozastaven, aby hra neškytala.
//!  • Cooldown, aby se to neopakovalo pořád dokola.

use crate::config::Config;
use crate::sysfs::{psi_avg10, read_meminfo, write_sys};

#[derive(Clone, Default)]
pub struct RamState {
    pub enabled: bool,
    pub last_run_ts: u64,
    pub runs: u64,
    pub last_freed_mb: i64,
    pub last_reason: String,
}

/// Provede jedno uvolnění paměti. Vrací popis toho, co se stalo.
pub fn optimize(cfg: &Config, drop_mode: u8, compact: bool) -> (bool, String, i64) {
    let avail_before = read_meminfo().avail_kb;

    let mut actions: Vec<String> = Vec::new();
    if drop_mode > 0 {
        // 1 = pagecache, 2 = dentries+inodes, 3 = oboje
        let mode = drop_mode.to_string();
        if write_sys(cfg, "/proc/sys/vm/drop_caches", &mode) {
            actions.push(match drop_mode {
                1 => "pagecache".to_string(),
                2 => "slab".to_string(),
                _ => "pagecache+slab".to_string(),
            });
        }
    }
    if compact && write_sys(cfg, "/proc/sys/vm/compact_memory", "1") {
        actions.push("compact".to_string());
    }

    let avail_after = read_meminfo().avail_kb;
    let freed_mb = (avail_after as i64 - avail_before as i64) / 1024;
    if actions.is_empty() {
        (
            false,
            "zápis do /proc/sys/vm selhal (chybí oprávnění?)".to_string(),
            0,
        )
    } else {
        (true, actions.join(" + "), freed_mb)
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

/// Rozhodne, jestli má smysl uvolňovat (a proč). Vrací důvod, nebo None.
pub fn should_run(
    cfg: &Config,
    st: &RamState,
    now: u64,
    effective_profile: &str,
) -> Option<String> {
    if !cfg.ram_enabled || !st.enabled {
        return None;
    }
    if cfg.ram_pause_in_performance && effective_profile == "performance" {
        return None;
    }
    if st.last_run_ts > 0 && now.saturating_sub(st.last_run_ts) < cfg.ram_cooldown_s {
        return None;
    }
    let avail_pct = avail_pct()?;
    let psi = psi_avg10("/proc/pressure/memory");

    if avail_pct <= cfg.ram_min_avail_pct {
        return Some(format!(
            "málo volné paměti: {:.1}% dostupných (limit {:.1}%)",
            avail_pct, cfg.ram_min_avail_pct
        ));
    }
    if psi >= cfg.ram_psi_limit && cfg.ram_psi_limit > 0.0 {
        return Some(format!(
            "PSI tlak na paměť {:.1} (limit {:.1})",
            psi, cfg.ram_psi_limit
        ));
    }
    None
}

/// Zaznamená výsledek běhu do stavu.
pub fn record(st: &mut RamState, now: u64, reason: &str, detail: &str, freed_mb: i64) {
    st.last_run_ts = now;
    st.runs += 1;
    st.last_freed_mb = freed_mb;
    st.last_reason = format!("{reason} → {detail}");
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
        "{{\"enabled\": {}, \"paused\": {}, \"avail_mb\": {}, \"avail_pct\": {:.1}, \"free_mb\": {}, \"reclaimable_mb\": {}, \"swap_free_mb\": {}, \"runs\": {}, \"last_freed_mb\": {}, \"last_run_ts\": {}, \"last_reason\": \"{}\", \"min_avail_pct\": {:.1}, \"psi_limit\": {:.1}, \"cooldown_s\": {}}}",
        cfg.ram_enabled && st.enabled,
        paused,
        mi.avail_kb / 1024,
        avail_pct,
        mi.free_kb / 1024,
        reclaimable_mb,
        mi.swap_free_kb / 1024,
        st.runs,
        st.last_freed_mb,
        st.last_run_ts,
        crate::sysfs::esc(&st.last_reason),
        cfg.ram_min_avail_pct,
        cfg.ram_psi_limit,
        cfg.ram_cooldown_s
    )
}

/// Načte aktuální nastavení do RamState (enabled se bere z configu).
pub fn init(cfg: &Config) -> RamState {
    RamState {
        enabled: cfg.ram_enabled,
        ..RamState::default()
    }
}

/// Pro CLI/menu: okamžité uvolnění (ignoruje cooldown i pauzu).
pub fn force(cfg: &Config) -> (bool, String, i64) {
    optimize(cfg, cfg.ram_drop_mode.max(1), cfg.ram_compact)
}

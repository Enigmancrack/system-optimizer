//! Sysfs/procfs vrstva: čtení/zápisy, profily, snapshot/restore, baseline sysctl.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;

pub const PROFILES: [&str; 4] = ["eco", "normal", "performance", "boost"];

pub fn valid_profile(p: &str) -> bool {
    PROFILES.contains(&p)
}

/// Priorita profilu při držení (performance > normal > eco).
pub fn rank(p: &str) -> i32 {
    match p {
        "performance" | "boost" => 3,
        "normal" => 2,
        "eco" => 1,
        _ => 0,
    }
}

pub fn read_file<P: AsRef<Path>>(p: P) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

pub fn read_u64<P: AsRef<Path>>(p: P) -> u64 {
    read_file(p)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

pub fn on_battery() -> bool {
    on_battery_at(Path::new("/sys"))
}

fn on_battery_at(sysfs_root: &Path) -> bool {
    let supplies = match fs::read_dir(sysfs_root.join("class/power_supply")) {
        Ok(supplies) => supplies,
        Err(_) => return false,
    };
    let mut battery_discharging = false;
    let mut external_power_online = false;
    for supply in supplies.flatten() {
        let path = supply.path();
        let kind = read_file(path.join("type")).unwrap_or_default();
        if kind == "Battery" {
            battery_discharging |= read_file(path.join("status")).as_deref() == Some("Discharging");
        } else if read_file(path.join("online")).as_deref() == Some("1") {
            external_power_online = true;
        }
    }
    battery_discharging && !external_power_online
}

/// Hodnoty z /proc/meminfo v kB (0 = položka nedostupná).
#[derive(Clone, Copy, Default)]
pub struct MemInfo {
    pub total_kb: u64,
    pub avail_kb: u64,
    pub free_kb: u64,
    pub cached_kb: u64,
    pub buffers_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
}

pub fn read_meminfo() -> MemInfo {
    let mut m = MemInfo::default();
    if let Ok(mi) = fs::read_to_string("/proc/meminfo") {
        let get = |k: &str| -> u64 {
            mi.lines()
                .find(|l| l.starts_with(k))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|x| x.parse::<u64>().ok())
                .unwrap_or(0)
        };
        m = MemInfo {
            total_kb: get("MemTotal:"),
            avail_kb: get("MemAvailable:"),
            free_kb: get("MemFree:"),
            cached_kb: get("Cached:"),
            buffers_kb: get("Buffers:"),
            swap_total_kb: get("SwapTotal:"),
            swap_free_kb: get("SwapFree:"),
        };
    }
    m
}

/// PSI "avg10" hodnota z /proc/pressure/<resource>.
pub fn psi_avg10(path: &str) -> f64 {
    read_file(path)
        .and_then(|s| {
            s.lines().next().and_then(|l| {
                l.split_whitespace()
                    .find(|w| w.starts_with("avg10="))
                    .and_then(|w| w[6..].parse::<f64>().ok())
            })
        })
        .unwrap_or(0.0)
}

fn write_raw<P: AsRef<Path>>(p: P, val: &str) -> bool {
    fs::write(p, format!("{val}\n")).is_ok()
}

/// Zápis respektující dry_run (testovací režim nic nezapisuje).
pub fn write_sys<P: AsRef<Path>>(cfg: &Config, p: P, val: &str) -> bool {
    if cfg.dry_run {
        return true;
    }
    write_raw(p, val)
}

pub fn policy_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(rd) = fs::read_dir("/sys/devices/system/cpu/cpufreq") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("policy") {
                v.push(e.path());
            }
        }
    }
    v.sort();
    v
}

const NO_TURBO: &str = "/sys/devices/system/cpu/intel_pstate/no_turbo";
const MAX_PCT: &str = "/sys/devices/system/cpu/intel_pstate/max_perf_pct";
const GPU_MIN: &str = "/sys/class/drm/card0/gt_min_freq_mhz";
const GPU_MAX: &str = "/sys/class/drm/card0/gt_max_freq_mhz";
pub const GPU_CUR: &str = "/sys/class/drm/card0/gt_cur_freq_mhz";

/// Hodnoty zachycené při startu démona — obnoví se při jeho ukončení.
#[derive(Clone, Default)]
pub struct Snapshot {
    pub gov: String,
    pub epp: String,
    pub min_freq: String,
    pub no_turbo: String,
    pub max_pct: String,
    pub gpu_min: String,
}

pub fn read_snapshot() -> Snapshot {
    let mut s = Snapshot::default();
    if let Some(p) = policy_dirs().first() {
        s.gov = read_file(p.join("scaling_governor")).unwrap_or_default();
        s.epp = read_file(p.join("energy_performance_preference")).unwrap_or_default();
        s.min_freq = read_file(p.join("scaling_min_freq")).unwrap_or_default();
    }
    s.no_turbo = read_file(NO_TURBO).unwrap_or_default();
    s.max_pct = read_file(MAX_PCT).unwrap_or_default();
    s.gpu_min = read_file(GPU_MIN).unwrap_or_default();
    s
}

struct ProfileSpec {
    gov: &'static str,
    epp: &'static str,
    min_freq: Option<&'static str>,
    no_turbo: Option<&'static str>,
    max_pct: Option<&'static str>,
    gpu_lock: bool,
}

pub fn read_no_turbo() -> String {
    read_file(NO_TURBO).unwrap_or_default()
}

pub fn read_max_pct() -> String {
    read_file(MAX_PCT).unwrap_or_default()
}

fn compatible_policy_value(
    policy: &Path,
    current_name: &str,
    available_name: &str,
    requested: &str,
    snapshot: &str,
) -> String {
    let available_path = policy.join(available_name);
    let Some(available) = read_file(available_path) else {
        return requested.to_string();
    };
    let options: Vec<&str> = available.split_whitespace().collect();
    if options.contains(&requested) {
        requested.to_string()
    } else if options.contains(&snapshot) {
        snapshot.to_string()
    } else if let Some(first) = options.first() {
        (*first).to_string()
    } else {
        read_file(policy.join(current_name)).unwrap_or_else(|| requested.to_string())
    }
}

fn desired_min_freq(policy: &Path, requested: Option<&str>, snap: &Snapshot) -> Option<String> {
    let value = requested.or_else(|| snap_min_freq(snap))?;
    let mut freq = value.parse::<u64>().ok()?;
    if requested.is_some() {
        let min = read_u64(policy.join("cpuinfo_min_freq"));
        let max = read_u64(policy.join("cpuinfo_max_freq"));
        if min > 0 {
            freq = freq.max(min);
        }
        if max > 0 {
            freq = freq.min(max);
        }
    }
    Some(freq.to_string())
}

fn snap_min_freq(snap: &Snapshot) -> Option<&str> {
    if snap.min_freq.is_empty() {
        None
    } else {
        Some(snap.min_freq.as_str())
    }
}

fn spec(profile: &str) -> ProfileSpec {
    match profile {
        // POZOR: měřeno na i5-8350U (18 W PL1, intel_pstate active):
        // governor=performance + EPP=performance byl o 7 % (1T) a 19 % (8T) POMALEJŠÍ
        // než powersave + balance_performance — "performance" drží na maxu i nečinná
        // jádra, balík narazí do PL1 a všechno se podtaktuje. Proto performance =
        // HWP (powersave + balance_performance) + vyšší minimum (nižší latence
        // probuzení) + GPU lock. Sustained výkon zůstává na úrovni normal.
        "performance" => ProfileSpec {
            gov: "powersave",
            epp: "balance_performance",
            min_freq: Some("800000"),
            no_turbo: Some("0"),
            max_pct: Some("100"),
            gpu_lock: true,
        },
        // CPU-only boost pro auto-boost: stejné HWP nastavení jako performance,
        // ale BEZ GPU locku — kompilace/render nemá držet iGPU na 1,1 GHz.
        "boost" => ProfileSpec {
            gov: "powersave",
            epp: "balance_performance",
            min_freq: Some("800000"),
            no_turbo: Some("0"),
            max_pct: Some("100"),
            gpu_lock: false,
        },
        "eco" => ProfileSpec {
            gov: "powersave",
            epp: "power",
            min_freq: None,
            no_turbo: None,
            max_pct: None,
            gpu_lock: false,
        },
        _ => ProfileSpec {
            gov: "powersave",
            epp: "balance_performance",
            min_freq: None,
            no_turbo: Some("0"),
            max_pct: Some("100"),
            gpu_lock: false,
        },
    }
}

/// Rozdíly mezi požadovaným profilem (s ohledem na teplotní pojistku) a realitou.
/// Kontrolují se VŠECHNY policy, ne jen první — jiný nástroj může přepsat jen část.
pub fn profile_drift(cfg: &Config, profile: &str, snap: &Snapshot, thermal: bool) -> Vec<String> {
    let sp = spec(profile);
    let mut d: Vec<String> = Vec::new();
    for p in policy_dirs() {
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let wanted_gov = compatible_policy_value(
            &p,
            "scaling_governor",
            "scaling_available_governors",
            sp.gov,
            &snap.gov,
        );
        let cur_gov = read_file(p.join("scaling_governor")).unwrap_or_default();
        if cur_gov != wanted_gov {
            d.push(format!("{name}:gov"));
        }
        let epp = p.join("energy_performance_preference");
        if epp.exists() {
            let wanted_epp = compatible_policy_value(
                &p,
                "energy_performance_preference",
                "energy_performance_available_preferences",
                sp.epp,
                &snap.epp,
            );
            let cur = read_file(&epp).unwrap_or_default();
            if cur != wanted_epp {
                d.push(format!("{name}:epp"));
            }
        }
        let cur_min = read_file(p.join("scaling_min_freq")).unwrap_or_default();
        if let Some(want_min) = desired_min_freq(&p, sp.min_freq, snap) {
            if !cur_min.is_empty() && cur_min != want_min {
                d.push(format!("{name}:min_freq"));
            }
        }
    }
    if let Some(w) = sp.no_turbo {
        let cur = read_no_turbo();
        if !cur.is_empty() && cur != w {
            d.push("no_turbo".to_string());
        }
    }
    let want_max = if thermal && cfg.thermal_max_pct > 0 {
        Some(cfg.thermal_max_pct.to_string())
    } else {
        sp.max_pct.map(|s| s.to_string())
    };
    if let Some(w) = want_max {
        let cur = read_max_pct();
        if !cur.is_empty() && cur != w {
            d.push("max_perf_pct".to_string());
        }
    }
    d
}

pub fn apply_profile(cfg: &Config, profile: &str, snap: &Snapshot, thermal: bool) {
    let sp = spec(profile);
    let mut fails = 0u32;
    for p in policy_dirs() {
        let wanted_gov = compatible_policy_value(
            &p,
            "scaling_governor",
            "scaling_available_governors",
            sp.gov,
            &snap.gov,
        );
        if !write_sys(cfg, p.join("scaling_governor"), &wanted_gov) {
            fails += 1;
        }
        let epp = p.join("energy_performance_preference");
        if epp.exists() {
            let wanted_epp = compatible_policy_value(
                &p,
                "energy_performance_preference",
                "energy_performance_available_preferences",
                sp.epp,
                &snap.epp,
            );
            if !write_sys(cfg, &epp, &wanted_epp) {
                fails += 1;
            }
        }
        if let Some(want_min) = desired_min_freq(&p, sp.min_freq, snap) {
            if !write_sys(cfg, p.join("scaling_min_freq"), &want_min) {
                fails += 1;
            }
        }
    }
    if let Some(v) = sp.no_turbo {
        if Path::new(NO_TURBO).exists() && !write_sys(cfg, NO_TURBO, v) {
            fails += 1;
        }
    }
    let max_pct = if thermal && cfg.thermal_max_pct > 0 {
        Some(cfg.thermal_max_pct.to_string())
    } else {
        sp.max_pct.map(|s| s.to_string())
    };
    if let Some(v) = max_pct {
        if Path::new(MAX_PCT).exists() && !write_sys(cfg, MAX_PCT, &v) {
            fails += 1;
        }
    }
    if Path::new(GPU_MIN).exists() {
        if sp.gpu_lock {
            let mx = read_file(GPU_MAX).unwrap_or_default();
            if !mx.is_empty() {
                write_sys(cfg, GPU_MIN, &mx);
            }
        } else if !snap.gpu_min.is_empty() {
            write_sys(cfg, GPU_MIN, &snap.gpu_min);
        }
    }
    if fails > 0 {
        eprintln!("[so] apply profilu {profile}: {fails} zápisů selhalo");
    }
}

/// Srovná snapshot pořízený uprostřed TURBO: EPP performance a GPU lock
/// (gt_min == gt_max) nejsou původní stav. Vrací true, když se něco změnilo.
pub fn normalize_snapshot(snap: &mut Snapshot) -> bool {
    let mut changed = false;
    if snap.epp == "performance" {
        snap.epp = "balance_performance".to_string();
        changed = true;
    }
    let gmin = snap.gpu_min.parse::<u64>().unwrap_or(0);
    let gmax = read_u64(GPU_MAX);
    if gmin > 0 && gmax > 0 && gmin >= gmax {
        snap.gpu_min = "300".to_string();
        changed = true;
    }
    changed
}

pub fn restore_snapshot(cfg: &Config, snap: &Snapshot) {
    for p in policy_dirs() {
        if !snap.gov.is_empty() {
            write_sys(cfg, p.join("scaling_governor"), &snap.gov);
        }
        if !snap.epp.is_empty() {
            let epp = p.join("energy_performance_preference");
            if epp.exists() {
                write_sys(cfg, &epp, &snap.epp);
            }
        }
        if !snap.min_freq.is_empty() {
            write_sys(cfg, p.join("scaling_min_freq"), &snap.min_freq);
        }
    }
    if !snap.no_turbo.is_empty() {
        write_sys(cfg, NO_TURBO, &snap.no_turbo);
    }
    if !snap.max_pct.is_empty() {
        write_sys(cfg, MAX_PCT, &snap.max_pct);
    }
    if !snap.gpu_min.is_empty() && Path::new(GPU_MIN).exists() {
        write_sys(cfg, GPU_MIN, &snap.gpu_min);
    }
}

fn sysctl_path(key: &str) -> String {
    format!("/proc/sys/{}", key.replace('.', "/"))
}

/// Vrátí seznam klíčů, které nedrží požadovanou hodnotu.
pub fn sysctl_check(cfg: &Config) -> Vec<String> {
    let mut drift = Vec::new();
    for (k, v) in &cfg.sysctl {
        match read_file(sysctl_path(k)) {
            Some(cur) => {
                if &cur != v {
                    drift.push(k.clone());
                }
            }
            None => drift.push(format!("{k} (nedostupné)")),
        }
    }
    drift
}

/// Zapíše všechny baseline hodnoty; vrátí počet úspěšných.
pub fn sysctl_apply(cfg: &Config) -> usize {
    let mut n = 0;
    for (k, v) in &cfg.sysctl {
        if write_sys(cfg, sysctl_path(k), v) {
            n += 1;
        } else {
            eprintln!("[so] baseline: zápis {k}={v} selhal");
        }
    }
    n
}

/// Počet HW throttling událostí od bootu (kernel čítače, nezávislé na senzorech):
/// package (cpu0) + součet core_throttle_count přes všechna jádra. None = kernel je nevystavuje.
pub fn read_throttle_count() -> Option<u64> {
    let base = std::path::Path::new("/sys/devices/system/cpu");
    let mut total: Option<u64> = None;
    for e in fs::read_dir(base).ok()?.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        if !n.starts_with("cpu") || !n[3..].bytes().all(|b| b.is_ascii_digit()) || n.len() == 3 {
            continue;
        }
        let d = e.path().join("thermal_throttle");
        let core = read_file(d.join("core_throttle_count")).and_then(|v| v.parse::<u64>().ok());
        let pkg = if &*n == "cpu0" {
            read_file(d.join("package_throttle_count")).and_then(|v| v.parse::<u64>().ok())
        } else {
            None
        };
        for v in [core, pkg].into_iter().flatten() {
            *total.get_or_insert(0) += v;
        }
    }
    total
}

/// Teplota CPU (coretemp, package = temp1_input), °C.
pub fn read_temp() -> Option<f64> {
    let rd = fs::read_dir("/sys/class/hwmon").ok()?;
    for e in rd.flatten() {
        let p = e.path();
        if read_file(p.join("name")).as_deref() == Some("coretemp") {
            if let Some(v) = read_file(p.join("temp1_input")) {
                if let Ok(x) = v.parse::<f64>() {
                    return Some(round1(x / 1000.0));
                }
            }
        }
    }
    None
}

pub fn round1(x: f64) -> f64 {
    if x.is_finite() {
        (x * 10.0).round() / 10.0
    } else {
        0.0
    }
}

/// Číslo s jedním desetinným místem, bezpečné pro JSON (žádné NaN/inf).
pub fn f1(x: f64) -> String {
    format!("{:.1}", if x.is_finite() { x } else { 0.0 })
}

pub fn now_epoch() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Minimalistické escapování řetězce pro JSON.
pub fn esc(s: &str) -> String {
    let mut r = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => r.push_str("\\\""),
            '\\' => r.push_str("\\\\"),
            '\n' | '\r' | '\t' => r.push(' '),
            c if (c as u32) < 0x20 => r.push(' '),
            c => r.push(c),
        }
    }
    r
}

/// GID skupiny podle jména (parsování /etc/group — std-only).
pub fn group_id(name: &str) -> Option<u32> {
    let g = fs::read_to_string("/etc/group").ok()?;
    for line in g.lines() {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() >= 3 && f[0] == name {
            return f[2].parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_sysfs_root() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "system-optimizer-sysfs-{}-{unique}",
            std::process::id()
        ));
        let battery = root.join("class/power_supply/BAT0");
        fs::create_dir_all(&battery).unwrap();
        fs::write(battery.join("type"), "Battery\n").unwrap();
        fs::write(battery.join("status"), "Discharging\n").unwrap();
        root
    }

    #[test]
    fn detects_discharging_battery() {
        let root = test_sysfs_root();
        assert!(on_battery_at(&root));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn external_power_overrides_battery_status() {
        let root = test_sysfs_root();
        let ac = root.join("class/power_supply/AC");
        fs::create_dir_all(&ac).unwrap();
        fs::write(ac.join("type"), "Mains\n").unwrap();
        fs::write(ac.join("online"), "1\n").unwrap();
        assert!(!on_battery_at(&root));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profile_settings_fall_back_to_supported_hardware_values() {
        let root = test_sysfs_root();
        let policy = root.join("policy0");
        fs::create_dir_all(&policy).unwrap();
        fs::write(
            policy.join("scaling_available_governors"),
            "schedutil performance\n",
        )
        .unwrap();
        fs::write(policy.join("scaling_governor"), "schedutil\n").unwrap();
        fs::write(
            policy.join("energy_performance_available_preferences"),
            "balance_power balance_performance\n",
        )
        .unwrap();
        fs::write(
            policy.join("energy_performance_preference"),
            "balance_power\n",
        )
        .unwrap();
        fs::write(policy.join("cpuinfo_min_freq"), "1200000\n").unwrap();
        fs::write(policy.join("cpuinfo_max_freq"), "4200000\n").unwrap();

        assert_eq!(
            compatible_policy_value(
                &policy,
                "scaling_governor",
                "scaling_available_governors",
                "powersave",
                "schedutil"
            ),
            "schedutil"
        );
        assert_eq!(
            compatible_policy_value(
                &policy,
                "energy_performance_preference",
                "energy_performance_available_preferences",
                "balance_performance",
                "balance_power"
            ),
            "balance_performance"
        );
        let snap = Snapshot {
            min_freq: "1200000".into(),
            ..Snapshot::default()
        };
        assert_eq!(
            desired_min_freq(&policy, Some("800000"), &snap).as_deref(),
            Some("1200000")
        );
        assert_eq!(
            desired_min_freq(&policy, Some("5000000"), &snap).as_deref(),
            Some("4200000")
        );
        fs::remove_dir_all(root).unwrap();
    }
}

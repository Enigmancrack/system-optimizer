//! GPU: detekce, telemetrie a ovládání — Intel (i915/xe), AMD (amdgpu), NVIDIA.
//!
//! Princip je stejný jako u CPU: jen to, co hardware opravdu nabízí.
//!  • Detekce: /sys/class/drm/card* + /sys/bus/pci (vendor, driver) + nvidia-smi.
//!  • Telemetrie: hwmon (teplota, příkon), gpu_busy_percent, pp_dpm_sclk,
//!    gt_cur_freq_mhz; u NVIDIA nvidia-smi.
//!  • Ovládání podle profilu:
//!      Intel i915  gt_min_freq_mhz = gt_max_freq_mhz (performance)
//!      Intel xe    tile0/gt0/freq0/min_freq = max_freq
//!      AMD amdgpu  power_dpm_force_performance_level = high | low | auto
//!      runtime PM  power/control = on (performance) | auto
//!      NVIDIA      nvidia-smi -pl / -lgc — jen když to config výslovně chce,
//!                  běžíme jako root a driver to přijme; jinak se to jen hlásí.
//!  • Snapshot/restore: všechny zapsané hodnoty se při ukončení vrátí.
//!  • Nic se nezapisuje při dry_run.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;

const VENDOR_INTEL: &str = "0x8086";
const VENDOR_NVIDIA: &str = "0x10de";
const VENDOR_AMD: &str = "0x1002";

fn sysfs_root() -> PathBuf {
    match std::env::var("SO_SYSFS_ROOT") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from("/"),
    }
}

fn read(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn write_val(p: &Path, v: &str) -> bool {
    fs::write(p, format!("{v}\n")).is_ok()
}

fn read_u64_file(p: &Path) -> u64 {
    read(p)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Vendor id → krátký klíč. Testuje se samostatně.
pub fn vendor_key(id: &str) -> &'static str {
    match id.trim().to_ascii_lowercase().as_str() {
        VENDOR_INTEL => "intel",
        VENDOR_NVIDIA => "nvidia",
        VENDOR_AMD => "amd",
        _ => "other",
    }
}

/// "1: 2100Mhz *" → Some(2100). AMD pp_dpm_sclk označuje aktivní úroveň hvězdičkou.
pub fn parse_dpm_current(text: &str) -> Option<u64> {
    for line in text.lines() {
        if !line.contains('*') {
            continue;
        }
        let digits: String = line
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        // Za dvojtečkou je frekvence: "0: 500Mhz *" → přeskoč index.
        let after_colon = line.split(':').nth(1).unwrap_or(line);
        let freq: String = after_colon
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(v) = freq.parse::<u64>() {
            return Some(v);
        }
        if let Ok(v) = digits.parse::<u64>() {
            return Some(v);
        }
    }
    None
}

#[derive(Clone, Debug, Default)]
pub struct GpuInfo {
    pub card: String,
    pub pci: String,
    pub vendor: String,
    pub driver: String,
    pub model: String,
    pub control: String,
    pub temp_c: f64,
    pub busy_pct: u64,
    pub power_w: f64,
    pub power_cap_w: f64,
    pub cur_mhz: u64,
    pub min_mhz: u64,
    pub max_mhz: u64,
}

impl GpuInfo {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"card\": \"{}\", \"pci\": \"{}\", \"vendor\": \"{}\", \"driver\": \"{}\", \"model\": \"{}\", \"control\": \"{}\", \"temp_c\": {:.1}, \"temp_known\": {}, \"busy_pct\": {}, \"power_w\": {:.1}, \"power_known\": {}, \"power_cap_w\": {:.1}, \"cur_mhz\": {}, \"min_mhz\": {}, \"max_mhz\": {}}}",
            esc(&self.card),
            esc(&self.pci),
            esc(&self.vendor),
            esc(&self.driver),
            esc(&self.model),
            esc(&self.control),
            self.temp_c,
            self.temp_c > 0.0,
            self.busy_pct,
            self.power_w,
            self.power_w > 0.0,
            self.power_cap_w,
            self.cur_mhz,
            self.min_mhz,
            self.max_mhz
        )
    }
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn driver_of(device: &Path) -> String {
    if let Ok(target) = fs::canonicalize(device.join("driver")) {
        if let Some(name) = target.file_name() {
            return name.to_string_lossy().to_string();
        }
    }
    if let Some(uevent) = read(&device.join("uevent")) {
        for line in uevent.lines() {
            if let Some(v) = line.strip_prefix("DRIVER=") {
                return v.to_string();
            }
        }
    }
    String::new()
}

fn pci_of(device: &Path) -> String {
    fs::canonicalize(device)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_default()
}

fn nvidia_model(pci: &str) -> Option<String> {
    let p = sysfs_root().join(format!("/proc/driver/nvidia/gpus/{pci}/information"));
    let text = read(&p)?;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("Model:") {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn first_hwmon(device: &Path) -> Option<PathBuf> {
    let root = device.join("hwmon");
    let mut names: Vec<PathBuf> = fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    names.sort();
    names.into_iter().next()
}

fn micro_to_w(v: u64) -> f64 {
    v as f64 / 1_000_000.0
}

fn detect_card(root: &Path, card_dir: &Path) -> Option<GpuInfo> {
    let card = card_dir.file_name()?.to_string_lossy().to_string();
    // konektory (card0-DP-1) nejsou karty
    if card.contains('-') {
        return None;
    }
    let device = card_dir.join("device");
    if !device.exists() {
        return None;
    }
    let vendor_id = read(&device.join("vendor")).unwrap_or_default();
    let driver = driver_of(&device);
    let pci = pci_of(&device);

    let mut info = GpuInfo {
        card,
        pci: pci.clone(),
        vendor: vendor_key(&vendor_id).to_string(),
        driver,
        ..GpuInfo::default()
    };

    info.model = nvidia_model(&pci).unwrap_or_else(|| {
        let product = root.join(format!("sys/class/drm/{}/device/product_name", info.card));
        read(&product).unwrap_or_else(|| format!("{} {}", info.vendor, info.pci))
    });

    // ── telemetrie ──
    if let Some(hwmon) = first_hwmon(&device) {
        let t = read_u64_file(&hwmon.join("temp1_input"));
        if t > 0 {
            info.temp_c = t as f64 / 1000.0;
        }
        let p = read_u64_file(&hwmon.join("power1_average"));
        let p = if p > 0 {
            p
        } else {
            read_u64_file(&hwmon.join("power1_input"))
        };
        info.power_w = micro_to_w(p);
        info.power_cap_w = micro_to_w(read_u64_file(&hwmon.join("power1_cap")));
    }
    info.busy_pct = read_u64_file(&device.join("gpu_busy_percent"));

    // ── ovládání a frekvence ──
    let i915_min = card_dir.join("gt_min_freq_mhz");
    let i915_max = card_dir.join("gt_max_freq_mhz");
    let xe_base = device.join("tile0/gt0/freq0");
    let dpm = device.join("power_dpm_force_performance_level");

    if i915_min.exists() {
        info.control = "i915-clamp".to_string();
        info.min_mhz = read_u64_file(&i915_min);
        info.max_mhz = read_u64_file(&i915_max);
        info.cur_mhz = read_u64_file(&card_dir.join("gt_cur_freq_mhz"));
    } else if xe_base.join("min_freq").exists() {
        info.control = "xe-clamp".to_string();
        info.min_mhz = read_u64_file(&xe_base.join("min_freq"));
        info.max_mhz = read_u64_file(&xe_base.join("max_freq"));
        info.cur_mhz = read_u64_file(&device.join("tile0/gt0/freq0/cur_freq"));
    } else if dpm.exists() {
        info.control = "amdgpu-dpm".to_string();
        if let Some(sclk) = read(&device.join("pp_dpm_sclk")) {
            if let Some(cur) = parse_dpm_current(&sclk) {
                info.cur_mhz = cur;
            }
        }
        info.max_mhz = read_u64_file(&device.join("hwmon").join("freq1_max"));
    } else {
        let pm = device.join("power/control");
        info.control = if pm.exists() {
            "runtime-pm".to_string()
        } else {
            "none".to_string()
        };
    }
    Some(info)
}

/// Detekce všech DRM karet pod daným rootem (testy používají fake root).
pub fn detect_at(root: &Path) -> Vec<GpuInfo> {
    let drm = root.join("sys/class/drm");
    let mut cards = Vec::new();
    let Ok(rd) = fs::read_dir(&drm) else {
        return cards;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for entry in entries {
        let name = entry.file_name().map(|n| n.to_string_lossy().to_string());
        let Some(name) = name else { continue };
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        if let Some(info) = detect_card(root, &entry) {
            cards.push(info);
        }
    }
    cards
}

pub fn detect() -> Vec<GpuInfo> {
    detect_at(&sysfs_root())
}

/// Cache pro status.json: nvidia-smi volání není zdarma, jednou za 2 s stačí.
pub fn detect_cached() -> Vec<GpuInfo> {
    use std::sync::Mutex;
    use std::sync::OnceLock;
    type GpuCache = Mutex<Option<(u64, Vec<GpuInfo>)>>;
    static CACHE: OnceLock<GpuCache> = OnceLock::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some((ts, cards)) = guard.as_ref() {
        if now.saturating_sub(*ts) < 2000 {
            return cards.clone();
        }
    }
    let cards = detect();
    *guard = Some((now, cards.clone()));
    cards
}

/// Lidsky čitelný souhrn pro startovní log.
pub fn summarize(cards: &[GpuInfo]) -> String {
    if cards.is_empty() {
        return "žádná DRM karta".to_string();
    }
    cards
        .iter()
        .map(|c| {
            format!(
                "{} ({} {}, {}, {} MHz)",
                c.card, c.vendor, c.pci, c.driver, c.cur_mhz
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ── NVIDIA přes nvidia-smi ──────────────────────────────────────────────────

fn smi(args: &[&str]) -> Option<String> {
    let out = Command::new("nvidia-smi").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn smi_num(args: &[&str]) -> Option<f64> {
    let text = smi(args)?;
    text.lines()
        .next()
        .and_then(|l| l.trim().parse::<f64>().ok())
}

pub fn nvidia_present() -> bool {
    smi(&["--query-gpu=name", "--format=csv,noheader"]).is_some()
}

#[derive(Clone, Debug, Default)]
pub struct NvidiaState {
    pub present: bool,
    pub name: String,
    pub temp_c: f64,
    pub util_pct: u64,
    pub power_w: f64,
    pub power_limit_w: f64,
    pub power_min_w: f64,
    pub power_max_w: f64,
    pub clock_mhz: u64,
    pub mem_used_mb: u64,
}

pub fn nvidia_state() -> NvidiaState {
    let mut s = NvidiaState::default();
    let Some(name) = smi(&["--query-gpu=name", "--format=csv,noheader"]) else {
        return s;
    };
    s.present = true;
    s.name = name.lines().next().unwrap_or_default().to_string();
    if let Some(v) = smi(&[
        "--query-gpu=temperature.gpu,utilization.gpu,power.draw,power.limit,clocks.gr,memory.used",
        "--format=csv,noheader,nounits",
    ]) {
        let line = v.lines().next().unwrap_or_default();
        let f: Vec<&str> = line.split(',').map(|x| x.trim()).collect();
        let get = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok());
        s.temp_c = get(0).unwrap_or(0.0);
        s.util_pct = get(1).unwrap_or(0.0) as u64;
        s.power_w = get(2).unwrap_or(0.0);
        s.power_limit_w = get(3).unwrap_or(0.0);
        s.clock_mhz = get(4).unwrap_or(0.0) as u64;
        s.mem_used_mb = get(5).unwrap_or(0.0) as u64;
    }
    if let Some(v) = smi(&[
        "--query-gpu=power.min_limit,power.max_limit",
        "--format=csv,noheader,nounits",
    ]) {
        let f: Vec<&str> = v.lines().next().unwrap_or_default().split(',').collect();
        s.power_min_w = f
            .first()
            .and_then(|x| x.trim().parse::<f64>().ok())
            .unwrap_or(0.0);
        s.power_max_w = f
            .get(1)
            .and_then(|x| x.trim().parse::<f64>().ok())
            .unwrap_or(0.0);
    }
    s
}

// ── snapshot / apply / restore ──────────────────────────────────────────────

#[derive(Clone, Default, Debug)]
pub struct CardSnap {
    pub card: String,
    pub min_freq: String,
    pub dpm: String,
    pub runtime_pm: String,
}

#[derive(Clone, Default, Debug)]
pub struct GpuSnapshot {
    pub cards: Vec<CardSnap>,
    pub nvidia_power_limit_w: Option<f64>,
    pub nvidia_clock_locked: bool,
}

fn card_control_paths(root: &Path, card: &str) -> (PathBuf, PathBuf) {
    let card_dir = root.join(format!("sys/class/drm/{card}"));
    let device = card_dir.join("device");
    (card_dir, device)
}

pub fn read_snapshot() -> GpuSnapshot {
    let root = sysfs_root();
    let mut snap = GpuSnapshot::default();
    for info in detect_at(&root) {
        let (card_dir, device) = card_control_paths(&root, &info.card);
        let mut s = CardSnap {
            card: info.card.clone(),
            ..CardSnap::default()
        };
        if info.control == "i915-clamp" {
            s.min_freq = read(&card_dir.join("gt_min_freq_mhz")).unwrap_or_default();
        } else if info.control == "xe-clamp" {
            s.min_freq = read(&device.join("tile0/gt0/freq0/min_freq")).unwrap_or_default();
        } else if info.control == "amdgpu-dpm" {
            s.dpm = read(&device.join("power_dpm_force_performance_level")).unwrap_or_default();
        }
        s.runtime_pm = read(&device.join("power/control")).unwrap_or_default();
        if s.min_freq.is_empty() && s.dpm.is_empty() && s.runtime_pm.is_empty() {
            continue;
        }
        snap.cards.push(s);
    }
    if nvidia_present() {
        snap.nvidia_power_limit_w =
            smi_num(&["--query-gpu=power.limit", "--format=csv,noheader,nounits"]);
    }
    snap
}

fn write_action(cfg: &Config, path: &Path, value: &str, what: &str, actions: &mut Vec<String>) {
    if cfg.dry_run {
        actions.push(format!("DRY-RUN: {what} → {value}"));
        return;
    }
    if write_val(path, value) {
        actions.push(format!("{what} → {value}"));
    } else {
        actions.push(format!("{what} → {value} selhalo (oprávnění?)"));
    }
}

/// Aplikuje GPU část profilu. Vrací seznam provedených akcí pro log.
pub fn apply(cfg: &Config, profile: &str, snap: &GpuSnapshot) -> Vec<String> {
    let mut actions = Vec::new();
    if !cfg.gpu_enabled || !cfg.gpu_control {
        return actions;
    }
    let root = sysfs_root();
    let cards = detect_at(&root);
    if cards.is_empty() && !nvidia_present() {
        return actions;
    }

    for info in &cards {
        let (card_dir, device) = card_control_paths(&root, &info.card);
        let snap_card = snap.cards.iter().find(|c| c.card == info.card);

        // Runtime PM: performance drží kartu probuzenou, ostatní profiles auto.
        let pm = device.join("power/control");
        if pm.exists() {
            let want = if profile == "performance" {
                "on"
            } else {
                "auto"
            };
            let cur = read(&pm).unwrap_or_default();
            if cur != want {
                write_action(
                    cfg,
                    &pm,
                    want,
                    &format!("gpu {} runtime PM", info.card),
                    &mut actions,
                );
            }
        }

        match info.control.as_str() {
            "i915-clamp" | "xe-clamp" => {
                let (min_path, max_path) = if info.control == "i915-clamp" {
                    (
                        card_dir.join("gt_min_freq_mhz"),
                        card_dir.join("gt_max_freq_mhz"),
                    )
                } else {
                    (
                        device.join("tile0/gt0/freq0/min_freq"),
                        device.join("tile0/gt0/freq0/max_freq"),
                    )
                };
                let wanted = if profile == "performance" {
                    read_u64_file(&max_path)
                } else if profile == "eco" {
                    let rpn = card_dir.join("gt_RPn_freq_mhz");
                    let xe_rpn = device.join("tile0/gt0/freq0/rpn_freq");
                    read_u64_file(&rpn).max(read_u64_file(&xe_rpn))
                } else {
                    0
                };
                let want_text = if wanted > 0 {
                    wanted.to_string()
                } else {
                    snap_card.map(|c| c.min_freq.clone()).unwrap_or_default()
                };
                if !want_text.is_empty() && read_u64_file(&min_path).to_string() != want_text {
                    write_action(
                        cfg,
                        &min_path,
                        &want_text,
                        &format!("gpu {} min freq", info.card),
                        &mut actions,
                    );
                }
            }
            "amdgpu-dpm" => {
                let path = device.join("power_dpm_force_performance_level");
                let want = match profile {
                    "performance" => "high",
                    "eco" => "low",
                    _ => snap_card.map(|c| c.dpm.as_str()).unwrap_or("auto"),
                };
                let want = if want.is_empty() { "auto" } else { want };
                if read(&path).unwrap_or_default() != want {
                    write_action(
                        cfg,
                        &path,
                        want,
                        &format!("gpu {} dpm level", info.card),
                        &mut actions,
                    );
                }
            }
            _ => {}
        }
    }

    // NVIDIA: jen výslovně povolené zásahy, jinak čistě telemetrie.
    if nvidia_present() {
        if profile == "performance" && cfg.gpu_nvidia_power_limit_w > 0 {
            if let Some(r) = smi(&["-pl", &cfg.gpu_nvidia_power_limit_w.to_string()]) {
                let _ = r;
                actions.push(format!(
                    "gpu nvidia power limit → {} W (nvidia-smi)",
                    cfg.gpu_nvidia_power_limit_w
                ));
            } else {
                actions.push("gpu nvidia power limit odmítnut driverem".to_string());
            }
        }
        if profile == "performance" && !cfg.gpu_nvidia_clock_lock.is_empty() {
            if smi(&["-lgc", &cfg.gpu_nvidia_clock_lock]).is_some() {
                actions.push(format!(
                    "gpu nvidia clock lock → {} MHz (stav nelze ověřit)",
                    cfg.gpu_nvidia_clock_lock
                ));
            } else {
                actions.push("gpu nvidia clock lock odmítnut driverem".to_string());
            }
        }
    }
    actions
}

/// Vrátí snapshot: frekvence, DPM, runtime PM i NVIDIA limity.
pub fn restore(cfg: &Config, snap: &GpuSnapshot) {
    let root = sysfs_root();
    for s in &snap.cards {
        let (card_dir, device) = card_control_paths(&root, &s.card);
        if !s.min_freq.is_empty() {
            let p = card_dir.join("gt_min_freq_mhz");
            let p = if p.exists() {
                p
            } else {
                device.join("tile0/gt0/freq0/min_freq")
            };
            if p.exists() {
                let _ = crate::sysfs::write_sys(cfg, &p, &s.min_freq);
            }
        }
        if !s.dpm.is_empty() {
            let p = device.join("power_dpm_force_performance_level");
            if p.exists() {
                let _ = crate::sysfs::write_sys(cfg, &p, &s.dpm);
            }
        }
        if !s.runtime_pm.is_empty() {
            let p = device.join("power/control");
            if p.exists() {
                let _ = crate::sysfs::write_sys(cfg, &p, &s.runtime_pm);
            }
        }
    }
    if let Some(limit) = snap.nvidia_power_limit_w {
        let _ = smi(&["-pl", &format!("{limit:.0}")]);
    }
    if snap.nvidia_clock_locked {
        let _ = smi(&["-rgc"]);
    }
}

/// JSON pro status.json; zachovává i historické klíče cur_mhz/min_mhz/max_mhz
/// (bin/system-optimizer je čte z karty 0).
pub fn status_json(cards: &[GpuInfo]) -> String {
    let first = cards.first();
    let legacy = |f: fn(&GpuInfo) -> u64| first.map(f).unwrap_or(0);
    let nv = nvidia_state();
    let cards_json = cards
        .iter()
        .map(GpuInfo::to_json)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{{\"cur_mhz\": {}, \"min_mhz\": {}, \"max_mhz\": {}, \"cards\": [{}], \"nvidia\": {{\"present\": {}, \"name\": \"{}\", \"temp_c\": {:.1}, \"util_pct\": {}, \"power_w\": {:.1}, \"power_limit_w\": {:.1}, \"power_min_w\": {:.1}, \"power_max_w\": {:.1}, \"clock_mhz\": {}, \"mem_used_mb\": {}}}}}",
        legacy(|g| g.cur_mhz),
        legacy(|g| g.min_mhz),
        legacy(|g| g.max_mhz),
        cards_json,
        nv.present,
        esc(&nv.name),
        nv.temp_c,
        nv.util_pct,
        nv.power_w,
        nv.power_limit_w,
        nv.power_min_w,
        nv.power_max_w,
        nv.clock_mhz,
        nv.mem_used_mb
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("so-gpu-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(p: &Path, v: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, v).unwrap();
    }

    #[test]
    fn vendor_mapping() {
        assert_eq!(vendor_key("0x8086"), "intel");
        assert_eq!(vendor_key("0x10DE"), "nvidia");
        assert_eq!(vendor_key(" 0x1002 "), "amd");
        assert_eq!(vendor_key("0x1234"), "other");
    }

    #[test]
    fn dpm_current_comes_from_the_starred_line() {
        let text = "0: 500Mhz\n1: 1200Mhz *\n2: 2100Mhz\n";
        assert_eq!(parse_dpm_current(text), Some(1200));
        assert_eq!(parse_dpm_current("0: 500Mhz\n"), None);
    }

    #[test]
    fn detects_intel_card_and_telemetry() {
        let root = tmpdir("intel");
        let card = root.join("sys/class/drm/card0");
        write(&card.join("device/vendor"), "0x8086\n");
        write(&card.join("gt_min_freq_mhz"), "300\n");
        write(&card.join("gt_max_freq_mhz"), "1100\n");
        write(&card.join("gt_cur_freq_mhz"), "800\n");
        write(&card.join("device/hwmon/hwmon0/temp1_input"), "52000\n");
        let cards = detect_at(&root);
        assert_eq!(cards.len(), 1);
        let g = &cards[0];
        assert_eq!(g.vendor, "intel");
        assert_eq!(g.control, "i915-clamp");
        assert_eq!(g.min_mhz, 300);
        assert_eq!(g.max_mhz, 1100);
        assert_eq!(g.cur_mhz, 800);
        assert!((g.temp_c - 52.0).abs() < 0.01);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn skips_connectors() {
        let root = tmpdir("connector");
        let connector = root.join("sys/class/drm/card0-DP-1");
        write(&connector.join("device/vendor"), "0x8086\n");
        assert!(detect_at(&root).is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn detects_amd_dpm_and_power() {
        let root = tmpdir("amd");
        let card = root.join("sys/class/drm/card1");
        write(&card.join("device/vendor"), "0x1002\n");
        write(
            &card.join("device/power_dpm_force_performance_level"),
            "auto\n",
        );
        write(&card.join("device/gpu_busy_percent"), "37\n");
        write(
            &card.join("device/pp_dpm_sclk"),
            "0: 500Mhz\n1: 1800Mhz *\n",
        );
        write(&card.join("device/hwmon/hwmon2/temp1_input"), "61000\n");
        write(
            &card.join("device/hwmon/hwmon2/power1_average"),
            "45000000\n",
        );
        let cards = detect_at(&root);
        assert_eq!(cards.len(), 1);
        let g = &cards[0];
        assert_eq!(g.vendor, "amd");
        assert_eq!(g.control, "amdgpu-dpm");
        assert_eq!(g.busy_pct, 37);
        assert_eq!(g.cur_mhz, 1800);
        assert!((g.power_w - 45.0).abs() < 0.01);
        fs::remove_dir_all(&root).ok();
    }
}

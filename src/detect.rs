//! Hardware fingerprint.
//!
//! The tool used to assume one specific machine: an Intel desktop with
//! `intel_pstate`, EPP, a coretemp sensor and enough RAM to make
//! `drop_caches` worthwhile. Every one of those assumptions is now a
//! **capability** that is probed once and reported, so the daemon can disable
//! what this hardware cannot do instead of writing to files that do not exist.
//!
//! Everything here is read-only: no sysfs write, no sysctl, no privilege
//! needed. `detect --json` is the machine-readable form of the same data.

use std::fs;
use std::path::Path;

/// One probed capability. `why` explains a negative answer, because "turned
/// off silently" is how a tuning tool becomes a placebo.
#[derive(Debug, Clone)]
pub struct Capability {
    pub name: &'static str,
    pub available: bool,
    pub why: String,
}

impl Capability {
    fn yes(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            available: true,
            why: detail.into(),
        }
    }
    fn no(name: &'static str, why: impl Into<String>) -> Self {
        Self {
            name,
            available: false,
            why: why.into(),
        }
    }
}

/// What the machine can actually do, discovered at startup.
#[derive(Debug, Clone)]
pub struct HardwareProfile {
    pub system: crate::system::SystemInfo,
    pub os: &'static str,
    pub arch: &'static str,
    pub cpu_model: String,
    pub cpu_vendor: String,
    pub threads: usize,
    pub physical_cores: usize,
    pub ram_total_mb: u64,
    pub swap_total_mb: u64,
    pub governor: Option<String>,
    pub available_governors: Vec<String>,
    pub capabilities: Vec<Capability>,
}

impl HardwareProfile {
    fn cap(&self, name: &str) -> bool {
        self.capabilities
            .iter()
            .any(|c| c.name == name && c.available)
    }

    /// A profile name the daemon can act on without further guessing.
    pub fn recommended_profile(&self) -> &'static str {
        if self.cap("governor") || self.cap("windows-power") {
            "performance" // something can be steered: the full profile is safe
        } else {
            "normal" // nothing to steer: keep the timers, skip the writes
        }
    }

    pub fn to_json(&self) -> String {
        // Hand-rolled: the project stays dependency-free on purpose.
        let mut caps = String::new();
        for (i, c) in self.capabilities.iter().enumerate() {
            if i > 0 {
                caps.push(',');
            }
            caps.push_str(&format!(
                "{{\"name\":\"{}\",\"available\":{},\"why\":\"{}\"}}",
                c.name,
                c.available,
                escape(&c.why)
            ));
        }
        let govs = self
            .available_governors
            .iter()
            .map(|g| format!("\"{}\"", escape(g)))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"os\":\"{}\",\"arch\":\"{}\",\"cpu\":{{\"model\":\"{}\",\"vendor\":\"{}\",\
\"threads\":{},\"physical_cores\":{},\"governor\":{},\"governors\":[{}]}},\
\"memory\":{{\"total_mb\":{},\"swap_mb\":{}}},\"recommended_profile\":\"{}\",\
\"system\":{},\"capabilities\":[{}]}}",
            self.os,
            self.arch,
            escape(&self.cpu_model),
            escape(&self.cpu_vendor),
            self.threads,
            self.physical_cores,
            match &self.governor {
                Some(g) => format!("\"{}\"", escape(g)),
                None => "null".to_string(),
            },
            govs,
            self.ram_total_mb,
            self.swap_total_mb,
            self.recommended_profile(),
            self.system.to_json(),
            caps
        )
    }

    pub fn to_text_lang(&self, lang: crate::i18n::Lang) -> String {
        use crate::i18n::{text, Msg};
        let mut out = String::new();
        out.push_str(&format!(
            "system-optimizer {} — {} {}\n",
            crate::VERSION,
            self.os,
            self.arch
        ));
        out.push_str(&format!(
            "  {:<7} {} ({}, {} threads / {} cores)\n",
            text(lang, Msg::Cpu),
            self.cpu_model,
            self.cpu_vendor,
            self.threads,
            self.physical_cores
        ));
        out.push_str(&format!(
            "  {:<7} {} MB RAM, {} MB swap\n",
            text(lang, Msg::Memory),
            self.ram_total_mb,
            self.swap_total_mb
        ));
        out.push_str(&format!(
            "  {:<7} {} ({}: {})\n",
            text(lang, Msg::Governor),
            self.governor
                .clone()
                .unwrap_or_else(|| text(lang, Msg::NotApplicable).into()),
            text(lang, Msg::Available),
            if self.available_governors.is_empty() {
                text(lang, Msg::None).to_string()
            } else {
                self.available_governors.join(" ")
            }
        ));
        out.push_str(&format!(
            "  {:<7} {} ({})\n",
            text(lang, Msg::Profile),
            self.recommended_profile(),
            text(lang, Msg::Recommended)
        ));
        out.push_str(&self.system.to_text());
        for c in &self.capabilities {
            out.push_str(&format!(
                "  {:<14} {}  {}\n",
                c.name,
                if c.available { "yes" } else { "no " },
                c.why
            ));
        }
        out
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ")
}

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn cpuinfo() -> (String, String, usize) {
    let mut model = String::from("unknown");
    let mut vendor = String::from("unknown");
    let mut threads = 0usize;
    if let Some(text) = read("/proc/cpuinfo") {
        for line in text.lines() {
            let (key, value) = match line.split_once(':') {
                Some(kv) => kv,
                None => continue,
            };
            let value = value.trim();
            match key.trim() {
                "model name" if model == "unknown" => model = value.to_string(),
                "vendor_id" if vendor == "unknown" => vendor = value.to_string(),
                "processor" => threads += 1,
                _ => {}
            }
        }
    }
    if threads == 0 {
        threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
    }
    (model, vendor, threads)
}

fn physical_cores(threads: usize) -> usize {
    // core id / physical id pairs, deduplicated
    let mut seen = std::collections::BTreeSet::new();
    if let Some(text) = read("/proc/cpuinfo") {
        let mut core = None::<String>;
        let mut pkg = None::<String>;
        for line in text.lines() {
            if line.trim().is_empty() {
                // end of one processor block
                if let (Some(c), Some(p)) = (core.take(), pkg.take()) {
                    seen.insert((c, p));
                }
                continue;
            }
            if let Some((key, value)) = line.split_once(':') {
                match key.trim() {
                    "core id" => core = Some(value.trim().to_string()),
                    "physical id" => pkg = Some(value.trim().to_string()),
                    _ => {}
                }
            }
        }
        if let (Some(c), Some(p)) = (core, pkg) {
            seen.insert((c, p));
        }
    }
    if seen.is_empty() {
        threads.div_ceil(2)
    } else {
        seen.len()
    }
}

fn meminfo() -> (u64, u64) {
    let mut total = 0u64;
    let mut swap = 0u64;
    if let Some(text) = read("/proc/meminfo") {
        for line in text.lines() {
            let (key, value) = match line.split_once(':') {
                Some(kv) => kv,
                None => continue,
            };
            let kb: u64 = value
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            match key.trim() {
                "MemTotal" => total = kb / 1024,
                "SwapTotal" => swap = kb / 1024,
                _ => {}
            }
        }
    }
    (total, swap)
}

fn governor_state() -> (Option<String>, Vec<String>) {
    let base = "/sys/devices/system/cpu/cpu0/cpufreq";
    let current = read(&format!("{base}/scaling_governor"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let available = read(&format!("{base}/scaling_available_governors"))
        .map(|s| s.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    (current, available)
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// Probe the machine. Never fails: an unknown value is `"unknown"`, a missing
/// capability is `available: false` with the reason.
pub fn detect() -> HardwareProfile {
    let (cpu_model, cpu_vendor, threads) = cpuinfo();
    let (ram_total_mb, swap_total_mb) = meminfo();
    let (governor, available_governors) = governor_state();

    let mut capabilities = Vec::new();

    if available_governors.is_empty() {
        capabilities.push(Capability::no(
            "governor",
            "no cpufreq directory: the kernel exposes no governor on this machine",
        ));
    } else {
        capabilities.push(Capability::yes(
            "governor",
            format!("{} available", available_governors.join(" ")),
        ));
    }

    let epp = "/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference";
    if exists(epp) {
        let value = read(epp).unwrap_or_else(|| "?".into());
        capabilities.push(Capability::yes(
            "epp",
            format!("energy_performance_preference = {}", value.trim()),
        ));
    } else {
        capabilities.push(Capability::no(
            "epp",
            "no energy_performance_preference: intel_pstate/amd_pstate EPP not exposed",
        ));
    }

    let no_turbo = "/sys/devices/system/cpu/intel_pstate/no_turbo";
    capabilities.push(if exists(no_turbo) {
        Capability::yes("no_turbo", "intel_pstate boost control present")
    } else {
        Capability::no("no_turbo", "intel_pstate boost control not present")
    });

    let thermal = (0..8)
        .map(|i| format!("/sys/class/thermal/thermal_zone{i}/temp"))
        .any(|p| exists(&p))
        || exists("/sys/class/hwmon/hwmon0/temp1_input");
    capabilities.push(if thermal {
        Capability::yes("thermal", "thermal sensors found: guard enabled")
    } else {
        Capability::no("thermal", "no thermal zone: the guard stays off")
    });

    capabilities.push(if ram_total_mb >= 2048 {
        Capability::yes("ram", format!("{ram_total_mb} MB visible"))
    } else {
        Capability::no("ram", "less than 2 GB: cache dropping is not worth it")
    });

    let battery = exists("/sys/class/power_supply/BAT0") || exists("/sys/class/power_supply/BAT1");
    capabilities.push(if battery {
        Capability::yes("battery", "battery present: AC-only rules apply on AC")
    } else {
        Capability::no("battery", "no battery: desktop profile")
    });

    capabilities.push(if exists("/proc/pressure/memory") {
        Capability::yes("psi", "memory pressure information available")
    } else {
        Capability::no(
            "psi",
            "no /proc/pressure: RAM relief falls back to free RAM only",
        )
    });

    capabilities.push(if exists("/sys/fs/cgroup/cgroup.controllers") {
        Capability::yes("cgroups-v2", "unified hierarchy present")
    } else {
        Capability::no(
            "cgroups-v2",
            "no unified cgroup hierarchy: limits are not applied",
        )
    });

    let io_sched = read("/sys/block/sda/queue/scheduler")
        .or_else(|| read("/sys/block/nvme0n1/queue/scheduler"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    capabilities.push(match io_sched {
        Some(_) => Capability::yes("io-scheduler", "block scheduler is readable"),
        None => Capability::no("io-scheduler", "no block device exposes a scheduler"),
    });

    let gpu_cards = crate::gpu::detect();
    capabilities.push(match gpu_cards.first() {
        Some(g) => Capability::yes(
            "gpu",
            format!(
                "{} {} ({}, control {}){}",
                g.vendor,
                g.pci,
                g.driver,
                g.control,
                if gpu_cards.len() > 1 {
                    format!(", +{} more", gpu_cards.len() - 1)
                } else {
                    String::new()
                }
            ),
        ),
        None => Capability::no("gpu", "no drm card: GPU power hints are skipped"),
    });

    let rapl = exists("/sys/class/powercap/intel-rapl:0");
    capabilities.push(if rapl {
        Capability::yes("rapl", "package power limits can be read")
    } else {
        Capability::no("rapl", "no RAPL: power limits are not touched")
    });

    let ac = exists("/sys/class/power_supply/AC")
        || exists("/sys/class/power_supply/ACAD")
        || exists("/sys/class/power_supply/ADP1");
    if battery && !ac {
        capabilities.push(Capability::no(
            "ac",
            "battery present but no AC adapter node: battery rules stay off",
        ));
    }

    capabilities.push(Capability::no(
        "windows-power",
        "not on Windows: power schemes are not applicable",
    ));

    if cfg!(target_os = "linux") {
        capabilities.push(Capability::yes("sysctl", "procfs present"));
    } else {
        capabilities.push(Capability::no("sysctl", "no procfs"));
    }

    let phys = physical_cores(threads);
    HardwareProfile {
        system: crate::system::collect(threads, phys, ram_total_mb),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        cpu_model,
        cpu_vendor,
        threads,
        physical_cores: phys,
        ram_total_mb,
        swap_total_mb,
        governor,
        available_governors,
        capabilities,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_reports_os_and_arch() {
        let p = detect();
        assert!(!p.os.is_empty());
        assert!(p.threads >= 1);
        assert!(p.capabilities.iter().any(|c| c.name == "governor"));
    }

    #[test]
    fn json_is_well_formed() {
        let json = detect().to_json();
        assert!(json.starts_with('{') && json.ends_with('}'));
        assert!(json.contains("\"capabilities\":["));
        // no unescaped newline can leak into the document
        assert!(!json.contains('\n'));
    }

    #[test]
    fn missing_capability_always_carries_a_reason() {
        for cap in detect().capabilities {
            assert!(!cap.why.trim().is_empty(), "{} has no reason", cap.name);
        }
    }

    #[test]
    fn a_desktop_without_a_battery_is_normal_not_an_error() {
        let p = detect();
        let battery = p.capabilities.iter().find(|c| c.name == "battery").unwrap();
        // whatever this machine is, the answer is explicit and reasoned
        assert!(!battery.why.trim().is_empty());
        if !battery.available {
            assert!(battery.why.contains("no battery"));
        }
    }

    #[test]
    fn a_stripped_down_machine_still_gets_a_profile() {
        // A VM or a container: nothing but the CPU and RAM.
        let mut p = detect();
        p.capabilities.clear();
        assert_eq!(p.recommended_profile(), "normal");
        assert!(p.to_json().contains("\"capabilities\":[]"));
    }

    #[test]
    fn profile_without_a_governor_does_not_recommend_performance() {
        let mut p = detect();
        p.capabilities.retain(|c| c.name != "governor");
        p.capabilities.retain(|c| c.name != "windows-power");
        assert_eq!(p.recommended_profile(), "normal");
    }
}

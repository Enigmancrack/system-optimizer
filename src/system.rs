//! System-level facts that decide whether a tuning knob even exists.
//!
//! Everything here is read-only and best-effort: a missing file means
//! "unknown", never an error. The point is to stop the tool from advising a
//! tweak the machine cannot take.

use std::fs;

#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    pub distro: String,
    pub kernel: String,
    pub init: String,
    pub cpu_flags: Vec<String>,
    pub smt: Option<bool>,
    pub hybrid: bool,
    pub numa_nodes: usize,
    pub thp: Option<String>,
    pub zswap: Option<String>,
    pub storage: Vec<StorageDevice>,
    pub gamemode: bool,
    pub thermald: bool,
    pub advice: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct StorageDevice {
    pub name: String,
    pub rotational: Option<bool>,
    pub size_gb: u64,
}

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_os_release() -> String {
    let text = match read("/etc/os-release") {
        Some(t) => t,
        None => return "unknown".into(),
    };
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
            return v.trim_matches('"').to_string();
        }
    }
    "unknown".into()
}

fn kernel() -> String {
    read("/proc/sys/kernel/osrelease").unwrap_or_else(|| "unknown".into())
}

fn init_system() -> String {
    if std::path::Path::new("/run/systemd/system").exists() {
        "systemd".into()
    } else if std::path::Path::new("/run/openrc").exists() {
        "openrc".into()
    } else if std::path::Path::new("/run/s6").exists() {
        "s6".into()
    } else {
        "unknown".into()
    }
}

fn cpu_flags() -> Vec<String> {
    let text = match read("/proc/cpuinfo") {
        Some(t) => t,
        None => return Vec::new(),
    };
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim() == "flags" {
                let keep = ["avx2", "avx512f", "sse4_2", "aes", "sha_ni", "bmi2"];
                let mut found: Vec<String> = value
                    .split_whitespace()
                    .filter(|f| keep.contains(f))
                    .map(str::to_string)
                    .collect();
                found.sort();
                found.dedup();
                return found;
            }
        }
    }
    Vec::new()
}

/// SMT is on when the kernel lists sibling threads per core > 1.
fn smt_state(threads: usize, cores: usize) -> Option<bool> {
    if cores == 0 {
        return None;
    }
    Some(threads > cores)
}

fn is_hybrid() -> bool {
    // Intel hybrid parts expose both cpu_core and cpu_atom PMUs.
    std::path::Path::new("/sys/bus/event_source/devices/cpu_core").exists()
        && std::path::Path::new("/sys/bus/event_source/devices/cpu_atom").exists()
}

fn numa_nodes() -> usize {
    let mut n = 0;
    for i in 0..16 {
        if std::path::Path::new(&format!("/sys/devices/system/node/node{i}")).exists() {
            n += 1;
        }
    }
    n.max(1)
}

fn thp() -> Option<String> {
    read("/sys/kernel/mm/transparent_hugepage/enabled")
}

fn zswap() -> Option<String> {
    read("/sys/module/zswap/parameters/enabled")
}

fn storage() -> Vec<StorageDevice> {
    let mut out = Vec::new();
    let dir = match fs::read_dir("/sys/block") {
        Ok(d) => d,
        Err(_) => return out,
    };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
            continue;
        }
        let base = format!("/sys/block/{name}");
        let rotational = read(&format!("{base}/queue/rotational")).map(|v| v == "1");
        let sectors: u64 = read(&format!("{base}/size"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        out.push(StorageDevice {
            name,
            rotational,
            size_gb: sectors * 512 / 1_000_000_000,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn exists(cmd: &str) -> bool {
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin"]
        .iter()
        .any(|dir| std::path::Path::new(&format!("{dir}/{cmd}")).exists())
}

/// Collect facts and turn the surprising ones into advice. Advice is a list of
/// sentences, not a score: the operator can act on "swap is on an HDD" but not
/// on "health 72 %".
pub fn collect(threads: usize, cores: usize, ram_mb: u64) -> SystemInfo {
    let mut info = SystemInfo {
        distro: read_os_release(),
        kernel: kernel(),
        init: init_system(),
        cpu_flags: cpu_flags(),
        smt: smt_state(threads, cores),
        hybrid: is_hybrid(),
        numa_nodes: numa_nodes(),
        thp: thp(),
        zswap: zswap(),
        storage: storage(),
        gamemode: exists("gamemoderun"),
        thermald: exists("thermald"),
        advice: Vec::new(),
    };

    if info.init != "systemd" {
        info.advice.push(
            "not systemd: the service unit is skipped, run the daemon under your init".into(),
        );
    }
    if info.cpu_flags.iter().any(|f| f == "avx512f") && info.hybrid {
        info.advice.push(
            "hybrid CPU with AVX-512: some games pin to P-cores only, check the affinity mask"
                .into(),
        );
    }
    if let Some(thp) = &info.thp {
        if thp.contains("[always]") {
            info.advice.push(
                "transparent hugepages = always: measurable latency spikes in some games, 'madvise' is the safer default"
                    .into(),
            );
        }
    }
    if let Some(z) = &info.zswap {
        if z == "Y" {
            info.advice.push(
                "zswap is on: swap pressure costs CPU, RAM relief will be less visible".into(),
            );
        }
    }
    for dev in &info.storage {
        if dev.rotational == Some(true) && dev.size_gb >= 100 {
            info.advice.push(format!(
                "{} is a spinning disk ({} GB): avoid swap and game installs there",
                dev.name, dev.size_gb
            ));
        }
    }
    if ram_mb < 8192 {
        info.advice.push(format!(
            "{ram_mb} MB RAM: closing a browser before a game matters more than any tunable"
        ));
    }
    if !info.gamemode {
        info.advice.push(
            "gamemoderun not installed: it already does CPU governor + priority per game, installing it beats a custom daemon"
                .into(),
        );
    }
    if info.advice.is_empty() {
        info.advice
            .push("nothing surprising detected: the defaults are appropriate".into());
    }
    info
}

impl SystemInfo {
    pub fn to_json(&self) -> String {
        let flags = self
            .cpu_flags
            .iter()
            .map(|f| format!("\"{f}\""))
            .collect::<Vec<_>>()
            .join(",");
        let storage = self
            .storage
            .iter()
            .map(|d| {
                format!(
                    "{{\"name\":\"{}\",\"rotational\":{},\"size_gb\":{}}}",
                    d.name,
                    match d.rotational {
                        Some(v) => v.to_string(),
                        None => "null".into(),
                    },
                    d.size_gb
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let advice = self
            .advice
            .iter()
            .map(|a| format!("\"{}\"", a.replace('"', "'")))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"distro\":\"{}\",\"kernel\":\"{}\",\"init\":\"{}\",\"cpu_flags\":[{}],\
\"smt\":{},\"hybrid\":{},\"numa_nodes\":{},\"thp\":{},\"zswap\":{},\
\"storage\":[{}],\"gamemode\":{},\"thermald\":{},\"advice\":[{}]}}",
            self.distro,
            self.kernel,
            self.init,
            flags,
            match self.smt {
                Some(v) => v.to_string(),
                None => "null".into(),
            },
            self.hybrid,
            self.numa_nodes,
            match &self.thp {
                Some(v) => format!("\"{v}\""),
                None => "null".into(),
            },
            match &self.zswap {
                Some(v) => format!("\"{v}\""),
                None => "null".into(),
            },
            storage,
            self.gamemode,
            self.thermald,
            advice
        )
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "  system  {} / kernel {} / {}\n",
            self.distro, self.kernel, self.init
        ));
        out.push_str(&format!(
            "  cpu     {} / smt {} / hybrid {} / numa {}\n",
            if self.cpu_flags.is_empty() {
                "no flags".to_string()
            } else {
                self.cpu_flags.join(" ")
            },
            match self.smt {
                Some(true) => "on",
                Some(false) => "off",
                None => "?",
            },
            if self.hybrid { "yes" } else { "no" },
            self.numa_nodes
        ));
        for d in &self.storage {
            out.push_str(&format!(
                "  disk    {} {} GB {}\n",
                d.name,
                d.size_gb,
                match d.rotational {
                    Some(true) => "hdd",
                    Some(false) => "ssd/nvme",
                    None => "?",
                }
            ));
        }
        for a in &self.advice {
            out.push_str(&format!("  advice  {a}\n"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_never_panics_and_always_advises() {
        let info = collect(8, 4, 16384);
        assert!(!info.advice.is_empty());
        assert!(!info.distro.is_empty());
    }

    #[test]
    fn low_ram_advice_is_specific() {
        let info = collect(8, 4, 4096);
        assert!(info.advice.iter().any(|a| a.contains("4096 MB")));
    }

    #[test]
    fn json_is_flat_and_valid() {
        let json = collect(8, 4, 16384).to_json();
        assert!(json.starts_with('{') && json.ends_with('}'));
        assert!(!json.contains('\n'));
        assert!(json.contains("\"advice\":["));
    }

    #[test]
    fn smt_state_is_derived_from_counts() {
        assert_eq!(smt_state(8, 4), Some(true));
        assert_eq!(smt_state(4, 4), Some(false));
        assert_eq!(smt_state(0, 0), None);
    }
}

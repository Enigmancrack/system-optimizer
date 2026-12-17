//! Sběr metrik: CPU/MEM/SWAP/PSI/teplota/GPU/IO/síť + top procesy.
//! Staví na /proc a /sys; delty se počítají mezi vzorky.

use std::collections::HashMap;
use std::fs;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::sysfs::{
    policy_dirs, psi_avg10, read_file, read_max_pct, read_meminfo, read_no_turbo, read_temp,
    read_throttle_count, read_u64, round1, GPU_CUR,
};

pub struct ProcInfo {
    pub pid: i32,
    pub name: String,
    pub cmdline: String,
    pub rss_kb: u64,
    pub ticks: u64,
    pub cpu_pct: f64,
}

#[derive(Clone, Default)]
pub struct Metrics {
    pub cpu_pct: f64,
    pub max_core_pct: f64,
    pub max_thread_pct: f64,
    pub max_thread_pid: i32,
    pub max_thread_name: String,
    pub busy_cores: u8,
    pub freq_mhz: u64,
    pub avg_mhz: u64,
    /// Hardwarové maximum z `cpuinfo_max_freq` (turbo strop), ne aktuální strop politiky.
    pub freq_hw_max_mhz: u64,
    pub freq_hw_min_mhz: u64,
    /// Strop, který právě drží `scaling_max_freq` (profil ho může snížit).
    pub freq_limit_mhz: u64,
    pub pkg_w: f64,
    pub pkg_known: bool,
    pub no_turbo: String,
    pub max_pct: String,
    pub temp_c: f64,
    pub temp_known: bool,
    pub throttle_count: Option<u64>,
    pub gpu_cur: u64,
    pub gpu_min: u64,
    pub gpu_max: u64,
    pub gov: String,
    pub epp: String,
    pub mem_total_mb: u64,
    pub mem_avail_mb: u64,
    pub swap_total_mb: u64,
    pub swap_used_mb: u64,
    pub psi_cpu: f64,
    pub psi_mem: f64,
    pub psi_io: f64,
    pub disk_rd_kbs: f64,
    pub disk_wr_kbs: f64,
    pub net_rx_kbs: f64,
    pub net_tx_kbs: f64,
    pub load: [f64; 3],
    pub top_mem: Vec<(String, u64)>,
    pub top_cpu: Vec<(String, f64)>,
    pub top_swap: Vec<(String, u64)>,
}

pub struct Sampler {
    prev_cpu_total: u64,
    prev_cpu_idle: u64,
    prev_core: Vec<(u64, u64)>,
    prev_rapl: Option<u64>,
    rapl_max: u64,
    prev_proc_ticks: HashMap<i32, u64>,
    prev_thread: HashMap<(i32, u64), u64>,
    proc_names: HashMap<i32, (String, String, String)>,
    prev_disk: Option<(u64, u64)>,
    prev_net: Option<(u64, u64)>,
    prev_time: Option<Instant>,
    last_proc_scan: Option<Instant>,
    last_swap_scan: Option<Instant>,
    cached_top_cpu: Vec<(String, f64)>,
    cached_top_mem: Vec<(String, u64)>,
    cached_max_thread_pct: f64,
    cached_max_thread_pid: i32,
    cached_max_thread_name: String,
    pub procs: Vec<ProcInfo>,
    fake_temp: Option<f64>,
    tick: u64,
    top_swap: Vec<(String, u64)>,
}

impl Sampler {
    pub fn new() -> Sampler {
        Sampler {
            prev_cpu_total: 0,
            prev_cpu_idle: 0,
            prev_core: Vec::new(),
            prev_rapl: None,
            rapl_max: read_u64("/sys/class/powercap/intel-rapl:0/max_energy_range_uj"),
            prev_proc_ticks: HashMap::new(),
            prev_thread: HashMap::new(),
            proc_names: HashMap::new(),
            prev_disk: None,
            prev_net: None,
            prev_time: None,
            last_proc_scan: None,
            last_swap_scan: None,
            cached_top_cpu: Vec::new(),
            cached_top_mem: Vec::new(),
            cached_max_thread_pct: 0.0,
            cached_max_thread_pid: 0,
            cached_max_thread_name: String::new(),
            procs: Vec::new(),
            tick: 0,
            top_swap: Vec::new(),
            fake_temp: std::env::var("SO_FAKE_TEMP_C")
                .ok()
                .and_then(|v| v.parse::<f64>().ok()),
        }
    }

    pub fn sample(&mut self, cfg: &Config, force_procs: bool) -> Metrics {
        let now = Instant::now();
        let dt = self
            .prev_time
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0)
            .max(0.05);
        let mut m = Metrics::default();

        // --- CPU celkově ---
        if let Some(stat) = read_file("/proc/stat") {
            if let Some(line) = stat.lines().next() {
                let f: Vec<u64> = line
                    .split_whitespace()
                    .skip(1)
                    .filter_map(|x| x.parse::<u64>().ok())
                    .collect();
                if f.len() >= 4 {
                    let total: u64 = f.iter().sum();
                    let idle = f.get(3).copied().unwrap_or(0) + f.get(4).copied().unwrap_or(0);
                    if self.prev_cpu_total > 0 && total > self.prev_cpu_total {
                        let dtot = (total - self.prev_cpu_total) as f64;
                        let didle = idle.saturating_sub(self.prev_cpu_idle) as f64;
                        m.cpu_pct = round1((dtot - didle).max(0.0) / dtot * 100.0);
                    }
                    self.prev_cpu_total = total;
                    self.prev_cpu_idle = idle;
                }
            }
            // --- per-core vytížení (pro auto-boost: 1 zatížené jádro z 8 = 12,5 % celku) ---
            let mut cores: Vec<(u64, u64)> = Vec::with_capacity(16);
            let mut max_core = 0.0f64;
            let mut busy = 0u8;
            for line in stat.lines().skip(1) {
                let mut it = line.split_whitespace();
                let tag = it.next().unwrap_or("");
                if !tag.starts_with("cpu")
                    || tag.len() < 4
                    || !tag[3..].bytes().all(|b| b.is_ascii_digit())
                {
                    break; // za cpuN už následuje intr/ctxt
                }
                let f: Vec<u64> = it.filter_map(|x| x.parse().ok()).collect();
                if f.len() < 4 {
                    continue;
                }
                let total: u64 = f.iter().sum();
                let idle = f[3] + f.get(4).copied().unwrap_or(0);
                if let Some(prev) = self.prev_core.get(cores.len()) {
                    let dtot = total.saturating_sub(prev.0);
                    let didle = idle.saturating_sub(prev.1).min(dtot);
                    if dtot > 0 {
                        let pct = (dtot - didle) as f64 / dtot as f64 * 100.0;
                        if pct > max_core {
                            max_core = pct;
                        }
                        if pct >= 70.0 {
                            busy += 1;
                        }
                    }
                }
                cores.push((total, idle));
            }
            self.prev_core = cores;
            m.max_core_pct = round1(max_core);
            m.busy_cores = busy;
        }

        // --- frekvence (průměr a max přes policy) ---
        let mut freq = 0u64;
        let mut fsum = 0u64;
        let mut fn_ = 0u64;
        let mut hw_max = 0u64;
        let mut hw_min = u64::MAX;
        let mut limit = 0u64;
        for p in policy_dirs() {
            let v = read_u64(p.join("scaling_cur_freq"));
            fsum += v;
            fn_ += 1;
            if v > freq {
                freq = v;
            }
            hw_max = hw_max.max(read_u64(p.join("cpuinfo_max_freq")));
            let lo = read_u64(p.join("cpuinfo_min_freq"));
            if lo > 0 && lo < hw_min {
                hw_min = lo;
            }
            limit = limit.max(read_u64(p.join("scaling_max_freq")));
        }
        m.freq_mhz = freq / 1000;
        m.avg_mhz = fsum.checked_div(fn_).map(|v| v / 1000).unwrap_or(0);
        m.freq_hw_max_mhz = hw_max / 1000;
        m.freq_hw_min_mhz = if hw_min == u64::MAX { 0 } else { hw_min / 1000 };
        // Když scaling_max chybí (starší jádro), ber hardwarový strop jako strop.
        m.freq_limit_mhz = if limit > 0 {
            limit / 1000
        } else {
            m.freq_hw_max_mhz
        };

        // --- příkon balíku (RAPL; démon běží jako root, jinak known=false) ---
        if let Some(cur) = read_file("/sys/class/powercap/intel-rapl:0/energy_uj")
            .and_then(|s| s.parse::<u64>().ok())
        {
            if let Some(prev) = self.prev_rapl {
                let delta = if cur >= prev {
                    Some(cur - prev)
                } else if self.rapl_max > prev {
                    Some(self.rapl_max - prev + cur) // přetečení čítače
                } else {
                    None
                };
                if let Some(d) = delta {
                    m.pkg_w = round1(d as f64 / 1_000_000.0 / dt);
                    m.pkg_known = true;
                }
            }
            self.prev_rapl = Some(cur);
        }
        m.no_turbo = read_no_turbo();
        m.max_pct = read_max_pct();

        // --- teplota ---
        if let Some(ft) = self.fake_temp {
            m.temp_c = ft;
            m.temp_known = true;
        } else if let Some(t) = read_temp() {
            m.temp_c = t;
            m.temp_known = true;
        }

        m.throttle_count = match std::env::var("SO_FAKE_THROTTLE") {
            Ok(_) => Some(self.tick), // test: počítadlo roste s každým vzorkem
            Err(_) => read_throttle_count(),
        };

        // --- GPU ---
        m.gpu_cur = read_u64(GPU_CUR);
        m.gpu_min = read_u64("/sys/class/drm/card0/gt_min_freq_mhz");
        m.gpu_max = read_u64("/sys/class/drm/card0/gt_max_freq_mhz");

        // --- governor / EPP ---
        if let Some(p) = policy_dirs().first() {
            m.gov = read_file(p.join("scaling_governor")).unwrap_or_default();
            m.epp = read_file(p.join("energy_performance_preference")).unwrap_or_default();
        }

        // --- paměť ---
        let mi = read_meminfo();
        m.mem_total_mb = mi.total_kb / 1024;
        m.mem_avail_mb = mi.avail_kb / 1024;
        m.swap_total_mb = mi.swap_total_kb / 1024;
        m.swap_used_mb = m.swap_total_mb.saturating_sub(mi.swap_free_kb / 1024);

        // --- PSI ---
        m.psi_cpu = psi_avg10("/proc/pressure/cpu");
        m.psi_mem = psi_avg10("/proc/pressure/memory");
        m.psi_io = psi_avg10("/proc/pressure/io");

        // --- load ---
        if let Some(la) = read_file("/proc/loadavg") {
            let f: Vec<f64> = la
                .split_whitespace()
                .take(3)
                .filter_map(|x| x.parse::<f64>().ok())
                .collect();
            if f.len() == 3 {
                m.load = [f[0], f[1], f[2]];
            }
        }

        // --- disk ---
        if let Some(ds) = read_file("/proc/diskstats") {
            for l in ds.lines() {
                let f: Vec<&str> = l.split_whitespace().collect();
                if f.len() >= 10 && f.get(2) == Some(&cfg.disk_device.as_str()) {
                    let rd: u64 = f[5].parse().unwrap_or(0);
                    let wr: u64 = f[9].parse().unwrap_or(0);
                    if let Some((prd, pwr)) = self.prev_disk {
                        m.disk_rd_kbs = rd.saturating_sub(prd) as f64 * 512.0 / 1024.0 / dt;
                        m.disk_wr_kbs = wr.saturating_sub(pwr) as f64 * 512.0 / 1024.0 / dt;
                    }
                    self.prev_disk = Some((rd, wr));
                    break;
                }
            }
        }

        // --- síť (součet rozhraní bez lo) ---
        if let Some(nd) = read_file("/proc/net/dev") {
            let mut rx = 0u64;
            let mut tx = 0u64;
            for l in nd.lines().skip(2) {
                if let Some((iface, rest)) = l.split_once(':') {
                    if iface.trim() == "lo" {
                        continue;
                    }
                    let f: Vec<&str> = rest.split_whitespace().collect();
                    if f.len() >= 9 {
                        rx += f[0].parse::<u64>().unwrap_or(0);
                        tx += f[8].parse::<u64>().unwrap_or(0);
                    }
                }
            }
            if let Some((prx, ptx)) = self.prev_net {
                m.net_rx_kbs = rx.saturating_sub(prx) as f64 / 1024.0 / dt;
                m.net_tx_kbs = tx.saturating_sub(ptx) as f64 / 1024.0 / dt;
            }
            self.prev_net = Some((rx, tx));
        }

        // --- procesy (adaptivní: těžký /proc sken jen když je potřeba) ---
        let proc_dt = self
            .last_proc_scan
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(dt)
            .max(0.05);
        let since_scan_ms = self
            .last_proc_scan
            .map(|t| t.elapsed().as_millis() as u64)
            .unwrap_or(u64::MAX);
        let active = m.cpu_pct >= cfg.proc_activity_pct || m.max_core_pct >= 30.0;
        let heavy = force_procs
            || self.last_proc_scan.is_none()
            || since_scan_ms >= cfg.proc_idle_interval_ms
            || (active && since_scan_ms >= cfg.proc_active_interval_ms);
        if !heavy {
            m.max_thread_pct = self.cached_max_thread_pct;
            m.max_thread_pid = self.cached_max_thread_pid;
            m.max_thread_name = self.cached_max_thread_name.clone();
            m.top_cpu = self.cached_top_cpu.clone();
            m.top_mem = self.cached_top_mem.clone();
        }
        if heavy {
            self.last_proc_scan = Some(now);
            self.procs = scan_procs(&mut self.proc_names);
            // Agregace podle jména: 3× stockfish = jedna řádka "stockfish ×3".
            let mut cpu_agg: HashMap<String, (f64, u32)> = HashMap::new();
            let mut mem_agg: HashMap<String, (u64, u32)> = HashMap::new();
            let mut max_thread = 0.0f64;
            let mut max_thread_pid = 0i32;
            let mut max_thread_name = String::new();
            let mut thread_ticks_now: HashMap<(i32, u64), u64> = HashMap::new();
            for p in self.procs.iter_mut() {
                if p.rss_kb == 0 || p.name.starts_with('[') {
                    continue;
                }
                if p.rss_kb >= 10240 {
                    let e = mem_agg.entry(p.name.clone()).or_insert((0, 0));
                    e.0 += p.rss_kb;
                    e.1 += 1;
                }
                if let Some(prev) = self.prev_proc_ticks.get(&p.pid) {
                    let pct = p.ticks.saturating_sub(*prev) as f64 / proc_dt; // ticks/s ≈ % jednoho jádra
                    p.cpu_pct = round1(pct);
                    if pct >= 0.5 {
                        let e = cpu_agg.entry(p.name.clone()).or_insert((0.0, 0));
                        e.0 += pct;
                        e.1 += 1;
                    }
                    // Nejtíživější VLÁKNO: jediné vlákno na 100 % = skutečná
                    // single-thread zátěž. Součet procesu (300 % u 4 vláken)
                    // by boost zapínal i u běžného multi-thread šumu.
                    if pct >= 20.0 {
                        for (tid, ticks) in thread_ticks(p.pid) {
                            let prev = self
                                .prev_thread
                                .get(&(p.pid, tid))
                                .copied()
                                .unwrap_or(ticks);
                            let tp = ticks.saturating_sub(prev) as f64 / proc_dt;
                            if tp > max_thread {
                                max_thread = tp;
                                max_thread_pid = p.pid;
                                max_thread_name = p.name.clone();
                            }
                            thread_ticks_now.insert((p.pid, tid), ticks);
                        }
                    }
                }
            }
            self.prev_thread = thread_ticks_now;
            m.max_thread_pct = round1(max_thread);
            m.max_thread_pid = max_thread_pid;
            m.max_thread_name = max_thread_name;
            let label = |n: &str, c: u32| {
                if c > 1 {
                    format!("{n} x{c}")
                } else {
                    n.to_string()
                }
            };
            let mut cpu_list: Vec<(String, f64)> = cpu_agg
                .iter()
                .map(|(n, (v, c))| (label(n, *c), round1(*v)))
                .collect();
            cpu_list.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            cpu_list.truncate(5);
            m.top_cpu = cpu_list;

            let mut mem_list: Vec<(String, u64)> = mem_agg
                .iter()
                .map(|(n, (v, c))| (label(n, *c), *v))
                .collect();
            mem_list.sort_by(|a, b| b.1.cmp(&a.1));
            mem_list.truncate(5);
            m.top_mem = mem_list;

            // TOP SWAP: VmSwap z /proc/<pid>/status je dražší, stačí jednou za ~10 s.
            let swap_due = self
                .last_swap_scan
                .map(|t| t.elapsed() >= Duration::from_secs(10))
                .unwrap_or(true);
            if swap_due {
                self.last_swap_scan = Some(now);
                let mut swap_agg: HashMap<String, (u64, u32)> = HashMap::new();
                for p in &self.procs {
                    if p.name.starts_with('[') {
                        continue;
                    }
                    let kb = fs::read_to_string(format!("/proc/{}/status", p.pid))
                        .ok()
                        .and_then(|st| {
                            st.lines()
                                .find_map(|l| l.strip_prefix("VmSwap:"))
                                .and_then(|v| {
                                    v.split_whitespace()
                                        .next()
                                        .and_then(|x| x.parse::<u64>().ok())
                                })
                        })
                        .unwrap_or(0);
                    if kb >= 10240 {
                        let e = swap_agg.entry(p.name.clone()).or_insert((0, 0));
                        e.0 += kb;
                        e.1 += 1;
                    }
                }
                let mut v: Vec<(String, u64)> = swap_agg
                    .iter()
                    .map(|(n, (k, c))| (label(n, *c), *k))
                    .collect();
                v.sort_by(|a, b| b.1.cmp(&a.1));
                v.truncate(5);
                self.top_swap = v;
            }
            self.cached_top_cpu = m.top_cpu.clone();
            self.cached_top_mem = m.top_mem.clone();
            self.cached_max_thread_pct = m.max_thread_pct;
            self.cached_max_thread_pid = m.max_thread_pid;
            self.cached_max_thread_name = m.max_thread_name.clone();
            self.prev_proc_ticks = self.procs.iter().map(|p| (p.pid, p.ticks)).collect();
        }
        self.tick += 1;
        m.top_swap = self.top_swap.clone();
        self.prev_time = Some(now);
        m
    }
}

fn scan_procs(cache: &mut HashMap<i32, (String, String, String)>) -> Vec<ProcInfo> {
    let mut out = Vec::with_capacity(256);
    let rd = match fs::read_dir("/proc") {
        Ok(r) => r,
        Err(_) => return out,
    };
    for e in rd.flatten() {
        let fname = e.file_name();
        let s = fname.to_string_lossy();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let pid: i32 = match s.parse() {
            Ok(p) => p,
            Err(_) => continue,
        };
        let base = format!("/proc/{s}");
        let stat = match fs::read_to_string(format!("{base}/stat")) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let (open, close) = match (stat.find('('), stat.rfind(')')) {
            (Some(a), Some(b)) if b > a => (a, b),
            _ => continue,
        };
        let comm = stat[open + 1..close].to_string();
        let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        let utime: u64 = rest.get(11).and_then(|x| x.parse().ok()).unwrap_or(0);
        let stime: u64 = rest.get(12).and_then(|x| x.parse().ok()).unwrap_or(0);
        // RSS je přímo v /proc/<pid>/stat (pole 24, stránky); statm číst nemusíme.
        let rss_kb = rest
            .get(21)
            .and_then(|x| x.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_mul(4);
        // cmdline se mění jen při execu → cache podle (pid, comm).
        let (cmdline, name) = match cache.get(&pid) {
            Some((c, cl, nm)) if c == &comm => (cl.clone(), nm.clone()),
            _ => {
                let raw = fs::read(format!("{base}/cmdline")).ok().unwrap_or_default();
                let cmdline = if raw.is_empty() {
                    comm.clone()
                } else {
                    String::from_utf8_lossy(&raw)
                        .replace('\0', " ")
                        .trim()
                        .to_string()
                };
                let name = display_name(&cmdline, &comm);
                cache.insert(pid, (comm.clone(), cmdline.clone(), name.clone()));
                (cmdline, name)
            }
        };
        out.push(ProcInfo {
            pid,
            name,
            cmdline,
            rss_kb,
            ticks: utime + stime,
            cpu_pct: 0.0,
        });
    }
    // Ukliď cache mrtvých PID (PID se časem recyklují).
    cache.retain(|pid, _| out.iter().any(|p| p.pid == *pid));
    out
}

/// (tid, utime+stime) pro všechna vlákna procesu. Čte jen tasky procesů,
/// které mají smysluplné CPU — ne celý /proc.
fn thread_ticks(pid: i32) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return out;
    };
    for e in rd.flatten() {
        let tid = e.file_name().to_string_lossy().parse::<u64>().unwrap_or(0);
        if tid == 0 {
            continue;
        }
        let Ok(s) = fs::read_to_string(format!("/proc/{pid}/task/{tid}/stat")) else {
            continue;
        };
        let Some(pos) = s.rfind(')') else { continue };
        let f: Vec<&str> = s[pos + 1..].split_whitespace().collect();
        if f.len() > 12 {
            let ut: u64 = f[11].parse().unwrap_or(0);
            let st: u64 = f[12].parse().unwrap_or(0);
            out.push((tid, ut + st));
        }
    }
    out
}

fn display_name(cmdline: &str, comm: &str) -> String {
    let first = cmdline.split_whitespace().next().unwrap_or("");
    let mut n = if first.is_empty() {
        comm.to_string()
    } else {
        let tail = first.rsplit(['/', '\\']).next().unwrap_or(first);
        if tail.is_empty() {
            first.to_string()
        } else {
            tail.to_string()
        }
    };
    if n.is_empty() {
        n = comm.to_string();
    }
    if n.chars().count() > 22 {
        n = n.chars().take(20).collect::<String>() + "..";
    }
    n
}

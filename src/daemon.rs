//! Jádro démona: signály, hlavní smyčka, leases, profily, teplotní pojistka,
//! baseline watchdog, snapshot/restore při ukončení.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 0x0001;
extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::mcp::McpState;
use crate::ram::RamState;
use crate::sampler::{Metrics, Sampler};
use crate::sysfs::{
    apply_profile, f1, group_id, now_epoch, rank, read_snapshot, restore_snapshot, sysctl_apply,
    sysctl_check, Snapshot,
};

pub static STOP: AtomicBool = AtomicBool::new(false);
pub static RELOAD: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

extern "C" fn on_term(_: i32) {
    STOP.store(true, Ordering::SeqCst);
}
extern "C" fn on_hup(_: i32) {
    RELOAD.store(true, Ordering::SeqCst);
}
extern "C" fn on_ignore(_: i32) {}

pub fn install_signals() {
    unsafe {
        signal(15, on_term as extern "C" fn(i32) as usize);
        signal(2, on_term as extern "C" fn(i32) as usize);
        signal(1, on_hup as extern "C" fn(i32) as usize);
        signal(13, on_ignore as extern "C" fn(i32) as usize); // SIGPIPE ignorovat
    }
}

#[derive(Clone)]
pub struct Hold {
    pub(crate) profile: String,
    pub(crate) kind: &'static str,
    pub(crate) since: u64,
    pub(crate) ttl: Option<u64>,
}

pub struct Daemon {
    pub(crate) cfg: Config,
    pub(crate) cfg_path: PathBuf,
    pub(crate) snapshot: Snapshot,
    pub(crate) gpu_snapshot: crate::gpu::GpuSnapshot,
    pub(crate) lsp_state: crate::lsp::LspState,
    pub(crate) obsidian_state: crate::obsidian::ObsidianState,
    pub(crate) lsp_announced: bool,
    pub(crate) obsidian_announced: bool,
    pub(crate) manual: Option<String>,
    pub(crate) holds: BTreeMap<String, Hold>,
    pub(crate) effective: String,
    pub(crate) reason: String,
    pub(crate) thermal: bool,
    pub(crate) applied_thermal: bool,
    pub(crate) load_since: Option<Instant>,
    pub(crate) calm_since: Option<Instant>,
    pub(crate) busy_ticks: u8,
    pub(crate) auto_active: bool,
    pub(crate) auto_state: &'static str,
    pub(crate) auto_progress: u8,
    pub(crate) auto_since: u64,
    pub(crate) auto_pid: i32,
    pub(crate) auto_name: String,
    pub(crate) auto_hold_since: Option<Instant>,
    pub(crate) cooldown_until: Option<Instant>,
    pub(crate) ema_cpu: f64,
    pub(crate) ema_core: f64,
    pub(crate) ema_ready: bool,
    pub(crate) ema_thread: f64,
    pub(crate) base_cpu: f64,
    pub(crate) base_core: f64,
    pub(crate) base_ready: bool,
    pub(crate) temp_hist: VecDeque<f64>,
    pub(crate) temp_smooth: f64,
    pub(crate) throttle_prev: Option<u64>,
    pub(crate) throttle_last: Option<Instant>,
    pub(crate) throttle_events: u64,
    pub(crate) thermal_since: Instant,
    pub(crate) actions: VecDeque<(u64, String)>,
    pub(crate) launched: u64,
    pub(crate) sampler: Sampler,
    pub(crate) metrics: Metrics,
    pub(crate) base_drift: Vec<String>,
    pub(crate) last_base_check: Instant,
    pub(crate) last_base_apply: Instant,
    pub(crate) last_watchdog: Instant,
    pub(crate) ram_state: RamState,
    pub(crate) mcp_state: McpState,
    pub(crate) listener: UnixListener,
    pub(crate) socket_path: PathBuf,
    pub(crate) status_path: PathBuf,
    /// Poslední telemetrická zpráva — stejná se podruhé neloguje (stavová změna ano).
    pub(crate) telemetry_last_msg: Option<String>,
    /// Monitor: adaptivní read-only detekce I/O chyb a pádů služeb.
    pub(crate) monitor_state: crate::monitor::MonitorState,
}

impl Daemon {
    pub fn new(cfg: Config, cfg_path: PathBuf) -> std::io::Result<Daemon> {
        let runtime = cfg.runtime_dir.clone();
        fs::create_dir_all(&runtime)?;
        let socket_path = runtime.join("control.sock");
        let status_path = runtime.join("status.json");
        if socket_path.exists() {
            if UnixStream::connect(&socket_path).is_ok() {
                return Err(std::io::Error::new(
                    ErrorKind::AddrInUse,
                    "démon už běží (socket odpovídá)",
                ));
            }
            let _ = fs::remove_file(&socket_path);
        }
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o660));
        if let Some(gid) = group_id(&cfg.socket_group) {
            let _ = std::os::unix::fs::chown(&socket_path, None, Some(gid));
        } else {
            eprintln!(
                "[so] skupina '{}' nenalezena — socket zůstává 0660 root:root",
                cfg.socket_group
            );
        }
        let monitor_state = crate::monitor::init(&cfg);
        Ok(Daemon {
            ram_state: crate::ram::init(&cfg),
            mcp_state: crate::mcp::init(&cfg),
            lsp_state: crate::lsp::init(&cfg),
            obsidian_state: crate::obsidian::init(&cfg),
            cfg,
            cfg_path,
            snapshot: Snapshot::default(),
            gpu_snapshot: crate::gpu::GpuSnapshot::default(),
            lsp_announced: false,
            obsidian_announced: false,
            manual: None,
            holds: BTreeMap::new(),
            effective: String::new(),
            reason: String::new(),
            thermal: false,
            applied_thermal: false,
            load_since: None,
            calm_since: None,
            busy_ticks: 0,
            auto_active: false,
            auto_state: "idle",
            auto_progress: 0,
            auto_since: 0,
            auto_pid: 0,
            auto_name: String::new(),
            auto_hold_since: None,
            cooldown_until: None,
            ema_cpu: 0.0,
            ema_core: 0.0,
            ema_ready: false,
            ema_thread: 0.0,
            base_cpu: 0.0,
            base_core: 0.0,
            base_ready: false,
            temp_hist: VecDeque::new(),
            temp_smooth: 0.0,
            throttle_prev: None,
            throttle_last: None,
            throttle_events: 0,
            thermal_since: Instant::now(),
            actions: VecDeque::new(),
            launched: now_epoch(),
            sampler: Sampler::new(),
            metrics: Metrics::default(),
            base_drift: Vec::new(),
            last_base_check: Instant::now(),
            last_base_apply: Instant::now(),
            last_watchdog: Instant::now(),
            listener,
            socket_path,
            status_path,
            telemetry_last_msg: None,
            monitor_state,
        })
    }

    pub fn run(&mut self) -> std::io::Result<()> {
        self.snapshot = read_snapshot();
        self.gpu_snapshot = crate::gpu::read_snapshot();
        self.log("start démona (v4, std-only)");
        let gpu_cards = crate::gpu::detect();
        self.log(&format!("gpu: {}", crate::gpu::summarize(&gpu_cards)));
        if gpu_cards.is_empty() && !crate::gpu::nvidia_present() {
            self.log("gpu: žádná karta — GPU ovládání se přeskakuje");
        }
        self.metrics = self.sampler.sample(&self.cfg, true);
        self.update_watch_holds();
        self.update_thermal();
        self.update_auto_hold();
        self.compute_effective(false);
        // Normalizace zbytků: performance bezpečně nikdy nedržíme jako "původní" stav.
        if self.cfg.normalize_on_start && self.snapshot.gov == "performance" {
            self.snapshot.gov = "powersave".to_string();
            if !self.snapshot.epp.is_empty() {
                self.snapshot.epp = "balance_performance".to_string();
            }
            self.log("normalizace: na startu governor=performance → snapshot srovnán na normal");
        }
        // Snapshot se pořizuje při startu — když startujeme uprostřed TURBO, nesmí se
        // GPU lock (gt_min = gt_max) ani EPP performance uložit jako „původní“ stav.
        if crate::sysfs::normalize_snapshot(&mut self.snapshot) {
            self.log("normalizace: snapshot GPU/EPP srovnán (žádný zbytek TURBO)");
        }
        apply_profile(&self.cfg, &self.effective, &self.snapshot, self.thermal);
        self.apply_gpu();
        self.applied_thermal = self.thermal;
        self.log(&format!(
            "start: profil {} ({})",
            self.effective, self.reason
        ));
        if self.cfg.baseline_apply {
            let n = sysctl_apply(&self.cfg);
            self.log(&format!("baseline: aplikováno {n} sysctl hodnot"));
            self.last_base_apply = Instant::now();
        }
        self.base_drift = sysctl_check(&self.cfg);
        self.write_status();

        let mut last_tick = Instant::now();
        loop {
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            if RELOAD.swap(false, Ordering::SeqCst) {
                self.reload();
            }
            self.drain_socket();
            let interval = Duration::from_millis(self.cfg.interval_ms);
            if last_tick.elapsed() >= interval {
                last_tick = Instant::now();
                self.tick();
                continue;
            }
            // Čekej na socket událost nebo další tik (žádné 50ms probouzení).
            let remaining = interval.saturating_sub(last_tick.elapsed());
            let timeout_ms = remaining.as_millis().min(1000) as i32;
            let mut pfd = PollFd {
                fd: self.listener.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            };
            // EINTR (signál) jen ukončí čekání; STOP/RELOAD se řeší na začátku smyčky.
            unsafe {
                poll(&mut pfd, 1, timeout_ms);
            }
        }
        self.shutdown();
        Ok(())
    }

    fn tick(&mut self) {
        // Sken procesů řídí sampler adaptivně; auto_boost využívá levný max_core.
        self.metrics = self.sampler.sample(&self.cfg, false);
        self.update_watch_holds();
        self.update_thermal();
        self.update_auto_hold();
        self.maybe_baseline();
        self.compute_effective(true);
        if self.last_watchdog.elapsed() >= Duration::from_secs(5) {
            self.last_watchdog = Instant::now();
            self.profile_watchdog();
        }
        self.maybe_ram();
        self.maybe_mcp();
        self.maybe_lsp();
        self.maybe_obsidian();
        self.maybe_monitor();
        self.write_status();
        // Až po zápisu statusu: telemetrie skládá vzorek z něj.
        self.maybe_telemetry();
    }

    /// MCP wing: ukončí MCP servery, které už nikdo nevlastní (orphans), volitelně
    /// i nečinné duplicity. Děti živého enginu se nikdy nekillují.
    fn maybe_mcp(&mut self) {
        let now = now_epoch();
        if !crate::mcp::should_run(&self.cfg, &self.mcp_state, now, &self.effective) {
            return;
        }
        let (killed, freed, detail) = crate::mcp::enforce(&self.cfg, &mut self.mcp_state, now);
        self.mcp_state.last_run_ts = now;
        if killed > 0 {
            self.log(&format!(
                "MCP wing: ukončeno {killed} osiřelých/duplicitních serverů ({detail}), ~{freed} MB"
            ));
        }
    }

    /// LSP wing: jazykové servery po projektech, úklid jen osiřelých/duplicit.
    /// Wing se aktivuje sám — když žádný server neběží, jen se nic neděje.
    fn maybe_lsp(&mut self) {
        let now = now_epoch();
        if !crate::lsp::should_run(&self.cfg, &self.lsp_state, now, &self.effective) {
            return;
        }
        let (killed, freed, detail) = crate::lsp::enforce(&self.cfg, &mut self.lsp_state, now);
        self.lsp_state.last_run_ts = now;
        if killed > 0 {
            self.log(&format!(
                "LSP wing: ukončeno {killed} osiřelých/duplicitních serverů ({detail}), ~{freed} MB"
            ));
        }
        if self.lsp_state.processes > 0 {
            if !self.lsp_announced {
                self.lsp_announced = true;
                let projects: Vec<String> = self
                    .lsp_state
                    .top_projects
                    .iter()
                    .take(3)
                    .map(|(n, c, mb)| format!("{n} ({c}×, {mb} MB)"))
                    .collect();
                self.log(&format!(
                    "LSP wing: {} serverů / {} projektů, {} MB{}",
                    self.lsp_state.processes,
                    self.lsp_state.groups,
                    self.lsp_state.rss_mb,
                    if projects.is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", projects.join(", "))
                    }
                ));
            }
        } else {
            self.lsp_announced = false;
        }
    }

    /// Obsidian wing: priorita na pozadí + restore, žádné zabíjení ani trim.
    /// Aktivuje se jen když Obsidian skutečně běží.
    fn maybe_obsidian(&mut self) {
        let now = now_epoch();
        if !crate::obsidian::should_run(&self.cfg, &self.obsidian_state, now) {
            return;
        }
        let fg = crate::obsidian::foreground_pid();
        let changed = crate::obsidian::enforce(&self.cfg, &mut self.obsidian_state, now, fg);
        self.obsidian_state.last_run_ts = now;
        if changed > 0 {
            self.log(&format!(
                "Obsidian wing: {} ({} procesů, {} MB)",
                self.obsidian_state.last_action,
                self.obsidian_state.processes,
                self.obsidian_state.rss_mb
            ));
        }
        if self.obsidian_state.detected {
            if !self.obsidian_announced {
                self.obsidian_announced = true;
                self.log(&format!(
                    "Obsidian wing: detekován ({} procesů, {} MB); na pozadí nice {}",
                    self.obsidian_state.processes,
                    self.obsidian_state.rss_mb,
                    self.cfg.obsidian_nice
                ));
            }
        } else {
            self.obsidian_announced = false;
        }
    }

    /// RAM optimizer: stupňovitá údržba, když je málo paměti nebo tlak (mimo TURBO).
    fn maybe_ram(&mut self) {
        let now = now_epoch();
        let planet = match crate::ram::plan(&self.cfg, &mut self.ram_state, now, &self.effective) {
            Some(p) => p,
            None => return,
        };
        let (ok, detail, freed) = crate::ram::optimize(&self.cfg, planet.level);
        crate::ram::record(&mut self.ram_state, now, &planet, &detail, freed);
        if ok {
            self.log(&format!(
                "RAM optimizer: {} → {} (uvolněno ~{freed} MB)",
                planet.reason, detail
            ));
        } else {
            self.log(&format!("RAM optimizer: selhalo ({detail})"));
        }
    }

    /// Monitor: levná adaptivní detekce v jednom background jobu; tick jen
    /// neblokujícím `try_recv` vyzvedne hotový výsledek a zaloguje případné alerty.
    fn maybe_monitor(&mut self) {
        let now = now_epoch();
        let logs = crate::monitor::maybe_tick(&self.cfg, &mut self.monitor_state, now);
        for l in logs {
            self.log(&l);
        }
    }

    /// Opt-in telemetrie: `telemetry::tick` sám pozná, jestli je vzorek na řadě
    /// (persistovaný `last_sample`, perioda `interval_s`) a vrací text jen při události —
    /// takže se neloguje každý tick. Vypnuto ⇒ okamžitý návrat: žádný zápis, žádná síť.
    fn maybe_telemetry(&mut self) {
        if !self.cfg.telemetry_enabled {
            return;
        }
        // Background monitor job může posílat kritický alert a zapisovat sdílený
        // telemetry state; pravidelný vzorek během běhu skenu přeskočíme.
        if crate::monitor::scan_in_flight(&self.monitor_state) {
            return;
        }
        let msg = match crate::telemetry::tick(&self.cfg) {
            Some(m) => m,
            None => return,
        };
        // Stejná zpráva podruhé = jen šum (fronta čeká na Telegram); logujeme změnu stavu.
        if self.telemetry_last_msg.as_deref() == Some(msg.as_str()) {
            return;
        }
        self.log(&msg);
        self.telemetry_last_msg = Some(msg);
    }

    /// GPU část profilu. Volá se tam, kde apply_profile — karty se ovládají
    /// stejně jako CPU (a se stejným snapshotem/restore).
    fn apply_gpu(&mut self) {
        let actions = crate::gpu::apply(&self.cfg, &self.effective, &self.gpu_snapshot);
        for a in actions {
            self.log(&format!("GPU: {a}"));
        }
    }

    /// Uvolní automatický hold (pokud drží) a připraví stav pro chlazení.
    pub(crate) fn release_auto(&mut self, why: &str) {
        if self.holds.remove("auto").is_some() {
            self.log(&format!("auto: {why} → boost uvolněn"));
        }
        self.auto_active = false;
        self.auto_since = 0;
        self.auto_pid = 0;
        self.auto_name.clear();
        self.auto_hold_since = None;
        self.load_since = None;
        self.calm_since = None;
        self.busy_ticks = 0;
        self.auto_progress = 0;
    }

    /// Posun klouzavého průměru. Jednovzorkové špičky (openode, background)
    /// nesmí spustit boost; EMA 0,4 reaguje ~1 s a zároveň je dost rychlá.
    fn update_ema(&mut self) {
        let (cpu, core) = (self.metrics.cpu_pct, self.metrics.max_core_pct);
        // Nejtíživější VLÁKNO v % jednoho jádra: spolehlivý signál single-thread
        // zátěže. Max. jádro z /proc/stat se při migraci vláken rozmělní
        // (1T střídá 40–100 %), kdežto vlákno si drží ~100 % trvale.
        let thread_pct = self.metrics.max_thread_pct;
        if !self.ema_ready {
            self.ema_cpu = cpu;
            self.ema_core = core;
            self.ema_thread = thread_pct;
            self.ema_ready = true;
        } else {
            self.ema_cpu = self.ema_cpu * 0.6 + cpu * 0.4;
            self.ema_core = self.ema_core * 0.6 + core * 0.4;
            self.ema_thread = self.ema_thread * 0.6 + thread_pct * 0.4;
        }
    }

    /// Automatický boost podle skutečné zátěže (ne podle jména procesu).
    /// Stavový automat: idle → arming → active → cooling → cooldown → idle.
    ///  • vstup: EMA průměru ≥ enter_pct NEBO EMA nejvytíženějšího vlákna
    ///    ≥ enter_core_pct nepřerušeně enter_s (min. 2 ticky = 1 s proti špičkám)
    ///  • výstup: EMA obojího pod exit prahy exit_s, ale až po min_hold_s
    ///  • cooldown_s: po uvolnění se boost znovu nezapne (brání cvrkání)
    ///  • teplota: při aktivní pojistce se boost nezapíná a držený se uvolní
    ///  • ruční profil (sticky): automatika nic nedělá
    fn update_auto_hold(&mut self) {
        self.update_ema();
        if !self.cfg.auto_enabled {
            if self.holds.contains_key("auto") {
                self.release_auto("vypnuto");
            }
            self.auto_state = "off";
            return;
        }
        if self.manual.is_some() {
            // Ruční profil má přednost; držet boost pod ním nemá smysl.
            if self.holds.contains_key("auto") {
                self.release_auto("ruční profil");
            }
            self.auto_state = "manual";
            return;
        }
        let now = Instant::now();
        // max_core je zdarma z /proc/stat; nezávisí na (throttlovaném) skenu procesů.
        let busy = self.ema_cpu >= self.cfg.auto_enter_pct
            || self.ema_core >= self.cfg.auto_enter_core_pct
            || self.ema_thread >= self.cfg.auto_enter_core_pct;
        let held = self.holds.contains_key("auto");
        // Adaptivní klidová hladina: učí se, jak vypadá „nečinný“ stroj.
        // Bez toho trvalý šum (postgres, prohlížeč, IDE) drží boost navěky.
        // Učí se jen mimo boost a mimo zátěž; dolů rychle, nahoru pomalu.
        if !held && !busy && !self.thermal {
            if !self.base_ready {
                self.base_cpu = self.ema_cpu;
                self.base_core = self.ema_core;
                self.base_ready = true;
            } else {
                let a = if self.ema_cpu < self.base_cpu {
                    0.30
                } else {
                    0.02
                };
                self.base_cpu = self.base_cpu * (1.0 - a) + self.ema_cpu * a;
                let b = if self.ema_core < self.base_core {
                    0.30
                } else {
                    0.02
                };
                self.base_core = self.base_core * (1.0 - b) + self.ema_core * b;
            }
        }
        // Útlum se měří na průměru a max. jádru (ne na procesu): proces může
        // mít mnoho vláken a zůstat „vysoký“ i když celková zátěž opadla.
        let cpu_floor = self.cfg.auto_exit_pct.max(self.base_cpu + 8.0);
        let core_floor = self.cfg.auto_exit_core_pct.max(self.base_core + 12.0);
        // Útlum se váže na proces, který boost vyvolal: jakmile skončí nebo
        // zleniví, boost se uvolní i když pozadí (IDE, DB) něco dělá.
        let target_alive =
            self.auto_pid > 0 && self.sampler.procs.iter().any(|p| p.pid == self.auto_pid);
        let target_pct = self
            .sampler
            .procs
            .iter()
            .find(|p| p.pid == self.auto_pid)
            .map(|p| p.cpu_pct)
            .unwrap_or(0.0);
        let target_calm =
            self.auto_pid > 0 && (!target_alive || target_pct <= self.cfg.auto_exit_core_pct);
        let calm = if held && self.auto_pid > 0 {
            target_calm
        } else {
            self.ema_cpu <= cpu_floor && self.ema_core <= core_floor
        };

        if held {
            if self.thermal {
                self.release_auto("teplotní pojistka");
                self.auto_state = "thermal";
                self.cooldown_until = Some(now + Duration::from_secs(self.cfg.auto_cooldown_s));
                return;
            }
            if calm {
                let since = *self.calm_since.get_or_insert(now);
                self.auto_state = "cooling";
                let held_for = self
                    .auto_hold_since
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0);
                self.auto_progress = pct_u8(since.elapsed().as_secs(), self.cfg.auto_exit_s);
                if since.elapsed().as_secs() >= self.cfg.auto_exit_s
                    && held_for >= self.cfg.auto_min_hold_s
                {
                    self.release_auto("zátěž opadla");
                    self.cooldown_until = Some(now + Duration::from_secs(self.cfg.auto_cooldown_s));
                    self.auto_state = "cooldown";
                    self.auto_progress = 0;
                }
            } else {
                // mezi prahy: drž boost, ale zruš čekání na útlum
                self.calm_since = None;
                self.auto_state = "active";
                self.auto_progress = 0;
            }
            return;
        }

        if self.thermal {
            self.load_since = None;
            self.busy_ticks = 0;
            self.auto_state = "thermal";
            self.auto_progress = 0;
            return;
        }
        if let Some(until) = self.cooldown_until {
            if now < until {
                self.auto_state = "cooldown";
                self.auto_progress = 0;
                return;
            }
            self.cooldown_until = None;
        }
        if busy {
            self.busy_ticks = self.busy_ticks.saturating_add(1);
            let since = *self.load_since.get_or_insert(now);
            self.auto_progress = pct_u8(since.elapsed().as_secs(), self.cfg.auto_enter_s);
            if self.busy_ticks >= 2 && since.elapsed().as_secs() >= self.cfg.auto_enter_s {
                let p = self.cfg.auto_profile.clone();
                self.holds.insert(
                    "auto".to_string(),
                    Hold {
                        profile: p.clone(),
                        kind: "auto",
                        since: now_epoch(),
                        ttl: None,
                    },
                );
                self.auto_active = true;
                self.auto_state = "active";
                self.auto_progress = 0;
                self.auto_since = now_epoch();
                self.auto_pid = self.metrics.max_thread_pid;
                self.auto_name = self.metrics.max_thread_name.clone();
                self.auto_hold_since = Some(now);
                self.calm_since = None;
                self.log(&format!(
                    "auto: zátěž {:.0}% (vlákno {:.0}%) → drží {p}",
                    self.ema_cpu, self.ema_thread
                ));
            } else {
                self.auto_state = "arming";
            }
        } else {
            self.busy_ticks = 0;
            self.load_since = None;
            self.auto_state = "idle";
            self.auto_progress = 0;
        }
    }

    /// Když někdo (cpu-mode, ruční zápis, powertop) přepíše governor/EPP/
    /// no_turbo/max_perf_pct/min_freq mimo démona, vrátí hodnoty zpět.
    fn profile_watchdog(&mut self) {
        if self.effective.is_empty() {
            return;
        }
        let drift =
            crate::sysfs::profile_drift(&self.cfg, &self.effective, &self.snapshot, self.thermal);
        if !drift.is_empty() {
            apply_profile(&self.cfg, &self.effective, &self.snapshot, self.thermal);
            self.apply_gpu();
            self.applied_thermal = self.thermal;
            self.log(&format!(
                "watchdog: drift ({}) → znovu aplikuji profil {}",
                drift.join(", "),
                self.effective
            ));
        }
    }

    /// Pojistka běží nad MEDIÁNEM posledních 7 vzorků (≈3,5 s), ne nad okamžitou hodnotou:
    /// package teplota při zátěži skáče o 15–20 °C za sekundu a surová hodnota pojistku
    /// přepínala několikrát za minutu (spam v logu + zbytečné zápisy do sysfs).
    /// Vypnutí navíc nejdřív po MIN_ON_S sekundách.
    /// Pojistka vychází hlavně z HW throttlingu (kernel čítače thermal_throttle/*), které
    /// nezávisí na (nespolehlivých) senzorech: skutečné omezení CPU = skutečné přehřátí.
    /// Teplota z coretemp se bere jen v režimu `thermal_source = temp|both`, a to jako
    /// medián posledních 7 vzorků (surová hodnota skáče o 15–20 °C za sekundu).
    /// Pojistka drží aspoň `throttle_hold_s` po poslední události (u teploty min. 20 s).
    fn update_thermal(&mut self) {
        const WINDOW: usize = 7;
        const MIN_ON_S: u64 = 20;
        let use_throttle = self.cfg.thermal_source != "temp";
        let use_temp = self.cfg.thermal_source != "throttle";

        // --- throttle události ---
        let mut throttled_now = false;
        if let Some(c) = self.metrics.throttle_count {
            if let Some(prev) = self.throttle_prev {
                if c > prev {
                    self.throttle_events += c - prev;
                    self.throttle_last = Some(Instant::now());
                    throttled_now = true;
                }
            }
            self.throttle_prev = Some(c);
        }
        let throttle_active = use_throttle
            && self
                .throttle_last
                .map(|t| t.elapsed().as_secs() < self.cfg.throttle_hold_s)
                .unwrap_or(false);

        // --- teplota (jen informativně, pokud není důvěryhodná) ---
        let mut temp_hot = false;
        let mut temp_cool = true;
        if self.metrics.temp_known {
            self.temp_hist.push_back(self.metrics.temp_c);
            while self.temp_hist.len() > WINDOW {
                self.temp_hist.pop_front();
            }
            let mut v: Vec<f64> = self.temp_hist.iter().copied().collect();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let t = v[v.len() / 2];
            self.temp_smooth = t;
            if v.len() >= 3 {
                temp_hot = t >= self.cfg.temp_limit_c;
                temp_cool = t <= self.cfg.temp_recover_c;
            }
        }

        let want_on = throttle_active || (use_temp && temp_hot);
        let can_off = !throttle_active && (!use_temp || temp_cool);
        if !self.thermal && want_on {
            self.thermal = true;
            self.thermal_since = Instant::now();
            let why = if throttled_now || throttle_active {
                format!(
                    "CPU throttling ({} událostí od startu)",
                    self.throttle_events
                )
            } else {
                format!(
                    "medián {}°C ≥ {}°C",
                    f1(self.temp_smooth),
                    f1(self.cfg.temp_limit_c)
                )
            };
            if self.cfg.thermal_max_pct > 0 {
                self.log(&format!(
                    "teplotní pojistka ZAP: {why} → strop max_perf_pct={} %",
                    self.cfg.thermal_max_pct
                ));
            } else {
                self.log(&format!("teplotní pojistka ZAP: {why}"));
            }
        } else if self.thermal && can_off && self.thermal_since.elapsed().as_secs() >= MIN_ON_S {
            self.thermal = false;
            self.log("teplotní pojistka VYP: bez throttlingu, teplota v normě → plný profil");
        }
    }

    fn update_watch_holds(&mut self) {
        let now = now_epoch();
        let mut acquire: Vec<(String, String)> = Vec::new();
        let mut release: Vec<String> = Vec::new();
        for rule in &self.cfg.watch {
            let matched = self.sampler.procs.iter().any(|p| {
                rule.patterns
                    .iter()
                    .any(|pat| p.cmdline.contains(pat.as_str()))
            });
            let held = matches!(self.holds.get(&rule.id), Some(h) if h.kind == "watch");
            if matched && !held {
                acquire.push((rule.id.clone(), rule.profile.clone()));
            } else if !matched && held {
                release.push(rule.id.clone());
            }
        }
        for (id, profile) in acquire {
            self.log(&format!("watch: {id} běží → drží {profile}"));
            self.holds.insert(
                id,
                Hold {
                    profile,
                    kind: "watch",
                    since: now,
                    ttl: None,
                },
            );
        }
        for id in release {
            self.holds.remove(&id);
            self.log(&format!("watch: {id} skončil → uvolněno"));
        }
        // TTL expirace socket holdů
        let expired: Vec<String> = self
            .holds
            .iter()
            .filter(|(_, h)| {
                h.kind == "socket" && h.ttl.map(|t| now >= h.since + t).unwrap_or(false)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for id in expired {
            self.holds.remove(&id);
            self.log(&format!("hold {id} vypršel (TTL)"));
        }
    }

    /// Spočítá efektivní profil (manual > nejvyšší hold > default) + teplotní strop.
    pub(crate) fn compute_effective(&mut self, apply: bool) {
        let (mut base, mut reason): (String, String);
        if let Some(m) = &self.manual {
            base = m.clone();
            reason = "ručně (sticky)".to_string();
        } else {
            let on_battery = self.cfg.battery_profile != "off" && crate::sysfs::on_battery();
            base = if on_battery {
                self.cfg.battery_profile.clone()
            } else {
                self.cfg.default_profile.clone()
            };
            let mut best = rank(&base);
            for h in self.holds.values() {
                let r = rank(&h.profile);
                // při shodě priorit vyhrává performance (je nadmnožina boostu: GPU lock)
                if r > best || (r == best && h.profile == "performance" && base != "performance") {
                    best = r;
                    base = h.profile.clone();
                }
            }
            if best > rank(&self.cfg.default_profile) {
                let ids: Vec<String> = self
                    .holds
                    .iter()
                    .filter(|(_, h)| rank(&h.profile) == best)
                    .map(|(k, _)| k.clone())
                    .collect();
                reason = format!("drží: {}", ids.join(", "));
            } else if on_battery {
                reason = "baterie".to_string();
            } else {
                reason = "výchozí".to_string();
            }
        }
        let mut eff = base;
        if self.thermal && rank(&eff) > rank("normal") {
            eff = "normal".to_string();
            reason = format!("{reason} → teplotní pojistka");
        }
        if apply && (eff != self.effective || self.thermal != self.applied_thermal) {
            apply_profile(&self.cfg, &eff, &self.snapshot, self.thermal);
            self.apply_gpu();
            self.applied_thermal = self.thermal;
            if eff != self.effective {
                let cap = if self.thermal && self.cfg.thermal_max_pct > 0 {
                    format!(", max_perf_pct={}", self.cfg.thermal_max_pct)
                } else {
                    String::new()
                };
                self.log(&format!("profil → {eff} ({reason}{cap})"));
            }
        }
        self.effective = eff;
        self.reason = reason;
    }

    fn maybe_baseline(&mut self) {
        if !self.cfg.baseline_apply {
            return;
        }
        if self.last_base_check.elapsed() >= Duration::from_secs(10) {
            self.last_base_check = Instant::now();
            self.base_drift = sysctl_check(&self.cfg);
            if !self.base_drift.is_empty()
                && self.last_base_apply.elapsed()
                    >= Duration::from_secs(self.cfg.baseline_reapply_s)
            {
                let n = sysctl_apply(&self.cfg);
                self.last_base_apply = Instant::now();
                self.log(&format!(
                    "baseline: obnoveno {n} hodnot (drift: {})",
                    self.base_drift.join(", ")
                ));
                self.base_drift = sysctl_check(&self.cfg);
            }
        }
    }

    fn reload(&mut self) {
        let runtime = self.cfg.runtime_dir.clone();
        self.cfg = crate::config::Config::load(&self.cfg_path, runtime);
        self.log("konfigurace znovu načtena (reload)");
        self.base_drift = sysctl_check(&self.cfg);
        self.compute_effective(true);
        self.write_status();
    }

    fn shutdown(&mut self) {
        self.log("stop: obnovuji původní hodnoty (snapshot)");
        restore_snapshot(&self.cfg, &self.snapshot);
        crate::gpu::restore(&self.cfg, &self.gpu_snapshot);
        if crate::obsidian::restore_all(&mut self.obsidian_state) > 0 {
            self.log("Obsidian wing: při stopu vrácena priorita");
        }
        let _ = fs::remove_file(&self.socket_path);
        let _ = fs::remove_file(&self.status_path);
    }

    pub(crate) fn log(&mut self, msg: &str) {
        println!("[so] {msg}");
        self.actions.push_back((now_epoch(), msg.to_string()));
        while self.actions.len() > self.cfg.log_lines {
            self.actions.pop_front();
        }
    }
}

fn pct_u8(done: u64, total: u64) -> u8 {
    done.saturating_mul(100)
        .checked_div(total)
        .map(|v| v.min(100) as u8)
        .unwrap_or(100)
}

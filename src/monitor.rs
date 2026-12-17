//! Monitor — levná adaptivní detekce nových kernel I/O chyb a opakovaných
//! pádů služeb. Používá jen read-only příkazy spouštěné bez shellu, s tvrdým
//! timeoutem a bez ukládání raw logů. Kritické Telegram alerty sdílí opt-in
//! nastavení a rozpočet s telemetrií (`[telemetry] enabled = 1`), jsou
//! deduplikované cooldownem, stropem na sken a stropem za hodinu.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use crate::config::Config;
use crate::sysfs::esc;

const CMD_TIMEOUT_S: &str = "2";
const MAX_ALERT_HISTORY: usize = 20;
const MAX_ISSUE_KEYS: usize = 64;

#[derive(Clone, Debug)]
pub struct AlertRecord {
    pub ts: u64,
    pub severity: &'static str,
    pub kind: &'static str,
    pub key: String,
    pub message: String,
    pub sent: bool,
}

#[derive(Debug)]
pub struct MonitorState {
    pub last_scan: Option<Instant>,
    pub interval_s: u64,
    pub last_scan_ts: u64,
    pub io_last_ts: u64,
    pub io_known: bool,
    pub io_reason: String,
    pub io_recent: u64,
    pub io_new: u64,
    pub io_last_error_ts: u64,
    pub svc_known: bool,
    pub svc_reason: String,
    pub failed_units: Vec<String>,
    pub repeated: Vec<(String, u64)>,
    pub alerts: VecDeque<AlertRecord>,
    pub alert_ts: BTreeMap<String, u64>,
    pub alerted_count: BTreeMap<String, u64>,
    pub hour_alerts: Vec<u64>,
    pub suppressed: u64,
    pub last_alert_ts: u64,
    /// At most one background scan job may be in flight; the receiver is
    /// polled non-blockingly from the daemon tick and never cloned.
    inflight: Option<Receiver<ScanOutcome>>,
}

#[derive(Debug)]
struct ScanOutcome {
    state: MonitorState,
    logs: Vec<String>,
}

impl Clone for MonitorState {
    fn clone(&self) -> Self {
        MonitorState {
            last_scan: self.last_scan,
            interval_s: self.interval_s,
            last_scan_ts: self.last_scan_ts,
            io_last_ts: self.io_last_ts,
            io_known: self.io_known,
            io_reason: self.io_reason.clone(),
            io_recent: self.io_recent,
            io_new: self.io_new,
            io_last_error_ts: self.io_last_error_ts,
            svc_known: self.svc_known,
            svc_reason: self.svc_reason.clone(),
            failed_units: self.failed_units.clone(),
            repeated: self.repeated.clone(),
            alerts: self.alerts.clone(),
            alert_ts: self.alert_ts.clone(),
            alerted_count: self.alerted_count.clone(),
            hour_alerts: self.hour_alerts.clone(),
            suppressed: self.suppressed,
            last_alert_ts: self.last_alert_ts,
            inflight: None,
        }
    }
}

pub fn init(cfg: &Config) -> MonitorState {
    let min = min_interval(cfg);
    let mut st = MonitorState {
        last_scan: None,
        interval_s: min,
        last_scan_ts: 0,
        io_last_ts: 0,
        io_known: true,
        io_reason: String::new(),
        io_recent: 0,
        io_new: 0,
        io_last_error_ts: 0,
        svc_known: true,
        svc_reason: String::new(),
        failed_units: Vec::new(),
        repeated: Vec::new(),
        alerts: VecDeque::new(),
        alert_ts: BTreeMap::new(),
        alerted_count: BTreeMap::new(),
        hour_alerts: Vec::new(),
        suppressed: 0,
        last_alert_ts: 0,
        inflight: None,
    };
    load_state(cfg, &mut st);
    st.interval_s = min;
    st
}

fn min_interval(cfg: &Config) -> u64 {
    cfg.monitor_interval_s.clamp(5, 3600)
}

fn max_interval(cfg: &Config) -> u64 {
    cfg.monitor_max_interval_s
        .clamp(30, 86_400)
        .max(min_interval(cfg))
}

fn state_path(cfg: &Config) -> PathBuf {
    cfg.runtime_dir.join("monitor.state")
}

fn load_state(cfg: &Config, st: &mut MonitorState) {
    let text = match fs::read_to_string(state_path(cfg)) {
        Ok(t) => t,
        Err(_) => return,
    };
    for line in text.lines().take(512) {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "io_last_ts" => st.io_last_ts = v.trim().parse().unwrap_or(0),
            "hour" => {
                st.hour_alerts = v
                    .split(',')
                    .filter_map(|x| x.trim().parse::<u64>().ok())
                    .take(128)
                    .collect();
            }
            _ => {
                if let Some(key) = k.trim().strip_prefix("issue.") {
                    if !valid_key(key) || st.alert_ts.len() >= MAX_ISSUE_KEYS {
                        continue;
                    }
                    let mut it = v.split(',');
                    let ts = it.next().and_then(|x| x.trim().parse::<u64>().ok());
                    let cnt = it.next().and_then(|x| x.trim().parse::<u64>().ok());
                    if let Some(ts) = ts {
                        st.alert_ts.insert(key.to_string(), ts);
                        if let Some(c) = cnt {
                            st.alerted_count.insert(key.to_string(), c);
                        }
                    }
                }
            }
        }
    }
}

fn render_state(st: &MonitorState) -> String {
    let mut out = String::new();
    out.push_str(&format!("io_last_ts={}\n", st.io_last_ts));
    let hour: Vec<String> = st.hour_alerts.iter().map(|t| t.to_string()).collect();
    out.push_str(&format!("hour={}\n", hour.join(",")));
    for (key, ts) in &st.alert_ts {
        if !valid_key(key) {
            continue;
        }
        let cnt = st.alerted_count.get(key).copied().unwrap_or(0);
        out.push_str(&format!("issue.{key}={ts},{cnt}\n"));
    }
    out
}

fn save_state(cfg: &Config, st: &MonitorState) {
    let path = state_path(cfg);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let body = render_state(st);
    let res = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut f| f.write_all(body.as_bytes()));
    if res.is_ok() {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 96
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | ':' | '-'))
}

/// Sanitizuje název systemd jednotky; cokoli divného se zahodí.
fn sanitize_unit(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t.len() > 96 {
        return None;
    }
    if t.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | ':' | '-'))
    {
        Some(t.to_string())
    } else {
        None
    }
}

/// Oříznutý shell-free příkaz s tvrdým timeoutem. Vrací jen stdout při exit 0;
/// chyby jsou obecné důvody bez raw stderr.
fn run_bounded(program: &str, args: &[String]) -> Result<String, String> {
    let timeout = if Path::new("/usr/bin/timeout").exists() {
        "/usr/bin/timeout"
    } else if Path::new("/bin/timeout").exists() {
        "/bin/timeout"
    } else {
        return Err("timeout unavailable".to_string());
    };
    let out = Command::new(timeout)
        .arg("--kill-after=1")
        .arg(CMD_TIMEOUT_S)
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "unavailable".to_string(),
            std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
            _ => "run failed".to_string(),
        })?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout);
        return Ok(text.chars().take(262_144).collect());
    }
    match out.status.code() {
        Some(124) | Some(137) => Err("timeout".to_string()),
        Some(126) | Some(127) => Err("unavailable".to_string()),
        Some(_) => Err("command failed or privilege denied".to_string()),
        None => Err("terminated".to_string()),
    }
}

/// Jedna chyba jádra se počítá jako I/O, jen když řádek odpovídá známému
/// vzoru; obsah řádku se nikdy neukládá ani neposílá.
pub fn is_io_error(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    [
        "i/o error",
        "buffer i/o error",
        "critical medium error",
        "medium error",
        "blk_update_request",
        "ext4-fs error",
        "btrfs error",
        "xfs error",
        "nvme error",
        "ata error",
    ]
    .iter()
    .any(|p| l.contains(p))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct JournalScan {
    pub new_errors: u64,
    pub recent_errors: u64,
    pub max_ts: u64,
}

/// Přečte výstup `journalctl -o short-unix` a spočítá I/O chyby. Raw text
/// zpráv se zahazuje hned po klasifikaci.
pub fn classify_journal(text: &str, last_ts: u64, now: u64, window_s: u64) -> JournalScan {
    let mut scan = JournalScan::default();
    // Keep the journal cursor in microseconds, status timestamps in seconds.
    let since_recent = now.saturating_sub(window_s).saturating_mul(1_000_000);
    for line in text.lines() {
        let mut parts = line.splitn(2, ' ');
        let Some(ts_tok) = parts.next() else { continue };
        let Ok(ts_f) = ts_tok.trim().parse::<f64>() else {
            continue;
        };
        if !ts_f.is_finite() || ts_f < 0.0 {
            continue;
        }
        let ts = (ts_f * 1_000_000.0).round() as u64;
        let rest = parts.next().unwrap_or("");
        if ts > scan.max_ts {
            scan.max_ts = ts;
        }
        if !is_io_error(rest) {
            continue;
        }
        if last_ts == 0 {
            if ts >= since_recent {
                scan.recent_errors += 1;
            }
        } else if ts > last_ts {
            scan.new_errors += 1;
            if ts >= since_recent {
                scan.recent_errors += 1;
            }
        }
    }
    scan
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceInfo {
    pub id: String,
    pub restarts: u64,
    pub state: String,
}

/// Parser `systemctl show -p Id,NRestarts,ActiveState` (bloky oddělené
/// prázdným řádkem). Počet jednotek je omezený.
pub fn parse_services(text: &str) -> Vec<ServiceInfo> {
    let mut out = Vec::new();
    let mut id: Option<String> = None;
    let mut restarts: u64 = 0;
    let mut state = String::new();
    let mut flush = |id: &mut Option<String>, restarts: &mut u64, state: &mut String| {
        if let Some(unit) = id.take() {
            if out.len() < 256 {
                out.push(ServiceInfo {
                    id: unit,
                    restarts: *restarts,
                    state: std::mem::take(state),
                });
            }
        }
        *restarts = 0;
        state.clear();
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            flush(&mut id, &mut restarts, &mut state);
            continue;
        }
        if let Some(v) = line.strip_prefix("Id=") {
            if id.is_none() {
                id = sanitize_unit(v);
            }
        } else if let Some(v) = line.strip_prefix("NRestarts=") {
            restarts = v.trim().parse::<u64>().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("ActiveState=") {
            state = v.trim().chars().take(16).collect();
        }
    }
    flush(&mut id, &mut restarts, &mut state);
    out
}

fn io_args(last_ts: u64) -> Vec<String> {
    let mut args = vec![
        "-k".to_string(),
        "-p".to_string(),
        "err".to_string(),
        "-n".to_string(),
        "50".to_string(),
        "--no-pager".to_string(),
        "-o".to_string(),
        "short-unix".to_string(),
    ];
    if last_ts != 0 {
        args.push("--since".to_string());
        args.push(format!(
            "@{}.{:06}",
            last_ts / 1_000_000,
            last_ts % 1_000_000
        ));
    }
    args
}

fn scan_io(cfg: &Config, st: &mut MonitorState, epoch: u64, res: Result<String, String>) -> u64 {
    let baseline = st.io_last_ts == 0;
    match res {
        Ok(text) => {
            let scan = classify_journal(&text, st.io_last_ts, epoch, cfg.monitor_window_s);
            st.io_known = true;
            st.io_reason.clear();
            if baseline {
                st.io_last_ts = scan.max_ts.max(epoch.saturating_mul(1_000_000)).max(1);
                st.io_new = 0;
                st.io_recent = scan.recent_errors;
                if scan.max_ts > 0 {
                    st.io_last_error_ts = scan.max_ts / 1_000_000;
                }
            } else {
                st.io_new = scan.new_errors;
                st.io_recent = scan.recent_errors;
                if scan.new_errors > 0 {
                    st.io_last_error_ts = scan.max_ts / 1_000_000;
                }
                if scan.max_ts > st.io_last_ts {
                    st.io_last_ts = scan.max_ts;
                }
            }
            st.io_new
        }
        Err(reason) => {
            st.io_known = false;
            st.io_reason = reason;
            st.io_new = 0;
            0
        }
    }
}

fn services_args() -> Vec<String> {
    vec![
        "show".to_string(),
        "--type=service".to_string(),
        "-p".to_string(),
        "Id,NRestarts,ActiveState".to_string(),
        "--no-pager".to_string(),
    ]
}

fn scan_services(cfg: &Config, st: &mut MonitorState, res: Result<String, String>) -> bool {
    match res {
        Ok(text) => {
            let units = parse_services(&text);
            let mut failed = Vec::new();
            let mut repeated = Vec::new();
            let mut changed = false;
            for u in units {
                if u.state == "failed" {
                    failed.push(u.id.clone());
                }
                if u.restarts >= cfg.monitor_crash_threshold {
                    let key = format!("crash:{}", u.id);
                    let prev = st.alerted_count.get(&key).copied().unwrap_or(0);
                    if u.restarts != prev {
                        changed = true;
                    }
                    repeated.push((u.id, u.restarts));
                }
            }
            failed.sort();
            failed.truncate(64);
            repeated.sort_by(|a, b| a.0.cmp(&b.0));
            repeated.truncate(64);
            let before: Vec<(String, u64)> = st
                .repeated
                .iter()
                .filter(|(_, n)| *n >= cfg.monitor_crash_threshold)
                .cloned()
                .collect();
            if before != repeated {
                changed = true;
            }
            st.failed_units = failed;
            st.repeated = repeated;
            st.svc_known = true;
            st.svc_reason.clear();
            changed
        }
        Err(reason) => {
            st.svc_known = false;
            st.svc_reason = reason;
            st.failed_units.clear();
            st.repeated.clear();
            false
        }
    }
}

fn prune_hour(st: &mut MonitorState, epoch: u64) {
    let cutoff = epoch.saturating_sub(3600);
    st.hour_alerts.retain(|t| *t >= cutoff);
    if st.hour_alerts.len() > 3600 {
        let drop = st.hour_alerts.len() - 3600;
        st.hour_alerts.drain(0..drop);
    }
}

fn trim_issue_keys(st: &mut MonitorState) {
    while st.alert_ts.len() > MAX_ISSUE_KEYS {
        let oldest = st
            .alert_ts
            .iter()
            .min_by_key(|(_, ts)| **ts)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                st.alert_ts.remove(&k);
                st.alerted_count.remove(&k);
            }
            None => break,
        }
    }
    st.alerted_count.retain(|k, _| st.alert_ts.contains_key(k));
}

#[allow(clippy::too_many_arguments)]
fn emit_alert(
    cfg: &Config,
    st: &mut MonitorState,
    epoch: u64,
    key: &str,
    kind: &'static str,
    message: String,
    count: Option<u64>,
    per_scan: &mut u64,
    logs: &mut Vec<String>,
) {
    if !valid_key(key) {
        return;
    }
    if let Some(ts) = st.alert_ts.get(key).copied() {
        if epoch.saturating_sub(ts) < cfg.monitor_alert_cooldown_s {
            st.suppressed = st.suppressed.saturating_add(1);
            return;
        }
    }
    prune_hour(st, epoch);
    if st.hour_alerts.len() as u64 >= cfg.monitor_max_alerts_per_hour
        || *per_scan >= cfg.monitor_max_alerts_per_scan
    {
        st.suppressed = st.suppressed.saturating_add(1);
        return;
    }
    let telegram_opt_in = cfg.telemetry_enabled && cfg.monitor_telegram_enabled;
    let mut sent = false;
    if telegram_opt_in {
        match crate::telemetry::send_critical(cfg, &message) {
            Ok(ok) => sent = ok,
            Err(reason) => logs.push(format!("monitor: kritický alert neodeslán ({reason})")),
        }
    }
    let rec = AlertRecord {
        ts: epoch,
        severity: "critical",
        kind,
        key: key.to_string(),
        message: message.clone(),
        sent,
    };
    st.alerts.push_front(rec);
    while st.alerts.len() > MAX_ALERT_HISTORY {
        st.alerts.pop_back();
    }
    st.alert_ts.insert(key.to_string(), epoch);
    if let Some(c) = count {
        st.alerted_count.insert(key.to_string(), c);
    }
    st.hour_alerts.push(epoch);
    st.last_alert_ts = epoch;
    *per_scan += 1;
    trim_issue_keys(st);
    logs.push(format!(
        "monitor: {message}{}",
        if sent {
            " [Telegram odesláno]"
        } else if telegram_opt_in {
            " [Telegram neodesláno]"
        } else {
            " [jen lokálně]"
        }
    ));
}

/// True while the single background monitor job is running. Daemon používá
/// tento příznak k přeskočení pravidelného telemetrického vzorku, aby se dva
/// zápisy nesdíleného telemetry stavu nepotkaly (monitor může posílat alert).
pub fn scan_in_flight(st: &MonitorState) -> bool {
    st.inflight.is_some()
}

/// Jeden naplánovaný sken. Volá se z daemon ticku a nikdy neblokuje: pokud je
/// čas, spustí nejvýše jeden background job, jehož výsledek se vyzvedne
/// neblokujícím `try_recv` při některém dalším ticku.
pub fn maybe_tick(cfg: &Config, st: &mut MonitorState, epoch: u64) -> Vec<String> {
    let mut logs = Vec::new();
    collect_finished_scan(st, &mut logs);
    if !cfg.monitor_enabled || st.inflight.is_some() {
        return logs;
    }
    if let Some(last) = st.last_scan {
        if last.elapsed().as_secs() < st.interval_s.max(1) {
            return logs;
        }
    }
    start_scan_job(cfg, st, epoch);
    logs
}

fn collect_finished_scan(st: &mut MonitorState, logs: &mut Vec<String>) {
    let Some(rx) = st.inflight.take() else {
        return;
    };
    match rx.try_recv() {
        Ok(outcome) => {
            *st = outcome.state;
            st.inflight = None;
            logs.extend(outcome.logs);
        }
        Err(TryRecvError::Empty) => {
            st.inflight = Some(rx);
        }
        Err(TryRecvError::Disconnected) => {
            // Background job skončil bez výsledku; další pokus přijde po intervalu.
        }
    }
}

fn start_scan_job(cfg: &Config, st: &mut MonitorState, epoch: u64) {
    st.last_scan = Some(Instant::now());
    st.last_scan_ts = epoch;
    let io_last_ts = st.io_last_ts;
    spawn_scan_job(cfg, st, epoch, move || {
        let io_res = run_bounded("journalctl", &io_args(io_last_ts));
        let svc_res = run_bounded("systemctl", &services_args());
        (io_res, svc_res)
    });
}

/// Spustí nejvýše jeden pojmenovaný background job. Job provede read-only
/// příkazy, aplikuje výsledky (včetně případného opt-in Telegram alertu) a
/// pošle hotový stav zpět hlavnímu vláknu kanálem.
fn spawn_scan_job<F>(cfg: &Config, st: &mut MonitorState, epoch: u64, runner: F)
where
    F: FnOnce() -> (Result<String, String>, Result<String, String>) + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let mut snapshot = st.clone();
    snapshot.inflight = None;
    let cfg_bg = cfg.clone();
    st.inflight = Some(rx);
    let spawned = std::thread::Builder::new()
        .name("so-monitor".to_string())
        .spawn(move || {
            let (io_res, svc_res) = runner();
            let logs = apply_scan_results(&cfg_bg, &mut snapshot, epoch, io_res, svc_res);
            snapshot.inflight = None;
            let _ = tx.send(ScanOutcome {
                state: snapshot,
                logs,
            });
        });
    if spawned.is_err() {
        st.inflight = None;
    }
}

/// Jádro ticku oddělené od spouštění příkazů, aby šlo testovat s reálnými
/// výstupy `journalctl` a `systemctl show` bez volání systémových nástrojů.
fn apply_scan_results(
    cfg: &Config,
    st: &mut MonitorState,
    epoch: u64,
    io_res: Result<String, String>,
    svc_res: Result<String, String>,
) -> Vec<String> {
    let min = min_interval(cfg);
    let max = max_interval(cfg);
    let mut logs = Vec::new();
    let io_new = scan_io(cfg, st, epoch, io_res);
    let svc_changed = scan_services(cfg, st, svc_res);
    let mut anomaly = io_new > 0 || svc_changed;
    let mut per_scan = 0u64;
    let mut staged: Vec<(String, &'static str, String, Option<u64>)> = Vec::new();
    if io_new > 0 {
        staged.push((
            "io:kmsg".to_string(),
            "io",
            format!(
                "CRITICAL monitor: {io_new} nových kernel I/O chyb (v okně {} s: {})",
                cfg.monitor_window_s, st.io_recent
            ),
            Some(io_new),
        ));
    }
    let repeated = st.repeated.clone();
    for (unit, restarts) in repeated {
        if restarts < cfg.monitor_crash_threshold {
            continue;
        }
        let key = format!("crash:{unit}");
        let prev = st.alerted_count.get(&key).copied().unwrap_or(0);
        if restarts <= prev {
            continue;
        }
        staged.push((
            key,
            "crash",
            format!(
                "CRITICAL monitor: služba {unit} opakovaně padá ({restarts} restartů, práh {})",
                cfg.monitor_crash_threshold
            ),
            Some(restarts),
        ));
    }
    let before_suppressed = st.suppressed;
    for (key, kind, msg, count) in staged {
        emit_alert(
            cfg,
            st,
            epoch,
            &key,
            kind,
            msg,
            count,
            &mut per_scan,
            &mut logs,
        );
    }
    if st.suppressed > before_suppressed {
        anomaly = true;
    }
    let next = if anomaly {
        min
    } else {
        st.interval_s.saturating_mul(2).clamp(min, max)
    };
    st.interval_s = next;
    save_state(cfg, st);
    logs
}

pub fn status_json(cfg: &Config, st: &MonitorState) -> String {
    let failed: Vec<String> = st
        .failed_units
        .iter()
        .map(|u| format!("\"{}\"", esc(u)))
        .collect();
    let repeated: Vec<String> = st
        .repeated
        .iter()
        .map(|(u, n)| format!("[\"{}\", {n}]", esc(u)))
        .collect();
    let alerts: Vec<String> = st
        .alerts
        .iter()
        .map(|a| {
            format!(
                "{{\"ts\": {}, \"severity\": \"{}\", \"kind\": \"{}\", \"key\": \"{}\", \"message\": \"{}\", \"sent\": {}}}",
                a.ts,
                esc(a.severity),
                esc(a.kind),
                esc(&a.key),
                esc(&a.message),
                a.sent
            )
        })
        .collect();
    format!(
        "{{\"enabled\": {}, \"interval_s\": {}, \"last_scan_ts\": {}, \"telegram_enabled\": {}, \"kernel_io\": {{\"known\": {}, \"recent_errors\": {}, \"new_errors\": {}, \"last_error_ts\": {}, \"window_s\": {}, \"reason\": \"{}\"}}, \"services\": {{\"known\": {}, \"failed\": [{}], \"repeated\": [{}], \"crash_threshold\": {}, \"reason\": \"{}\"}}, \"alerts\": [{}], \"last_alert_ts\": {}, \"suppressed\": {}}}",
        cfg.monitor_enabled,
        st.interval_s,
        st.last_scan_ts,
        cfg.telemetry_enabled && cfg.monitor_telegram_enabled,
        st.io_known,
        st.io_recent,
        st.io_new,
        st.io_last_error_ts,
        cfg.monitor_window_s,
        esc(&st.io_reason),
        st.svc_known,
        failed.join(", "),
        repeated.join(", "),
        cfg.monitor_crash_threshold,
        esc(&st.svc_reason),
        alerts.join(", "),
        st.last_alert_ts,
        st.suppressed
    )
}

// ---------------------------------------------------------------------------
// Testy (offline; bez spouštění systémových příkazů a bez sítě)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> Config {
        let mut c = Config::defaults(PathBuf::from("/tmp/so-monitor-test"));
        c.telemetry_enabled = false;
        c.monitor_enabled = true;
        c.monitor_interval_s = 30;
        c.monitor_max_interval_s = 300;
        c.monitor_crash_threshold = 3;
        c.monitor_window_s = 900;
        c.monitor_alert_cooldown_s = 1800;
        c.monitor_max_alerts_per_hour = 4;
        c.monitor_max_alerts_per_scan = 3;
        c.monitor_telegram_enabled = false;
        c
    }

    fn empty_state(cfg: &Config) -> MonitorState {
        let mut st = init(cfg);
        st.io_last_ts = 0;
        st.alert_ts.clear();
        st.alerted_count.clear();
        st.hour_alerts.clear();
        st.interval_s = cfg.monitor_interval_s;
        st
    }

    #[test]
    fn io_pattern_matches_only_known_errors() {
        assert!(is_io_error("kernel: I/O error, dev sda, sector 42"));
        assert!(is_io_error("kernel: Buffer I/O error on dev sda"));
        assert!(is_io_error("EXT4-fs error (device sda1): bad block"));
        assert!(!is_io_error("kernel: usb 1-1: new high-speed USB device"));
        assert!(!is_io_error("audit: type=1400 apparmor"));
    }

    #[test]
    fn journal_classify_baseline_and_new_only() {
        let text = "\
1000.500 Enigma kernel: I/O error, dev sda, sector 1
1001.000 Enigma kernel: unrelated warning
1100.250 Enigma kernel: Buffer I/O error on dev sda
1200.000 Enigma kernel: EXT4-fs error (device sda1)
";
        // baseline: nic nového, recent jen v okně 900 s (všechny 3 I/O)
        let b = classify_journal(text, 0, 1200, 900);
        assert_eq!(b.new_errors, 0);
        assert_eq!(b.recent_errors, 3);
        assert_eq!(b.max_ts, 1_200_000_000);
        let n = classify_journal(text, 1_100_250_000, 1200, 900);
        assert_eq!(n.new_errors, 1);
        assert_eq!(n.recent_errors, 1);
        // A later entry in the cursor's second is new, even outside the recent window.
        let old = classify_journal(text, 1_000_499_999, 5000, 900);
        assert_eq!(old.new_errors, 3);
        assert_eq!(io_args(1_000_499_999).last().unwrap(), "@1000.499999");
        assert_eq!(old.recent_errors, 0);
    }

    #[test]
    fn services_parser_reads_blocks() {
        let text = "\
Id=good.service
ActiveState=active
NRestarts=0

Id=bad.service
ActiveState=failed
NRestarts=7

Id=weird;rm -rf.service
ActiveState=failed
NRestarts=9
";
        let v = parse_services(text);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].id, "good.service");
        assert_eq!(v[1].id, "bad.service");
        assert_eq!(v[1].restarts, 7);
        assert_eq!(v[1].state, "failed");
        assert!(sanitize_unit("weird;rm -rf.service").is_none());
    }

    #[test]
    fn alerts_are_deduplicated_and_bounded() {
        let cfg = test_cfg();
        let mut st = empty_state(&cfg);
        let mut logs = Vec::new();
        let mut per = 0;
        emit_alert(
            &cfg,
            &mut st,
            1000,
            "crash:bad.service",
            "crash",
            "CRITICAL monitor: služba bad.service opakovaně padá (3 restartů, práh 3)".to_string(),
            Some(3),
            &mut per,
            &mut logs,
        );
        assert_eq!(st.alerts.len(), 1);
        assert!(!st.alerts[0].sent);
        assert_eq!(per, 1);
        // stejný klíč během cooldownu se potlačí
        let mut per2 = 0;
        emit_alert(
            &cfg,
            &mut st,
            1000 + cfg.monitor_alert_cooldown_s - 1,
            "crash:bad.service",
            "crash",
            "duplicate".to_string(),
            Some(4),
            &mut per2,
            &mut logs,
        );
        assert_eq!(per2, 0);
        assert_eq!(st.alerts.len(), 1);
        assert_eq!(st.suppressed, 1);
        // po cooldownu projde
        let mut per3 = 0;
        emit_alert(
            &cfg,
            &mut st,
            1000 + cfg.monitor_alert_cooldown_s,
            "crash:bad.service",
            "crash",
            "CRITICAL monitor: služba bad.service opakovaně padá (4 restartů, práh 3)".to_string(),
            Some(4),
            &mut per3,
            &mut logs,
        );
        assert_eq!(per3, 1);
        assert_eq!(st.alerts.len(), 2);
        assert_eq!(st.alerted_count.get("crash:bad.service"), Some(&4));
    }

    #[test]
    fn hourly_and_per_scan_caps_bound_alerts() {
        let mut cfg = test_cfg();
        cfg.monitor_max_alerts_per_scan = 2;
        cfg.monitor_max_alerts_per_hour = 3;
        cfg.monitor_alert_cooldown_s = 60;
        let mut st = empty_state(&cfg);
        let mut logs = Vec::new();
        let mut per = 0;
        for i in 0..5 {
            emit_alert(
                &cfg,
                &mut st,
                2000,
                &format!("crash:u{i}.service"),
                "crash",
                format!("CRITICAL monitor: služba u{i}.service opakovaně padá (3 restartů)"),
                Some(3),
                &mut per,
                &mut logs,
            );
        }
        assert_eq!(per, 2, "per-scan cap");
        assert_eq!(st.alerts.len(), 2);
        // další kolo po chvíli: hodinový strop dovolí jen jeden další
        let mut per2 = 0;
        emit_alert(
            &cfg,
            &mut st,
            2100,
            "crash:u9.service",
            "crash",
            "CRITICAL monitor: služba u9.service opakovaně padá (3 restartů)".to_string(),
            Some(3),
            &mut per2,
            &mut logs,
        );
        assert_eq!(per2, 1);
        let mut per3 = 0;
        emit_alert(
            &cfg,
            &mut st,
            2200,
            "crash:u10.service",
            "crash",
            "CRITICAL monitor: služba u10.service opakovaně padá (3 restartů)".to_string(),
            Some(3),
            &mut per3,
            &mut logs,
        );
        assert_eq!(per3, 0);
        assert_eq!(st.hour_alerts.len(), 3);
    }

    #[test]
    fn adaptive_interval_backs_off_and_resets() {
        let mut cfg = test_cfg();
        cfg.monitor_enabled = true;
        cfg.runtime_dir =
            PathBuf::from(format!("/tmp/so-monitor-test-adapt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cfg.runtime_dir);
        let mut st = empty_state(&cfg);
        // clamp hranice
        assert_eq!(min_interval(&cfg), 30);
        assert_eq!(max_interval(&cfg), 300);
        let mut clamped = cfg.clone();
        clamped.monitor_interval_s = 1;
        clamped.monitor_max_interval_s = 10;
        assert_eq!(min_interval(&clamped), 5);
        assert_eq!(max_interval(&clamped), 30);

        let clean_svc = "Id=good.service\nActiveState=active\nNRestarts=0\n";
        // čisté skeny: interval roste 30 -> 60 -> 120 -> 240 -> 300 (clamp)
        for expected in [60u64, 120, 240, 300, 300] {
            let logs =
                apply_scan_results(&cfg, &mut st, 1000, Ok(String::new()), Ok(clean_svc.into()));
            assert!(logs.is_empty());
            assert_eq!(st.interval_s, expected);
        }
        // nový pád služby = anomálie -> interval se vrátí na minimum a odešle alert
        let crash_svc = "Id=good.service\nActiveState=active\nNRestarts=0\n\nId=bad.service\nActiveState=failed\nNRestarts=5\n";
        let logs = apply_scan_results(&cfg, &mut st, 2000, Ok(String::new()), Ok(crash_svc.into()));
        assert_eq!(st.interval_s, 30);
        assert_eq!(st.alerts.len(), 1);
        assert!(logs.iter().any(|l| l.contains("bad.service")));
        // úklid stavu po anomálii: další čistý sken zůstane na minimu, pak roste
        let logs = apply_scan_results(&cfg, &mut st, 3000, Ok(String::new()), Ok(clean_svc.into()));
        assert!(logs.is_empty());
        assert_eq!(st.interval_s, 30);
        let logs = apply_scan_results(&cfg, &mut st, 4000, Ok(String::new()), Ok(clean_svc.into()));
        assert!(logs.is_empty());
        assert_eq!(st.interval_s, 60);
        let _ = fs::remove_dir_all(&cfg.runtime_dir);
    }

    #[test]
    fn services_scan_uses_show_verb_and_real_output_blocks() {
        let args = services_args();
        assert_eq!(args.first().map(String::as_str), Some("show"));
        assert!(args.iter().any(|a| a == "--type=service"));
        assert!(args.iter().any(|a| a == "--no-pager"));
        // reálný tvar výstupu `systemctl show --type=service -p Id,NRestarts,ActiveState --no-pager`
        let real_show = "\
Id=good.service
ActiveState=active
NRestarts=0

Id=flaky.service
ActiveState=failed
NRestarts=6
";
        let mut cfg = test_cfg();
        cfg.monitor_crash_threshold = 3;
        let mut st = empty_state(&cfg);
        assert!(scan_services(&cfg, &mut st, Ok(real_show.to_string())));
        assert!(st.svc_known);
        assert_eq!(st.failed_units, vec!["flaky.service".to_string()]);
        assert_eq!(st.repeated, vec![("flaky.service".to_string(), 6)]);
        // tabulkový výstup list-units (bez `show`) nemá Id= řádky -> parser nic nenajde
        let table = "UNIT LOAD ACTIVE SUB DESCRIPTION\nflaky.service loaded failed failed Flaky\n";
        assert!(parse_services(table).is_empty());
    }

    #[test]
    fn maybe_tick_ignores_gate_and_is_disabled_cleanly() {
        let mut cfg = test_cfg();
        cfg.monitor_enabled = false;
        let mut st = empty_state(&cfg);
        st.last_scan = None;
        assert!(maybe_tick(&cfg, &mut st, 10).is_empty());
        assert!(st.last_scan.is_none(), "vypnutý monitor nesmí skenovat");
        cfg.monitor_enabled = true;
        st.last_scan = Some(Instant::now());
        assert!(maybe_tick(&cfg, &mut st, 11).is_empty());
    }

    #[test]
    fn tick_with_show_output_alerts_crash_and_reports_monitor_json() {
        let mut cfg = test_cfg();
        cfg.runtime_dir =
            PathBuf::from(format!("/tmp/so-monitor-test-tick-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cfg.runtime_dir);
        let mut st = empty_state(&cfg);
        let show = "\
Id=good.service
ActiveState=active
NRestarts=0

Id=crashy.service
ActiveState=failed
NRestarts=4
";
        let logs = apply_scan_results(&cfg, &mut st, 500, Ok(String::new()), Ok(show.into()));
        assert!(st.svc_known);
        assert_eq!(st.failed_units, vec!["crashy.service".to_string()]);
        assert_eq!(st.repeated, vec![("crashy.service".to_string(), 4)]);
        assert_eq!(st.interval_s, 30);
        assert_eq!(st.alerts.len(), 1);
        assert_eq!(st.alerts[0].key, "crash:crashy.service");
        assert_eq!(st.alerts[0].kind, "crash");
        assert_eq!(st.alerts[0].severity, "critical");
        assert!(st.alerts[0].message.contains("crashy.service"));
        assert!(logs.iter().any(|l| l.contains("crashy.service")));
        // stejný stav podruhé už alert neopakuje (dedup přes alerted_count)
        let logs = apply_scan_results(&cfg, &mut st, 600, Ok(String::new()), Ok(show.into()));
        assert!(logs.is_empty());
        assert_eq!(st.alerts.len(), 1);
        let _ = fs::remove_dir_all(&cfg.runtime_dir);
    }

    #[test]
    fn state_roundtrip_is_bounded_and_sanitized() {
        let cfg = test_cfg();
        let mut st = empty_state(&cfg);
        st.io_last_ts = 42;
        st.hour_alerts = vec![10, 20];
        st.alert_ts.insert("crash:a.service".into(), 99);
        st.alerted_count.insert("crash:a.service".into(), 5);
        let txt = render_state(&st);
        assert!(txt.contains("io_last_ts=42"));
        assert!(txt.contains("issue.crash:a.service=99,5"));
        assert!(!txt.contains('\u{0}'));
        // špatný klíč se do stavu nezapíše
        st.alert_ts.insert("bad key\n".into(), 1);
        assert!(!render_state(&st).contains("bad key"));
    }

    #[test]
    fn status_json_has_monitor_fields_and_no_raw_logs() {
        let cfg = test_cfg();
        let mut st = empty_state(&cfg);
        st.io_known = true;
        st.io_recent = 2;
        st.io_new = 1;
        st.failed_units = vec!["bad.service".into()];
        st.repeated = vec![("bad.service".into(), 4)];
        st.alerts.push_front(AlertRecord {
            ts: 50,
            severity: "critical",
            kind: "io",
            key: "io:kmsg".into(),
            message: "CRITICAL monitor: 1 nových kernel I/O chyb".into(),
            sent: false,
        });
        let j = status_json(&cfg, &st);
        // Hodnota se v control.rs vkládá jako klíč "monitor": {...}; ověřujeme
        // její skutečný tvar a povinné klíče, ne jen existenci podřetězce.
        assert!(j.starts_with("{\"enabled\": true, \"interval_s\": 30, \"last_scan_ts\": 0"));
        assert!(j.ends_with("}"));
        assert!(j.contains("\"telegram_enabled\": false"));
        assert!(j.contains("\"kernel_io\""));
        assert!(j.contains("\"services\""));
        assert!(j.contains("\"recent_errors\": 2"));
        assert!(j.contains("\"failed\": [\"bad.service\"]"));
        assert!(j.contains("\"repeated\": [[\"bad.service\", 4]]"));
        assert!(j.contains("\"severity\": \"critical\""));
        assert!(!j.contains("sector"));
        assert!(!j.contains("mmcblk"));
    }

    #[test]
    fn monitor_telegram_opt_in_gates_network_and_status() {
        let mut cfg = test_cfg();
        cfg.telemetry_enabled = true;
        cfg.monitor_telegram_enabled = false;
        let mut st = empty_state(&cfg);
        let mut logs = Vec::new();
        let mut per = 0;
        emit_alert(
            &cfg,
            &mut st,
            1000,
            "crash:local.service",
            "crash",
            "CRITICAL monitor: služba local.service opakovaně padá (3 restartů)".to_string(),
            Some(3),
            &mut per,
            &mut logs,
        );
        assert!(!st.alerts[0].sent);
        assert!(logs[0].contains("[jen lokálně]"));
        assert!(status_json(&cfg, &st).contains("\"telegram_enabled\": false"));
        cfg.monitor_telegram_enabled = true;
        assert!(status_json(&cfg, &st).contains("\"telegram_enabled\": true"));
        cfg.telemetry_enabled = false;
        assert!(status_json(&cfg, &st).contains("\"telegram_enabled\": false"));
    }

    #[test]
    fn maybe_tick_is_nonblocking_single_flight_and_collects() {
        let cfg = test_cfg();
        let mut st = empty_state(&cfg);
        let (tx, rx) = mpsc::channel();
        st.inflight = Some(rx);
        st.last_scan = Some(Instant::now());
        let started = Instant::now();
        let logs = maybe_tick(&cfg, &mut st, 100);
        assert!(logs.is_empty());
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
        assert!(st.inflight.is_some(), "no duplicate scan while in flight");
        let mut done = empty_state(&cfg);
        done.last_scan = Some(Instant::now());
        done.interval_s = 123;
        done.io_last_ts = 77;
        tx.send(ScanOutcome {
            state: done,
            logs: vec!["monitor: hotovo".to_string()],
        })
        .unwrap();
        let logs = maybe_tick(&cfg, &mut st, 101);
        assert_eq!(logs, vec!["monitor: hotovo".to_string()]);
        assert!(st.inflight.is_none());
        assert_eq!(st.interval_s, 123);
        assert_eq!(st.io_last_ts, 77);
    }

    #[test]
    fn background_scan_job_runs_off_tick_and_collects_result() {
        let mut cfg = test_cfg();
        cfg.runtime_dir = PathBuf::from(format!("/tmp/so-monitor-test-bg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cfg.runtime_dir);
        let mut st = empty_state(&cfg);
        st.last_scan = Some(Instant::now());
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        spawn_scan_job(&cfg, &mut st, 200, move || {
            let _ = started_tx.send(());
            let _ = gate_rx.recv();
            (
                Ok(String::new()),
                Ok("Id=ok.service\nActiveState=active\nNRestarts=0\n".to_string()),
            )
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(scan_in_flight(&st));
        let started = Instant::now();
        let logs = maybe_tick(&cfg, &mut st, 201);
        assert!(logs.is_empty());
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
        assert!(scan_in_flight(&st), "tick nesmí spustit druhý sken");
        gate_tx.send(()).unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let mut collected = Vec::new();
        while scan_in_flight(&st) && Instant::now() < deadline {
            collected.extend(maybe_tick(&cfg, &mut st, 202));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!scan_in_flight(&st), "background job nedoběhl");
        assert!(st.svc_known);
        assert!(st.failed_units.is_empty());
        assert!(collected.is_empty());
        let _ = fs::remove_dir_all(&cfg.runtime_dir);
    }
}

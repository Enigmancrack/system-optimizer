//! Unix socket (ovládání) + zápis status.json pro CLI.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::daemon::{Daemon, Hold, RELOAD};
use crate::sysfs::{esc, f1, now_epoch, sysctl_apply, sysctl_check, valid_profile};
use crate::VERSION;

impl Daemon {
    /// Obslouží všechny čekající connectiony (nonblocking listener).
    pub(crate) fn drain_socket(&mut self) {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => self.handle_conn(stream),
                Err(ref e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    /// Jedna textová linka příkazu → jedna linka odpovědi ("OK …"/"ERR …").
    fn handle_conn(&mut self, mut s: UnixStream) {
        let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
        let mut buf = [0u8; 4096];
        let n = s.read(&mut buf).unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]);
        let mut parts = text.trim().split_whitespace();
        let cmd = parts.next().unwrap_or("");
        let mut changed = false;

        let reply: String = match cmd {
            "ping" => "OK pong".to_string(),
            "profile" => match parts.next() {
                Some("auto") => {
                    self.manual = None;
                    changed = true;
                    "OK profil → auto (automatika)".to_string()
                }
                Some(p) if valid_profile(p) => {
                    self.manual = Some(p.to_string());
                    changed = true;
                    format!("OK profil → {p} (sticky; 'so profile auto' zruší)")
                }
                _ => "ERR použití: profile eco|normal|performance|auto".to_string(),
            },
            "hold" => {
                let p = parts.next().unwrap_or("");
                let id = parts.next().unwrap_or("");
                let ttl = parts.next().and_then(|x| x.parse::<u64>().ok());
                if valid_profile(p) && !id.is_empty() {
                    self.holds.insert(
                        id.to_string(),
                        Hold {
                            profile: p.to_string(),
                            kind: "socket",
                            since: now_epoch(),
                            ttl,
                        },
                    );
                    changed = true;
                    let ttl_s = ttl.map(|t| format!(" ({t}s)")).unwrap_or_default();
                    format!("OK hold {id} → {p}{ttl_s}")
                } else {
                    "ERR použití: hold eco|normal|performance <id> [ttl_s]".to_string()
                }
            }
            "release" => {
                let id = parts.next().unwrap_or("");
                if id == "manual" {
                    self.manual = None;
                    changed = true;
                    "OK ruční profil zrušen".to_string()
                } else if id == "auto" && self.holds.contains_key("auto") {
                    self.release_auto("ručně zrušeno");
                    self.cooldown_until = None;
                    self.auto_state = "idle";
                    changed = true;
                    "OK hold auto zrušen".to_string()
                } else if self.holds.remove(id).is_some() {
                    changed = true;
                    format!("OK hold {id} zrušen")
                } else {
                    "ERR hold nenalezen".to_string()
                }
            }
            "reload" => {
                RELOAD.store(true, std::sync::atomic::Ordering::SeqCst);
                "OK reload".to_string()
            }
            "mcp-on" => {
                self.cfg.mcp_enabled = true;
                self.mcp_state.last_run_ts = 0;
                self.log("MCP wing: zapnuto");
                "OK mcp-on".to_string()
            }
            "mcp-off" => {
                self.cfg.mcp_enabled = false;
                self.log("MCP wing: vypnuto");
                "OK mcp-off".to_string()
            }
            "mcp-now" => {
                let now = now_epoch();
                let (killed, freed, _detail) =
                    crate::mcp::enforce(&self.cfg, &mut self.mcp_state, now);
                if killed > 0 {
                    self.log(&format!(
                        "MCP wing: ručně ukončeno {killed} procesů (~{freed} MB)"
                    ));
                } else {
                    self.log("MCP wing: nic k ukončení (žádní osiřelí)");
                }
                format!("OK mcp killed={killed} freed_mb={freed}")
            }
            "lsp-on" => {
                self.cfg.lsp_enabled = true;
                self.lsp_state.last_run_ts = 0;
                self.lsp_announced = false;
                self.log("LSP wing: zapnuto");
                "OK lsp-on".to_string()
            }
            "lsp-off" => {
                self.cfg.lsp_enabled = false;
                self.log("LSP wing: vypnuto");
                "OK lsp-off".to_string()
            }
            "lsp-now" => {
                let now = now_epoch();
                let (killed, freed, _detail) =
                    crate::lsp::enforce(&self.cfg, &mut self.lsp_state, now);
                self.lsp_state.last_run_ts = now;
                if killed > 0 {
                    self.log(&format!(
                        "LSP wing: ručně ukončeno {killed} serverů (~{freed} MB)"
                    ));
                } else {
                    self.log("LSP wing: nic k ukončení (žádní osiřelí)");
                }
                format!("OK lsp killed={killed} freed_mb={freed}")
            }
            "obsidian-on" => {
                self.cfg.obsidian_enabled = true;
                self.obsidian_state.last_run_ts = 0;
                self.obsidian_announced = false;
                self.log("Obsidian wing: zapnuto");
                "OK obsidian-on".to_string()
            }
            "obsidian-off" => {
                self.cfg.obsidian_enabled = false;
                let n = crate::obsidian::restore_all(&mut self.obsidian_state);
                self.log(&format!(
                    "Obsidian wing: vypnuto, priorita vrácena {n} procesům"
                ));
                format!("OK obsidian-off restored={n}")
            }
            "obsidian-restore" => {
                let n = crate::obsidian::restore_all(&mut self.obsidian_state);
                self.log(&format!("Obsidian wing: vrácena priorita {n} procesům"));
                format!("OK obsidian-restore restored={n}")
            }
            "obsidian-now" => {
                let now = now_epoch();
                let fg = crate::obsidian::foreground_pid();
                let n = crate::obsidian::enforce(&self.cfg, &mut self.obsidian_state, now, fg);
                self.obsidian_state.last_run_ts = now;
                self.log(&format!(
                    "Obsidian wing: ručně, {} změn ({})",
                    n, self.obsidian_state.last_action
                ));
                format!("OK obsidian changed={n}")
            }
            "ram-now" => {
                let (ok, detail, freed) = crate::ram::force(&self.cfg);
                let now = now_epoch();
                let planet = crate::ram::Plan {
                    level: 3,
                    reason: "ruční uvolnění".to_string(),
                };
                crate::ram::record(&mut self.ram_state, now, &planet, &detail, freed);
                if ok {
                    self.log(&format!(
                        "RAM optimizer: ručně → {detail} (uvolněno ~{freed} MB)"
                    ));
                    format!("OK RAM: {detail}, uvolněno ~{freed} MB")
                } else {
                    format!("ERR RAM: {detail}")
                }
            }
            "auto-on" | "auto-off" => {
                let on = cmd == "auto-on";
                self.cfg.auto_enabled = on;
                if on {
                    self.cooldown_until = None;
                    self.auto_state = "idle";
                } else {
                    self.release_auto("vypnuto");
                    self.cooldown_until = None;
                    self.auto_state = "off";
                }
                self.log(if on {
                    "auto-boost: zapnut"
                } else {
                    "auto-boost: vypnut"
                });
                changed = true;
                format!(
                    "OK auto-boost {} (do reloadu; v configu [auto] enabled)",
                    if on { "zapnut" } else { "vypnut" }
                )
            }
            "ram-on" => {
                self.ram_state.enabled = true;
                self.log("RAM optimizer: zapnut");
                "OK RAM optimizer zapnut".to_string()
            }
            "ram-off" => {
                self.ram_state.enabled = false;
                self.log("RAM optimizer: vypnut");
                "OK RAM optimizer vypnut".to_string()
            }
            "tune-apply" => {
                let n = sysctl_apply(&self.cfg);
                self.last_base_apply = Instant::now();
                self.base_drift = sysctl_check(&self.cfg);
                self.log(&format!("baseline: ručně obnoveno {n} hodnot"));
                if self.base_drift.is_empty() {
                    format!("OK baseline: {n} hodnot zapsáno, drift žádný")
                } else {
                    format!(
                        "OK baseline: {n} hodnot zapsáno, drift: {}",
                        self.base_drift.join(", ")
                    )
                }
            }
            _ => {
                "ERR neznámý příkaz (ping|profile|hold|release|reload|tune-apply|auto-on|auto-off)"
                    .to_string()
            }
        };

        if changed {
            self.compute_effective(true);
        }
        self.write_status();
        let _ = s.write_all(reply.as_bytes());
        let _ = s.write_all(b"\n");
    }

    /// Atomický zápis status.json (tmp + rename, 0644).
    pub(crate) fn write_status(&self) {
        let json = self.status_json();
        let tmp = self.status_path.with_extension("tmp");
        if fs::write(&tmp, json.as_bytes()).is_ok() {
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
            let _ = fs::rename(&tmp, &self.status_path);
        }
    }

    fn status_json(&self) -> String {
        let m = &self.metrics;
        let now = now_epoch();
        let mut o = String::with_capacity(4096);
        o.push_str("{\n");
        o.push_str(&format!("\"version\": \"{VERSION}\",\n"));
        o.push_str(&format!("\"ts\": {now},\n"));
        o.push_str(&format!(
            "\"uptime_s\": {},\n",
            now.saturating_sub(self.launched)
        ));
        o.push_str(&format!(
            "\"profile\": {{\"effective\": \"{}\", \"reason\": \"{}\", \"manual\": {}, \"default\": \"{}\"}},\n",
            esc(&self.effective),
            esc(&self.reason),
            match &self.manual {
                Some(x) => format!("\"{}\"", esc(x)),
                None => "null".to_string(),
            },
            esc(&self.cfg.default_profile)
        ));
        o.push_str(&format!(
            "\"auto\": {{\"enabled\": {}, \"active\": {}, \"state\": \"{}\", \"progress\": {}, \"profile\": \"{}\", \"enter_pct\": {}, \"enter_core_pct\": {}, \"enter_s\": {}, \"exit_pct\": {}, \"exit_core_pct\": {}, \"exit_s\": {}, \"min_hold_s\": {}, \"cooldown_s\": {}, \"ema_cpu\": {}, \"ema_core\": {}, \"ema_thread\": {}, \"base_cpu\": {}, \"base_core\": {}, \"target_pid\": {}, \"target\": \"{}\", \"since\": {}, \"active_for_s\": {}}},\n",
            self.cfg.auto_enabled,
            self.auto_active && self.holds.contains_key("auto"),
            self.auto_state,
            self.auto_progress,
            esc(&self.cfg.auto_profile),
            f1(self.cfg.auto_enter_pct),
            f1(self.cfg.auto_enter_core_pct),
            self.cfg.auto_enter_s,
            f1(self.cfg.auto_exit_pct),
            f1(self.cfg.auto_exit_core_pct),
            self.cfg.auto_exit_s,
            self.cfg.auto_min_hold_s,
            self.cfg.auto_cooldown_s,
            f1(self.ema_cpu),
            f1(self.ema_core),
            f1(self.ema_thread),
            f1(self.base_cpu),
            f1(self.base_core),
            self.auto_pid,
            esc(&self.auto_name),
            if self.auto_since > 0 {
                self.auto_since.to_string()
            } else {
                "null".to_string()
            },
            if self.auto_since > 0 {
                now.saturating_sub(self.auto_since).to_string()
            } else {
                "0".to_string()
            }
        ));
        o.push_str(&format!(
            "\"cpu\": {{\"pct\": {}, \"max_core_pct\": {}, \"busy_cores\": {}, \"freq_mhz\": {}, \"avg_mhz\": {}, \"hw_max_mhz\": {}, \"hw_min_mhz\": {}, \"limit_mhz\": {}, \"governor\": \"{}\", \"epp\": \"{}\", \"temp_c\": {}, \"temp_known\": {}, \"pkg_w\": {}, \"pkg_known\": {}, \"no_turbo\": \"{}\", \"max_perf_pct\": \"{}\"}},\n",
            f1(m.cpu_pct),
            f1(m.max_core_pct),
            m.busy_cores,
            m.freq_mhz,
            m.avg_mhz,
            m.freq_hw_max_mhz,
            m.freq_hw_min_mhz,
            m.freq_limit_mhz,
            esc(&m.gov),
            esc(&m.epp),
            f1(m.temp_c),
            m.temp_known,
            f1(m.pkg_w),
            m.pkg_known,
            esc(&m.no_turbo),
            esc(&m.max_pct)
        ));
        o.push_str(&format!(
            "\"gpu\": {},\n",
            crate::gpu::status_json(&crate::gpu::detect_cached())
        ));
        o.push_str(&format!(
            "\"mem\": {{\"total_mb\": {}, \"avail_mb\": {}, \"used_pct\": {}}},\n",
            m.mem_total_mb,
            m.mem_avail_mb,
            f1(pct(
                m.mem_total_mb.saturating_sub(m.mem_avail_mb),
                m.mem_total_mb
            ))
        ));
        o.push_str(&format!(
            "\"swap\": {{\"total_mb\": {}, \"used_mb\": {}, \"used_pct\": {}}},\n",
            m.swap_total_mb,
            m.swap_used_mb,
            f1(pct(m.swap_used_mb, m.swap_total_mb))
        ));
        o.push_str(&format!(
            "\"psi\": {{\"cpu\": {}, \"mem\": {}, \"io\": {}}},\n",
            f1(m.psi_cpu),
            f1(m.psi_mem),
            f1(m.psi_io)
        ));
        o.push_str(&format!(
            "\"io\": {{\"disk_rd_kbs\": {}, \"disk_wr_kbs\": {}, \"net_rx_kbs\": {}, \"net_tx_kbs\": {}}},\n",
            f1(m.disk_rd_kbs),
            f1(m.disk_wr_kbs),
            f1(m.net_rx_kbs),
            f1(m.net_tx_kbs)
        ));
        o.push_str(&format!(
            "\"load\": [{}, {}, {}],\n",
            f1(m.load[0]),
            f1(m.load[1]),
            f1(m.load[2])
        ));
        o.push_str(&format!(
            "\"thermal\": {{\"guard\": {}, \"limit_c\": {}, \"recover_c\": {}, \"smooth_c\": {}, \"source\": \"{}\", \"throttle_events\": {}}},\n",
            self.thermal,
            f1(self.cfg.temp_limit_c),
            f1(self.cfg.temp_recover_c),
            f1(self.temp_smooth),
            self.cfg.thermal_source,
            self.throttle_events
        ));
        let drift: Vec<String> = self
            .base_drift
            .iter()
            .map(|d| format!("\"{}\"", esc(d)))
            .collect();
        o.push_str(&format!(
            "\"baseline\": {{\"enabled\": {}, \"applied\": {}, \"drift\": [{}]}},\n",
            self.cfg.baseline_apply,
            self.cfg.sysctl.len(),
            drift.join(", ")
        ));
        let holds: Vec<String> = self
            .holds
            .iter()
            .map(|(id, h)| {
                format!(
                    "{{\"id\": \"{}\", \"profile\": \"{}\", \"kind\": \"{}\", \"since\": {}, \"ttl\": {}}}",
                    esc(id),
                    esc(&h.profile),
                    h.kind,
                    h.since,
                    h.ttl.map(|t| t.to_string()).unwrap_or_else(|| "null".to_string())
                )
            })
            .collect();
        o.push_str(&format!("\"holds\": [{}],\n", holds.join(", ")));
        let tm: Vec<String> = m
            .top_mem
            .iter()
            .map(|(n, kb)| format!("[\"{}\", {}]", esc(n), kb))
            .collect();
        let tc: Vec<String> = m
            .top_cpu
            .iter()
            .map(|(n, p)| format!("[\"{}\", {}]", esc(n), f1(*p)))
            .collect();
        o.push_str(&format!("\"top_mem\": [{}],\n", tm.join(", ")));
        o.push_str(&format!("\"top_cpu\": [{}],\n", tc.join(", ")));
        let ts: Vec<String> = m
            .top_swap
            .iter()
            .map(|(n, kb)| format!("[\"{}\", {}]", esc(n), kb))
            .collect();
        o.push_str(&format!("\"top_swap\": [{}],\n", ts.join(", ")));
        o.push_str(&format!(
            "\"ram\": {},\n",
            crate::ram::status_json(&self.cfg, &self.ram_state, &self.effective)
        ));
        o.push_str(&format!(
            "\"mcp\": {},\n",
            crate::mcp::status_json(&self.cfg, &self.mcp_state, &self.effective)
        ));
        o.push_str(&format!(
            "\"lsp\": {},\n",
            crate::lsp::status_json(&self.cfg, &self.lsp_state, &self.effective)
        ));
        o.push_str(&format!(
            "\"obsidian\": {},\n",
            crate::obsidian::status_json(&self.cfg, &self.obsidian_state)
        ));
        o.push_str(&format!(
            "\"monitor\": {},\n",
            crate::monitor::status_json(&self.cfg, &self.monitor_state)
        ));
        let acts: Vec<String> = self
            .actions
            .iter()
            .map(|(t, msg)| format!("{{\"ts\": {t}, \"msg\": \"{}\"}}", esc(msg)))
            .collect();
        o.push_str(&format!("\"actions\": [{}]\n", acts.join(", ")));
        o.push_str("}\n");
        o
    }
}

fn pct(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 * 100.0 / total as f64
    }
}

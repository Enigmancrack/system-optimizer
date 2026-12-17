//! system-optimizerd — System-Optimizer v4 (24/7 démon, Rust std-only)
//!
//!  • Profily eco / normal / performance (governor, EPP, no_turbo, max_perf_pct, GPU)
//!  • Leases: procesní watchery (steam, mc, …) + ruční holdy přes unix socket
//!  • Teplotní pojistka (coretemp) — nad limit shodí performance
//!  • Monitoring CPU/MEM/SWAP/PSI/teploty/GPU/IO/top → /run/system-optimizer/status.json
//!  • Baseline sysctl tuning + watchdog obnova při driftu
//!  • Snapshot/restore: při stopu vrátí původní hodnoty
//!
//! Ovládání: unix socket /run/system-optimizer/control.sock (0660 root:<skupina>)
//! CLI: /usr/local/bin/system-optimizer (alias `so`)

// The sysfs/sampler code is the v4 Linux implementation, kept as-is for this
// release so behaviour does not change while the portable split lands.
// These lints are style-only and tracked for the next refactor.
#![allow(
    clippy::manual_div_ceil,
    clippy::single_match,
    clippy::if_same_then_else,
    clippy::comparison_chain,
    clippy::needless_range_loop,
    clippy::trim_split_whitespace,
    clippy::unnecessary_sort_by
)]
mod config;
mod control;
mod daemon;
mod detect;
mod gpu;
mod i18n;
mod lsp;
mod mcp;
mod monitor;
mod obsidian;
mod ram;
mod sampler;
mod sysfs;
mod system;
mod telemetry;

use std::env;
use std::path::PathBuf;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("system-optimizer {}", VERSION);
        return;
    }
    if args.iter().any(|a| a == "detect") {
        let profile = detect::detect();
        if args.iter().any(|a| a == "--json") {
            println!("{}", profile.to_json());
        } else {
            let lang = i18n::Lang::from_env_or_args(&args);
            print!("{}", profile.to_text_lang(lang));
        }
        return;
    }
    let cfg_path = PathBuf::from(
        env::var("SO_CONFIG").unwrap_or_else(|_| "/etc/system-optimizer/config.conf".to_string()),
    );
    let runtime = PathBuf::from(
        env::var("SO_RUNTIME").unwrap_or_else(|_| "/run/system-optimizer".to_string()),
    );
    let cfg = config::Config::load(&cfg_path, runtime);

    if let Some(pos) = args.iter().position(|a| a == "telemetry") {
        telemetry::cli(&cfg, &args[pos + 1..]);
        return;
    }

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("system-optimizerd {VERSION}");
        return;
    }
    if args.iter().any(|a| a == "--check") {
        println!(
            "config OK: {} watch pravidel, {} baseline sysctl, interval {} ms, dry_run={}",
            cfg.watch.len(),
            cfg.sysctl.len(),
            cfg.interval_ms,
            cfg.dry_run
        );
        return;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        let lang = i18n::Lang::from_env_or_args(&args);
        println!("{}", i18n::text(lang, i18n::Msg::Usage));
        println!("  {}", i18n::text(lang, i18n::Msg::DetectHelp));
        println!("  {}", i18n::text(lang, i18n::Msg::JsonHelp));
        println!("  {}", i18n::text(lang, i18n::Msg::LangHelp));
        return;
    }

    daemon::install_signals();
    let mut d = match daemon::Daemon::new(cfg, cfg_path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[so] nelze spustit démona: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = d.run() {
        eprintln!("[so] chyba démona: {e}");
        std::process::exit(1);
    }
}

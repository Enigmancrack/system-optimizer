#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
STATUS_FILE="$TMP/status.json"

cat >"$STATUS_FILE" <<'JSON'
{
  "version": "test",
  "uptime_s": 7380,
  "profile": {"effective": "performance", "reason": "drží: steam", "manual": null, "default": "normal"},
  "auto": {
    "enabled": true, "active": true, "state": "active", "progress": 0, "profile": "boost",
    "ema_cpu": 72, "ema_thread": 94, "base_cpu": 5, "base_core": 8, "target": "game",
    "since": 1700000000, "min_hold_s": 15, "cooldown_s": 10,
    "enter_pct": 70, "enter_core_pct": 90, "enter_s": 3,
    "exit_pct": 40, "exit_core_pct": 50, "exit_s": 20
  },
  "cpu": {
    "pct": 68, "max_core_pct": 92, "busy_cores": 4, "freq_mhz": 2400,
    "avg_mhz": 2100, "hw_max_mhz": 4200, "hw_min_mhz": 400, "limit_mhz": 4200,
    "pkg_w": 35, "pkg_known": true, "no_turbo": "0", "max_perf_pct": "100",
    "governor": "powersave", "epp": "balance_performance", "temp_c": 72, "temp_known": true
  },
  "gpu": {"cur_mhz": 900, "cards": [], "nvidia": {"present": false}},
  "mem": {"used_pct": 62, "total_mb": 8192, "avail_mb": 3100},
  "swap": {"used_pct": 10, "used_mb": 200, "total_mb": 2048},
  "psi": {"cpu": 0.1, "mem": 0.2, "io": 0.0},
  "io": {"disk_rd_kbs": 12, "disk_wr_kbs": 34, "net_rx_kbs": 56, "net_tx_kbs": 78},
  "load": [2.1, 1.8, 1.2],
  "thermal": {"guard": false, "limit_c": 85, "source": "throttle", "throttle_events": 0},
  "baseline": {"enabled": true, "applied": 12, "drift": []},
  "holds": [{"id": "steam", "profile": "performance", "kind": "watch"}],
  "top_mem": [["browser", 1048576]],
  "top_cpu": [["game", 83.2]],
  "top_swap": [],
  "actions": [{"ts": 1700000000, "msg": "profil přepnut"}],
  "ram": {"enabled": true, "paused": false, "avail_mb": 3100, "avail_pct": 38, "reclaimable_mb": 400, "runs": 2, "last_freed_mb": 50, "min_avail_pct": 8, "psi_limit": 3, "level": 1, "hits": 1, "latched": false, "freed_total_mb": 50, "release_pct": 14, "reclaim_budget_mb": 512},
  "mcp": {"enabled": true, "policy": "orphans", "processes": 1, "groups": 1, "orphans": 0, "rss_mb": 80, "runs": 0, "killed_total": 0, "freed_mb_total": 0, "last_reason": "", "interval_s": 120},
  "lsp": {"enabled": true, "policy": "orphans", "processes": 2, "groups": 1, "orphans": 0, "rss_mb": 240, "runs": 0, "killed_total": 0, "freed_mb_total": 0, "last_reason": "", "interval_s": 60, "projects": []},
  "obsidian": {"enabled": true, "detected": true, "processes": 1, "rss_mb": 300, "background": true, "nice": 10, "adjusted": 1, "runs": 2, "last_action": "priorita snizena", "target_nice": 10}
}
JSON

out=$(SO_STATUS_FILE="$STATUS_FILE" NO_COLOR=1 "$ROOT/bin/system-optimizer" status)
for expected in \
    "SYSTEM OPTIMIZER" "VÝKON" "VÝKON" "AUTOMATIKA" "SLUŽBY" \
    "NEJVĚTŠÍ ZÁTĚŽ" "POSLEDNÍ AKCE" "CPU" "MCP" "LSP" "OBS"
do
    grep -Fq "$expected" <<<"$out" || {
        printf 'missing dashboard content: %s\n' "$expected" >&2
        exit 1
    }
done
if grep -q $'\033' <<<"$out"; then
    echo "non-TTY dashboard unexpectedly contains ANSI color codes" >&2
    exit 1
fi
tty_out=$(env TERM=xterm SO_STATUS_FILE="$STATUS_FILE" \
    script -qec "stty cols 80; exec $ROOT/bin/system-optimizer status" /dev/null)
python3 - "$tty_out" <<'PY'
import re, sys
raw = sys.argv[1]
output = re.sub(r"\x1b\[[0-9;]*m", "", raw).replace("\r", "")
width = max(map(len, output.splitlines()), default=0)
if width > 80:
    raise SystemExit(f"dashboard exceeds 80-column terminal: {width}")
if "\x1b[" not in raw:
    raise SystemExit("interactive dashboard did not enable terminal colors")
PY

help=$("$ROOT/bin/system-optimizer" help)
grep -Fq 'VÝKON' <<<"$help"
grep -Fq 'PŘEHLED A ÚDRŽBA' <<<"$help"
grep -Fq 'SYSTÉM' <<<"$help"
for entry in \
    'auto|AUTOMATICKÝ VÝKON' 'ram|SPRÁVA PAMĚTI' 'mcp|MCP SERVERS' \
    'lsp|JAZYKOVÉ SERVERY' 'obsidian|OBSIDIAN' 'top|PROCESY A ZÁTĚŽ' \
    'why|PROČ TENTO PROFIL?' 'tune|SYSCTL LADĚNÍ' 'log|POSLEDNÍ AKCE'
do
    IFS='|' read -r command title <<<"$entry"
    panel_out=$(SO_STATUS_FILE="$STATUS_FILE" NO_COLOR=1 "$ROOT/bin/system-optimizer" "$command")
    grep -Fq "$title" <<<"$panel_out" || {
        printf 'missing panel title for command %s: %s\n' "$command" "$title" >&2
        exit 1
    }
done

menu_out=$(printf 'q' | env TERM=xterm NO_COLOR=1 SO_STATUS_FILE="$STATUS_FILE" \
    script -qec "$ROOT/bin/system-optimizer menu" /dev/null)
if ! grep -Fq 'PROFIL' <<<"$menu_out"; then
    echo "interactive menu did not render its controls" >&2
    exit 1
fi

if SO_STATUS_FILE="$TMP/missing.json" "$ROOT/bin/system-optimizer" status >/dev/null 2>"$TMP/error"; then
    echo "CLI unexpectedly reported an offline daemon as online" >&2
    exit 1
fi
grep -Fq 'démon neběží' "$TMP/error"

# Telemetrie vypnutá a bez token souboru = stav bez sítě, exit 0, žádné soubory.
TG_DIR="$TMP/telemetry"
mkdir -p "$TG_DIR"
cat >"$TG_DIR/config.conf" <<EOF
[telemetry]
# komentář musí přežít on/off
enabled = 0                 # vypnuto = jen lokální stav
interval_s = 300
token_file = $TG_DIR/missing.env
queue_dir = $TG_DIR/state
EOF
cp "$TG_DIR/config.conf" "$TG_DIR/before.conf"
export SO_CONFIG="$TG_DIR/config.conf"
unset SO_DAEMON || true
if [ -x "$ROOT/target/release/system-optimizerd" ]; then
    SO_DAEMON="$ROOT/target/release/system-optimizerd"
fi
export SO_DAEMON="${SO_DAEMON:-}"

tg_out=$(NO_COLOR=1 "$ROOT/bin/system-optimizer" telemetry) && tg_rc=0 || tg_rc=$?
if [ "$tg_rc" -ne 0 ]; then
    printf 'telemetry status with telemetry off exited %s\n%s\n' "$tg_rc" "$tg_out" >&2
    exit 1
fi
grep -Fq 'telemetrie: vypnuta' <<<"$tg_out" || {
    printf 'telemetry status did not report "vypnuta":\n%s\n' "$tg_out" >&2
    exit 1
}
if grep -Eq '[0-9]{6,}:[A-Za-z0-9_-]{20,}' <<<"$tg_out"; then
    echo "telemetry status leaked something shaped like a bot token" >&2
    exit 1
fi
if find "$TG_DIR/state" -type f \( -name '*.json' -o -name '*.jsonl' -o -name 'state' \) 2>/dev/null | grep -q .; then
    find "$TG_DIR/state" -type f >&2
    echo "telemetry off wrote spool files" >&2
    exit 1
fi

# on/off smí přepsat jediný řádek a nesmí ztratit komentáře.
"$ROOT/bin/system-optimizer" telemetry on >/dev/null
on_diff=$(diff -u "$TG_DIR/before.conf" "$TG_DIR/config.conf" || true)
[ "$(grep -c '^[+-][^+-]' <<<"$on_diff")" -eq 2 ] || {
    printf 'telemetry on changed more than the enabled line:\n%s\n' "$on_diff" >&2
    exit 1
}
grep -Fq -- '-enabled = 0                 # vypnuto = jen lokální stav' <<<"$on_diff"
grep -Fq -- '+enabled = 1                 # vypnuto = jen lokální stav' <<<"$on_diff"
grep -Fq '# komentář musí přežít on/off' "$TG_DIR/config.conf"
grep -Fq 'telemetrie: zapnuta' <<<"$(NO_COLOR=1 "$ROOT/bin/system-optimizer" telemetry)"
"$ROOT/bin/system-optimizer" telemetry off >/dev/null
diff -q "$TG_DIR/before.conf" "$TG_DIR/config.conf" >/dev/null || {
    echo "telemetry on/off did not round-trip the config byte for byte" >&2
    exit 1
}
unset SO_CONFIG SO_DAEMON

echo "CLI dashboard, help, no-color output, and interactive menu passed"
echo "telemetry off, on/off config rewrite, and token-free status passed"

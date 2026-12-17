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
  "mem": {"used_pct": 62.0, "total_mb": 8192, "avail_mb": 3100},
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

# ── Read-only diagnostika: security, health, alerts, doctor ──────────
grep -Fq 'DIAGNOSTIKA' <<<"$help"
for cmd in security health alerts doctor; do
    grep -Fq "so $cmd" <<<"$help" || {
        printf 'help missing diagnostics command: %s\n' "$cmd" >&2
        exit 1
    }
done

MINBIN="$TMP/minbin"
FAKEBIN="$TMP/fakebin"
EMPTYBIN="$TMP/emptybin"
mkdir -p "$MINBIN" "$FAKEBIN" "$EMPTYBIN"
for tool in bash env awk sed grep sort uniq timeout python3 tail; do
    ln -s "$(command -v "$tool")" "$MINBIN/$tool"
done
cat >"$FAKEBIN/ufw" <<'EOF'
#!/bin/bash
case "${FAKE_UFW:-inactive}" in
    active) echo "Status: active" ;;
    inactive) echo "Status: inactive" ;;
    perm) echo "ERROR: You need to be root to run this script" >&2; exit 1 ;;
    *) exit 1 ;;
esac
EOF
cat >"$FAKEBIN/aa-status" <<'EOF'
#!/bin/bash
case "${FAKE_AA:-active}" in
    active)
        echo "apparmor module is loaded."
        echo "12 profiles are loaded."
        echo "10 profiles are in enforce mode."
        echo "2 profiles are in complain mode."
        ;;
    perm)
        echo "You do not have enough privilege to read the profile set." >&2
        echo "apparmor module is loaded."
        exit 1
        ;;
    disabled)
        echo "apparmor module is not loaded."
        exit 1
        ;;
    *) exit 1 ;;
esac
EOF
cat >"$FAKEBIN/apt-get" <<'EOF'
#!/bin/bash
case "${FAKE_APT:-none}" in
    none) echo "0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded." ;;
    updates)
        echo "Inst foo [1.0] (1.1 Debian-Security:12/stable-security [amd64])"
        echo "Inst bar [1.0] (1.1 Debian:12 [amd64])"
        echo "2 upgraded, 0 newly installed, 0 to remove and 0 not upgraded."
        ;;
    kali)
        echo "Inst foo [1.0] (1.1 Kali:2024.1 [amd64])"
        echo "Inst bar [1.0] (1.1 Kali:2024.1 [amd64])"
        echo "2 upgraded, 0 newly installed, 0 to remove and 0 not upgraded."
        ;;
    perm)
        echo "E: Could not open lock file /var/lib/dpkg/lock - open (13: Permission denied)" >&2
        exit 1
        ;;
    *) exit 1 ;;
esac
EOF
cat >"$FAKEBIN/df" <<'EOF'
#!/bin/bash
if [ "${FAKE_DF:-20}" = "fail" ]; then
    echo "df: error" >&2
    exit 1
fi
printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 1000000 500000 500000 %s%% /\n' "${FAKE_DF:-20}"
EOF
cat >"$FAKEBIN/systemctl" <<'EOF'
#!/bin/bash
mode="${FAKE_SYSTEMCTL:-ok}"
case "$1" in
    --failed)
        if [ "$mode" = "down" ]; then
            echo "System has not been booted with systemd as init system (PID 1). Can't operate." >&2
            exit 1
        fi
        if [ -n "${FAKE_FAILED_UNITS:-}" ]; then
            printf '%s\n' "$FAKE_FAILED_UNITS"
        fi
        ;;
    show)
        if [ "$mode" = "down" ]; then exit 1; fi
        unit="${@: -1}"
        if [ "$unit" = "${FAKE_RESTART_UNIT:-}" ]; then
            printf '%s\n' "${FAKE_RESTARTS:-0}"
        else
            echo 0
        fi
        ;;
    *) exit 1 ;;
esac
EOF
cat >"$FAKEBIN/journalctl" <<'EOF'
#!/bin/bash
if [ "${FAKE_JOURNAL_REQUIRE_N:-0}" = "1" ]; then
    has_n=0
    for a in "$@"; do
        case "$a" in
            -n|--lines|--lines=*) has_n=1 ;;
        esac
    done
    if [ "$has_n" != "1" ]; then
        echo "journalctl: missing output bound (-n)" >&2
        exit 99
    fi
fi
kern=0
for a in "$@"; do [ "$a" = "-k" ] && kern=1; done
if [ "$kern" = "1" ]; then
    case "${FAKE_JOURNAL_IO:-none}" in
        errors)
            echo "ata1.00: failed command: READ FPDMA QUEUED"
            echo "blk_update_request: I/O error, dev sda, sector 123"
            ;;
        errors_dup)
            echo "blk_update_request: I/O error, dev sda, sector 123"
            echo "blk_update_request: I/O error, dev sda, sector 123"
            ;;
        none) echo "Linux version test" ;;
        usb_reset)
            echo "usb 1-1: reset high-speed USB device number 2 using xhci_hcd"
            echo "usb 2-1: reset SuperSpeed USB device number 3 using xhci_hcd"
            ;;
        hint_in_log)
            echo "Linux version test"
            echo "1700 host app[1]: not seeing messages from other users and the system"
            ;;
        perm)
            echo "Hint: You are currently not seeing messages from other users and the system." >&2
            exit 0
            ;;
        fail) echo "journalctl: permission denied" >&2; exit 1 ;;
        *) exit 1 ;;
    esac
else
    case "${FAKE_JOURNAL_CRASH:-none}" in
        repeated)
            echo "1700000000 host systemd[1]: foo.service: Main process exited, code=exited, status=1/FAILURE"
            echo "1700000001 host systemd[1]: foo.service: Failed with result 'exit-code'."
            echo "1700000005 host systemd[1]: foo.service: Main process exited, code=exited, status=1/FAILURE"
            echo "1700000006 host systemd[1]: foo.service: Failed with result 'exit-code'."
            echo "1700000009 host systemd[1]: bar.service: Main process exited, code=exited, status=1/FAILURE"
            echo "1700000010 host systemd[1]: bar.service: Failed with result 'exit-code'."
            ;;
        single)
            echo "1700000000 host systemd[1]: foo.service: Main process exited, code=exited, status=1/FAILURE"
            echo "1700000001 host systemd[1]: foo.service: Failed with result 'exit-code'."
            echo "1700000002 host systemd[1]: bar.service: Main process exited, code=exited, status=1/FAILURE"
            ;;
        svc_perm)
            echo "1700000000 host systemd[1]: app.service: Failed to open /var/lib/app/data: Permission denied"
            ;;
        hint_in_log)
            echo "1700000000 host app[1]: not seeing messages from other users and the system"
            ;;
        none) echo "1700000000 host systemd[1]: ok.service: Started ok" ;;
        perm)
            echo "Hint: You are currently not seeing messages from other users and the system." >&2
            exit 0
            ;;
        *) exit 1 ;;
    esac
fi
EOF
cat >"$FAKEBIN/dmesg" <<'EOF'
#!/bin/bash
if [ "${FAKE_DMESG:-none}" = "perm" ]; then
    echo "dmesg: read kernel buffer failed: Operation not permitted" >&2
    exit 1
fi
if [ "${FAKE_DMESG:-none}" = "errors" ]; then
    awk 'BEGIN {for (i=0;i<8000;i++) print "normal kernel message"}'
    echo "Permission denied by driver"
    echo "[1.0] blk_update_request: I/O error, dev sda, sector 99"
fi
EOF
chmod +x "$FAKEBIN"/*

run_fake() { # PATH-prefix, command...
    local prefix="$1"
    shift
    env PATH="$prefix:$MINBIN" COLUMNS=200 NO_COLOR=1 \
        SO_ROOT="${SO_ROOT_FIXTURE:-$TMP/emptyroot}" \
        SO_STATUS_FILE="${SO_STATUS_FIXTURE:-$TMP/missing.json}" \
        "${@}"
}
mkdir -p "$TMP/emptyroot"
export SO_ROOT_FIXTURE="$TMP/emptyroot"
export SO_STATUS_FIXTURE="$TMP/missing.json"

# security: aktivní firewall, AppArmor a bez čekajících aktualizací
sec_ok=$(run_fake "$FAKEBIN" env FAKE_UFW=active FAKE_AA=active FAKE_APT=none \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'BEZPEČNOST' <<<"$sec_ok"
grep -Fq 'ufw aktivní' <<<"$sec_ok"
grep -Fq '10 enforce, 2 complain' <<<"$sec_ok"
grep -Fq 'žádné čekající aktualizace' <<<"$sec_ok"
grep -Fq 'Stav: V POŘÁDKU' <<<"$sec_ok"

# security: vypnutý firewall, AppArmor bez oprávnění, bezpečnostní update
sec_warn=$(run_fake "$FAKEBIN" env FAKE_UFW=inactive FAKE_AA=perm FAKE_APT=updates \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'ufw vypnutý' <<<"$sec_warn"
grep -Fq 'aa-status: chybí oprávnění' <<<"$sec_warn"
grep -Fq '2 čeká (1 bezpečnostních)' <<<"$sec_warn"
if grep -Fq 'Inst foo' <<<"$sec_warn"; then
    echo "security leaked raw package output" >&2
    exit 1
fi

# security: chybějící nástroje = unknown, exit 0, žádné raw výpisy
sec_unknown=$(run_fake "$EMPTYBIN" "$ROOT/bin/system-optimizer" security)
[ "$(grep -c 'NEZNÁMÉ' <<<"$sec_unknown")" -ge 3 ] || {
    printf 'security did not mark missing tools as unknown:\n%s\n' "$sec_unknown" >&2
    exit 1
}

# health: disk warning, IO errors critical, failed units, bez raw logů
export SO_STATUS_FIXTURE="$STATUS_FILE"
health_out=$(run_fake "$FAKEBIN" env \
    FAKE_DF=92 FAKE_SYSTEMCTL=ok \
    FAKE_FAILED_UNITS=$'foo.service loaded failed failed Foo\nbar.service loaded failed failed Bar' \
    FAKE_JOURNAL_IO=errors \
    "$ROOT/bin/system-optimizer" health)
export SO_STATUS_FIXTURE="$TMP/missing.json"
grep -Fq 'ZDRAVÍ SYSTÉMU' <<<"$health_out"
grep -Fq 'Disk     : VAROVÁNÍ' <<<"$health_out"
grep -Fq '92 % využito' <<<"$health_out"
grep -Fq 'Teplota  : OK' <<<"$health_out"
grep -Fq '72 °C' <<<"$health_out"
grep -Fq 'Paměť    : OK' <<<"$health_out"
grep -Fq '62 % použito' <<<"$health_out"
grep -Fq 'Jednotky : VAROVÁNÍ' <<<"$health_out"
grep -Fq '2 selhaných jednotek: foo.service, bar.service' <<<"$health_out"
grep -Fq 'IO chyby : KRITICKÉ' <<<"$health_out"
grep -Fq '2 IO chyb' <<<"$health_out"
grep -Fq 'Stav: KRITICKÉ' <<<"$health_out"
if grep -Eq 'sector|FPDMA|blk_update_request' <<<"$health_out"; then
    echo "health leaked raw kernel log lines" >&2
    exit 1
fi

# health: bez nástrojů = unknown, exit 0
health_unknown=$(run_fake "$EMPTYBIN" "$ROOT/bin/system-optimizer" health)
[ "$(grep -c 'NEZNÁMÉ' <<<"$health_unknown")" -ge 5 ] || {
    printf 'health did not mark missing tools as unknown:\n%s\n' "$health_unknown" >&2
    exit 1
}

# health: fallback ze sysfs a /proc pod SO_ROOT (bez status.json)
ROOT_FIX="$TMP/rootfix"
mkdir -p "$ROOT_FIX/proc" "$ROOT_FIX/sys/class/thermal/thermal_zone0"
printf 'MemTotal:        8000000 kB\nMemAvailable:     560000 kB\n' >"$ROOT_FIX/proc/meminfo"
echo 90000 >"$ROOT_FIX/sys/class/thermal/thermal_zone0/temp"
export SO_ROOT_FIXTURE="$ROOT_FIX"
health_root=$(run_fake "$FAKEBIN" env \
    FAKE_DF=50 FAKE_JOURNAL_IO=none FAKE_SYSTEMCTL=down \
    "$ROOT/bin/system-optimizer" health)
export SO_ROOT_FIXTURE="$TMP/emptyroot"
grep -Fq 'Teplota  : KRITICKÉ' <<<"$health_root"
grep -Fq '90 °C (limit 85 °C)' <<<"$health_root"
grep -Fq 'Paměť    : VAROVÁNÍ' <<<"$health_root"
grep -Fq '93 % použito' <<<"$health_root"
grep -Fq 'Disk     : OK' <<<"$health_root"
grep -Fq 'Jednotky : NEZNÁMÉ' <<<"$health_root"

# health: invalid hodnota v status.json = fallback na /proc/meminfo
STATUS_INVALID="$TMP/status-invalid.json"
sed 's/"used_pct": 62\.0/"used_pct": "bad"/' "$STATUS_FILE" >"$STATUS_INVALID"
export SO_ROOT_FIXTURE="$ROOT_FIX"
export SO_STATUS_FIXTURE="$STATUS_INVALID"
health_invalid=$(run_fake "$FAKEBIN" env \
    FAKE_DF=50 FAKE_JOURNAL_IO=none FAKE_SYSTEMCTL=down \
    "$ROOT/bin/system-optimizer" health)
export SO_ROOT_FIXTURE="$TMP/emptyroot"
export SO_STATUS_FIXTURE="$TMP/missing.json"
grep -Fq 'Paměť    : VAROVÁNÍ' <<<"$health_invalid"
grep -Fq '93 % použito' <<<"$health_invalid"

# alerts: IO chyby + opakované pády = KRITICKÉ, bez raw logů
alerts_bad=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=errors FAKE_JOURNAL_CRASH=repeated \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'UPOZORNĚNÍ' <<<"$alerts_bad"
grep -Fq 'Stav     : KRITICKÉ' <<<"$alerts_bad"
grep -Fq '2 IO chyb' <<<"$alerts_bad"
grep -Fq 'foo.service (2×)' <<<"$alerts_bad"
if grep -Eq 'sector|Main process exited|blk_update_request' <<<"$alerts_bad"; then
    echo "alerts leaked raw log lines" >&2
    exit 1
fi

# alerts: čistý stav
alerts_ok=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=none FAKE_JOURNAL_CRASH=none \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'Stav     : V POŘÁDKU' <<<"$alerts_ok"
grep -Fq 'žádné IO chyby' <<<"$alerts_ok"
grep -Fq 'žádné opakované pády' <<<"$alerts_ok"

# alerts: jedno selhání služby (dvojice Main exited + Failed with result) není KRITICKÉ
alerts_single=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=none FAKE_JOURNAL_CRASH=single \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'Pády     : VAROVÁNÍ' <<<"$alerts_single"
grep -Fq '1 služeb s chybou' <<<"$alerts_single"
if grep -Fq 'Stav     : KRITICKÉ' <<<"$alerts_single"; then
    printf 'single service failure did not stay non-critical:\n%s\n' "$alerts_single" >&2
    exit 1
fi

# alerts: opakované selhání stejné služby = KRITICKÉ
alerts_repeat=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=none FAKE_JOURNAL_CRASH=repeated \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'Pády     : KRITICKÉ' <<<"$alerts_repeat"
grep -Fq 'foo.service (2×)' <<<"$alerts_repeat"

# alerts: služba s 'Failed to open ... Permission denied' v rc=0 journalu se parsuje
alerts_svc_perm=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=none FAKE_JOURNAL_CRASH=svc_perm \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'Pády     : VAROVÁNÍ' <<<"$alerts_svc_perm"
grep -Fq '1 služeb s chybou' <<<"$alerts_svc_perm"
if grep -Fq 'chybí oprávnění' <<<"$alerts_svc_perm"; then
    printf 'service permission-denied log falsely marked journal unreadable:\n%s\n' "$alerts_svc_perm" >&2
    exit 1
fi

# alerts: rutinní USB reset není IO chyba
alerts_usb=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=usb_reset FAKE_JOURNAL_CRASH=none \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'IO chyby : OK' <<<"$alerts_usb"
grep -Fq 'žádné IO chyby' <<<"$alerts_usb"

# alerts: dmesg fallback označí celý ring buffer, ne 24h okno
alerts_dmesg=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=fail FAKE_JOURNAL_CRASH=none FAKE_DMESG=errors FAKE_SYSTEMCTL=ok \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'IO chyby : KRITICKÉ' <<<"$alerts_dmesg"
grep -Fq '1 IO chyb na konci kernel ring bufferu (dmesg)' <<<"$alerts_dmesg"
if grep -Fq 'posledních 24 h (dmesg)' <<<"$alerts_dmesg"; then
    printf 'dmesg fallback wrongly claimed the 24h window:\n%s\n' "$alerts_dmesg" >&2
    exit 1
fi

# alerts: bez oprávnění = UNKNOWN, exit 0
alerts_unknown=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=perm FAKE_JOURNAL_CRASH=perm FAKE_DMESG=perm \
    FAKE_SYSTEMCTL=down \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'Stav     : NEZNÁMÉ' <<<"$alerts_unknown"
grep -Fq 'chybí oprávnění' <<<"$alerts_unknown"
grep -Fq 'Pády     : NEZNÁMÉ' <<<"$alerts_unknown"

# doctor: souhrn + konkrétní doporučení pro každý problém
export SO_STATUS_FIXTURE="$STATUS_FILE"
doctor_bad=$(run_fake "$FAKEBIN" env \
    FAKE_UFW=inactive FAKE_AA=active \
    FAKE_APT=updates FAKE_DF=96 FAKE_JOURNAL_IO=errors \
    FAKE_JOURNAL_CRASH=repeated FAKE_SYSTEMCTL=down \
    "$ROOT/bin/system-optimizer" doctor)
export SO_STATUS_FIXTURE="$TMP/missing.json"
grep -Fq 'DOCTOR' <<<"$doctor_bad"
grep -Fq 'Celkový stav: KRITICKÉ' <<<"$doctor_bad"
grep -Fq 'Uvolněte místo na disku' <<<"$doctor_bad"
grep -Fq 'Zapněte firewall' <<<"$doctor_bad"
grep -Fq 'Nainstalujte aktualizace' <<<"$doctor_bad"
grep -Fq 'smartctl' <<<"$doctor_bad"
grep -Fq 'opakovaně padající služby' <<<"$doctor_bad"

# doctor: čistý systém = bez akutních problémů
export SO_STATUS_FIXTURE="$STATUS_FILE"
doctor_ok=$(run_fake "$FAKEBIN" env \
    FAKE_UFW=active FAKE_AA=active \
    FAKE_APT=none FAKE_DF=40 FAKE_JOURNAL_IO=none \
    FAKE_JOURNAL_CRASH=none FAKE_SYSTEMCTL=ok \
    "$ROOT/bin/system-optimizer" doctor)
export SO_STATUS_FIXTURE="$TMP/missing.json"
grep -Fq 'Celkový stav: V POŘÁDKU' <<<"$doctor_ok"
grep -Fq 'Žádné akutní problémy' <<<"$doctor_ok"

# doctor: celkový stav NEZNÁMÉ + advice 0 nesmí tvrdit, že je systém v pořádku
export SO_STATUS_FIXTURE="$STATUS_FILE"
doctor_unknown=$(run_fake "$FAKEBIN" env \
    FAKE_UFW=active FAKE_AA=active \
    FAKE_APT=none FAKE_DF=40 FAKE_JOURNAL_IO=perm \
    FAKE_JOURNAL_CRASH=perm FAKE_DMESG=perm FAKE_SYSTEMCTL=ok \
    "$ROOT/bin/system-optimizer" doctor)
export SO_STATUS_FIXTURE="$TMP/missing.json"
grep -Fq 'Celkový stav: NEZNÁMÉ' <<<"$doctor_unknown"
grep -Fq 'Část diagnostiky je NEZNÁMÁ' <<<"$doctor_unknown"
if grep -Fq 'systém je v pořádku' <<<"$doctor_unknown"; then
    printf 'doctor claimed system is fine while overall state is unknown:\n%s\n' "$doctor_unknown" >&2
    exit 1
fi

# security: timeout checkupdates (rc 124) je hlášen explicitně
CHKBIN="$TMP/chkbin"
mkdir -p "$CHKBIN"
ln -s "$FAKEBIN/ufw" "$CHKBIN/ufw"
ln -s "$FAKEBIN/aa-status" "$CHKBIN/aa-status"
cat >"$CHKBIN/checkupdates" <<'EOF'
#!/bin/bash
if [ "${FAKE_CHECKUPDATES:-none}" = "timeout" ]; then
    exit 124
fi
echo "foo 1.0 -> 1.1"
EOF
chmod +x "$CHKBIN/checkupdates"
sec_timeout=$(run_fake "$CHKBIN" env FAKE_UFW=active FAKE_AA=active \
    FAKE_CHECKUPDATES=timeout "$ROOT/bin/system-optimizer" security)
grep -Fq 'checkupdates vypršel časový limit' <<<"$sec_timeout"

# security: Kali bez bezpečnostních labelů nesmí tvrdit 0 bezpečnostních
sec_kali=$(run_fake "$FAKEBIN" env FAKE_UFW=active FAKE_AA=active FAKE_APT=kali \
    "$ROOT/bin/system-optimizer" security)
grep -Fq '2 čeká (bezpečnostní nelze rozlišit)' <<<"$sec_kali"
if grep -Fq '0 bezpečnostních' <<<"$sec_kali"; then
    printf 'kali updates falsely claimed zero security updates:\n%s\n' "$sec_kali" >&2
    exit 1
fi

# nft/iptables: evidence of inbound filtering, ambiguous = unknown
NFTBIN="$TMP/nftbin"
IPTBIN="$TMP/iptbin"
mkdir -p "$NFTBIN" "$IPTBIN"
for d in "$NFTBIN" "$IPTBIN"; do
    ln -s "$FAKEBIN/aa-status" "$d/aa-status"
    ln -s "$FAKEBIN/apt-get" "$d/apt-get"
done
cat >"$NFTBIN/nft" <<'EOF'
#!/bin/bash
case "${FAKE_NFT:-docker}" in
    docker)
        echo "table ip nat {"
        echo "    chain PREROUTING {"
        echo "        type nat hook prerouting priority dstnat; policy accept;"
        echo "    }"
        echo "    chain POSTROUTING {"
        echo "        type nat hook postrouting priority srcnat; policy accept;"
        echo "    }"
        echo "}"
        echo "table ip filter {"
        echo "    chain FORWARD {"
        echo "        type filter hook forward priority filter; policy drop;"
        echo "    }"
        echo "}"
        ;;
    input_accept)
        echo "table inet filter {"
        echo "    chain input {"
        echo "        type filter hook input priority filter; policy accept;"
        echo "        iif \"lo\" accept"
        echo "        ct state established,related accept"
        echo "    }"
        echo "}"
        ;;
    input_drop)
        echo "table inet filter {"
        echo "    chain input {"
        echo "        type filter hook input priority filter; policy drop;"
        echo "        iif \"lo\" accept"
        echo "    }"
        echo "}"
        ;;
    input_jump)
        echo "table inet filter {"
        echo "    chain input {"
        echo "        type filter hook input priority filter; policy accept;"
        echo "        jump custom"
        echo "    }"
        echo "    chain custom {"
        echo "        ip saddr 1.2.3.4 drop"
        echo "    }"
        echo "}"
        ;;
    ambiguous)
        echo "table inet filter {}"
        ;;
    *) exit 1 ;;
esac
EOF
chmod +x "$NFTBIN/nft"
cat >"$IPTBIN/iptables" <<'EOF'
#!/bin/bash
case "${FAKE_IPT:-default}" in
    default)
        echo "-P INPUT ACCEPT"
        echo "-P FORWARD ACCEPT"
        echo "-P OUTPUT ACCEPT"
        ;;
    docker)
        echo "-P INPUT ACCEPT"
        echo "-P FORWARD DROP"
        echo "-P OUTPUT ACCEPT"
        echo "-A FORWARD -j DOCKER-USER"
        ;;
    drop)
        echo "-P INPUT DROP"
        echo "-P FORWARD ACCEPT"
        echo "-P OUTPUT ACCEPT"
        ;;
    custom)
        echo "-P INPUT ACCEPT"
        echo "-P FORWARD ACCEPT"
        echo "-P OUTPUT ACCEPT"
        echo "-N CUSTOM"
        echo "-A INPUT -j CUSTOM"
        echo "-A CUSTOM -j DROP"
        ;;
    *) exit 1 ;;
esac
EOF
chmod +x "$IPTBIN/iptables"

sec_nft_docker=$(run_fake "$NFTBIN" env FAKE_AA=active FAKE_APT=none FAKE_NFT=docker \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'nftables bez filtru vstupu (chybí hook input)' <<<"$sec_nft_docker"
if grep -Fq 'nftables aktivní' <<<"$sec_nft_docker" || grep -Fq 'Stav: V POŘÁDKU' <<<"$sec_nft_docker"; then
    printf 'nft Docker NAT/FORWARD-only ruleset falsely marked active:\n%s\n' "$sec_nft_docker" >&2
    exit 1
fi

sec_nft_accept=$(run_fake "$NFTBIN" env FAKE_AA=active FAKE_APT=none FAKE_NFT=input_accept \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'nftables INPUT bez filtru (policy accept)' <<<"$sec_nft_accept"
if grep -Fq 'nftables aktivní' <<<"$sec_nft_accept"; then
    printf 'nft INPUT policy accept falsely marked active:\n%s\n' "$sec_nft_accept" >&2
    exit 1
fi

sec_nft_drop=$(run_fake "$NFTBIN" env FAKE_AA=active FAKE_APT=none FAKE_NFT=input_drop \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'nftables aktivní (filtr vstupu)' <<<"$sec_nft_drop"

sec_nft_jump=$(run_fake "$NFTBIN" env FAKE_AA=active FAKE_APT=none FAKE_NFT=input_jump \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'nftables aktivní (filtr vstupu)' <<<"$sec_nft_jump"

sec_nft_ambiguous=$(run_fake "$NFTBIN" env FAKE_AA=active FAKE_APT=none FAKE_NFT=ambiguous \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'neznámé (nftables: pravidla nečitelná)' <<<"$sec_nft_ambiguous"

sec_ipt_default=$(run_fake "$IPTBIN" env FAKE_AA=active FAKE_APT=none FAKE_IPT=default \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'iptables INPUT bez filtru (policy ACCEPT)' <<<"$sec_ipt_default"
if grep -Fq 'iptables aktivní' <<<"$sec_ipt_default"; then
    printf 'iptables default ACCEPT falsely marked active:\n%s\n' "$sec_ipt_default" >&2
    exit 1
fi

sec_ipt_docker=$(run_fake "$IPTBIN" env FAKE_AA=active FAKE_APT=none FAKE_IPT=docker \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'iptables INPUT bez filtru (policy ACCEPT)' <<<"$sec_ipt_docker"

sec_ipt_drop=$(run_fake "$IPTBIN" env FAKE_AA=active FAKE_APT=none FAKE_IPT=drop \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'iptables aktivní (filtr vstupu)' <<<"$sec_ipt_drop"

sec_ipt_custom=$(run_fake "$IPTBIN" env FAKE_AA=active FAKE_APT=none FAKE_IPT=custom \
    "$ROOT/bin/system-optimizer" security)
grep -Fq 'iptables aktivní (filtr vstupu)' <<<"$sec_ipt_custom"

# alerts: hlavičkové varování journalu se neplete s textem logu
alerts_hint=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=hint_in_log FAKE_JOURNAL_CRASH=hint_in_log FAKE_SYSTEMCTL=ok \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'IO chyby : OK' <<<"$alerts_hint"
grep -Fq 'posledních 24 h (journalctl)' <<<"$alerts_hint"
grep -Fq 'Pády     : OK' <<<"$alerts_hint"
grep -Fq 'žádné opakované pády' <<<"$alerts_hint"
if grep -Fq 'chybí oprávnění' <<<"$alerts_hint"; then
    printf 'journal log text falsely marked journal unreadable:\n%s\n' "$alerts_hint" >&2
    exit 1
fi

# alerts: každý záznam journalu se počítá (i shodné fyzické chyby)
alerts_dup=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=errors_dup FAKE_JOURNAL_CRASH=none \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq '2 IO chyb' <<<"$alerts_dup"

# alerts: journalctl musí být omezený (-n), jinak fake skončí chybou
alerts_bounded=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_REQUIRE_N=1 FAKE_JOURNAL_IO=none FAKE_JOURNAL_CRASH=none \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'IO chyby : OK' <<<"$alerts_bounded"
grep -Fq 'posledních 24 h (journalctl)' <<<"$alerts_bounded"
grep -Fq 'Pády     : OK' <<<"$alerts_bounded"

# alerts: permission denial journalu se neztratí ve fallbacku systemctl
alerts_crash_perm=$(run_fake "$FAKEBIN" env \
    FAKE_JOURNAL_IO=none FAKE_JOURNAL_CRASH=perm FAKE_SYSTEMCTL=ok \
    "$ROOT/bin/system-optimizer" alerts)
grep -Fq 'chybí oprávnění' <<<"$alerts_crash_perm"
grep -Fq 'Pády     : NEZNÁMÉ' <<<"$alerts_crash_perm"

# health: desetinné used_pct ze status.json se zaokrouhlí a vyhodnotí
STATUS_DEC="$TMP/status-dec.json"
sed 's/"used_pct": 62\.0/"used_pct": 87.5/' "$STATUS_FILE" >"$STATUS_DEC"
export SO_ROOT_FIXTURE="$ROOT_FIX"
export SO_STATUS_FIXTURE="$STATUS_DEC"
health_dec=$(run_fake "$FAKEBIN" env \
    FAKE_DF=50 FAKE_JOURNAL_IO=none FAKE_SYSTEMCTL=down \
    "$ROOT/bin/system-optimizer" health)
export SO_ROOT_FIXTURE="$TMP/emptyroot"
export SO_STATUS_FIXTURE="$TMP/missing.json"
grep -Fq 'Paměť    : VAROVÁNÍ' <<<"$health_dec"
grep -Fq '88 % použito' <<<"$health_dec"

echo "CLI dashboard, help, no-color output, and interactive menu passed"
echo "telemetry off, on/off config rewrite, and token-free status passed"
echo "security, health, alerts, and doctor diagnostics passed offline"

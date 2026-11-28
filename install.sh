#!/bin/bash
# Instalace/aktualizace System-Optimizer v4. Spouštěj: sudo bash install.sh
set -euo pipefail

[ "$(id -u)" = "0" ] || { echo "Spusť jako root: sudo bash install.sh" >&2; exit 1; }

D="$(cd "$(dirname "$0")" && pwd)"
command -v cargo >/dev/null || { echo "Chybí cargo (build démona)" >&2; exit 1; }

echo "== build =="
mkdir -p "$D/build"
( cd "$D" && cargo build --release --quiet )
install -m 0755 "$D/target/release/system-optimizerd" "$D/build/system-optimizerd"

echo "== instalace souborů =="
install -m 0755 "$D/build/system-optimizerd" /usr/local/bin/system-optimizerd
install -m 0755 "$D/bin/system-optimizer" /usr/local/bin/system-optimizer
ln -sf system-optimizer /usr/local/bin/so

mkdir -p /etc/system-optimizer
if [ -f /etc/system-optimizer/config.conf ]; then
    echo "config ponechán: /etc/system-optimizer/config.conf"
else
    install -m 0644 "$D/config/config.conf" /etc/system-optimizer/config.conf
    U="${SUDO_USER:-$(id -un)}"
    G="$(id -gn "$U" 2>/dev/null || echo "$U")"
    sed -i "s/^socket_group = .*/socket_group = $G/" /etc/system-optimizer/config.conf
    echo "config nainstalován (socket_group = $G)"
fi

echo "== systemd =="
install -m 0644 "$D/systemd/system-optimizer.service" /etc/systemd/system/system-optimizer.service
modprobe msr 2>/dev/null || true
echo msr > /etc/modules-load.d/msr.conf
systemctl daemon-reload
systemctl enable system-optimizer.service >/dev/null
systemctl restart system-optimizer.service

sleep 1
echo "== kontrola =="
/usr/local/bin/system-optimizerd --check || true
systemctl --no-pager --lines=5 status system-optimizer.service | head -14 || true
echo
echo "Hotovo. Zkus:  so status   (nebo: so help)"

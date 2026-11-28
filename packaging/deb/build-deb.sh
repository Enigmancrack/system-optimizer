#!/usr/bin/env bash
# Build a .deb for system-optimizer from the current checkout.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VER="$(awk -F'"' '/^version = /{print $2; exit}' "$ROOT/Cargo.toml")"
ARCH="$(dpkg --print-architecture)"
OUT="$ROOT/build"
PKG="$OUT/system-optimizer_${VER}_${ARCH}"

command -v dpkg-deb >/dev/null || { echo "error: dpkg-deb not found" >&2; exit 1; }

( cd "$ROOT" && cargo build --release --locked )

rm -rf "$PKG"
mkdir -p "$PKG/DEBIAN" "$PKG/usr/bin" "$PKG/etc/system-optimizer" \
         "$PKG/usr/lib/systemd/system" "$PKG/usr/share/licenses/system-optimizer"

install -m 0755 "$ROOT/target/release/system-optimizerd" "$PKG/usr/bin/system-optimizerd"
install -m 0755 "$ROOT/bin/system-optimizer" "$PKG/usr/bin/system-optimizer"
ln -s system-optimizer "$PKG/usr/bin/so"
install -m 0644 "$ROOT/config/config.conf" "$PKG/etc/system-optimizer/config.conf"
install -m 0644 "$ROOT/systemd/system-optimizer.service" "$PKG/usr/lib/systemd/system/system-optimizer.service"
install -m 0644 "$ROOT/LICENSE" "$PKG/usr/share/licenses/system-optimizer/LICENSE"

cat > "$PKG/DEBIAN/control" <<EOF
Package: system-optimizer
Version: $VER
Section: admin
Priority: optional
Architecture: $ARCH
Maintainer: Enigmancrack <Enigmancrack@users.noreply.github.com>
Depends: libc6
Description: Hardware-aware CPU/RAM profile manager for Linux
 Watches for games and heavy workloads, switches CPU profiles, keeps a
 temperature guard and RAM pressure relief, and reverts everything on exit.
EOF

cat > "$PKG/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
modprobe msr 2>/dev/null || true
echo msr > /etc/modules-load.d/msr.conf
systemctl daemon-reload || true
systemctl enable --now system-optimizer.service || true
EOF
chmod 0755 "$PKG/DEBIAN/postinst"

cat > "$PKG/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
systemctl disable --now system-optimizer.service || true
EOF
chmod 0755 "$PKG/DEBIAN/prerm"

dpkg-deb --build --root-owner-group "$PKG"
echo "built: $PKG.deb"

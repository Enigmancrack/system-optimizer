# Packaging

| Format | Path | Status |
|---|---|---|
| Debian/Ubuntu `.deb` | `deb/build-deb.sh` | builds locally, installs the systemd unit |
| Arch AUR | `aur/PKGBUILD` | recipe ready; not yet submitted to AUR |
| Source | `../install.sh` | `cargo build --release` + systemd unit |

## Debian / Ubuntu

```bash
packaging/deb/build-deb.sh
sudo apt install ./system-optimizer_*.deb
```

## Arch

```bash
cd packaging/aur
makepkg -si
```

To publish on AUR, copy the `PKGBUILD` into an AUR repo named
`system-optimizer`, run `makepkg --printsrcinfo > .SRCINFO`, and push.
Update `sha256sums` with `updpkgsums` after the first tagged release.

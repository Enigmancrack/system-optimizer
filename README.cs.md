# system-optimizer

[English](README.md) · **Čeština**

Správce výkonnostních profilů, který se **nejdřív podívá, jaký stroj má před
sebou**. Hlídá běžící hry a těžké úlohy, přepíná CPU do výkonu, drží teplotní
pojistku a úlevu paměti, a při ukončení vrátí všechny zapsané hodnoty zpět.

Smysl téhle verze je v detekci: CPU bez EPP, deska bez teplotních senzorů nebo
notebook na baterii dostane jiný plán místo zápisů do sysfs, které tiše selžou.

## Funkce

| funkce | co dělá | co potřebuje |
|---|---|---|
| profily | `eco` / `normal` / `performance`: governor, EPP, boost, napájení GPU | cpufreq |
| watchery | pozná běžící hru (Steam, Minecraft…) a drží `performance` | procfs |
| teplotní pojistka | nad limitem zpět do `normal`, návrat pod spodní prahem | senzory |
| úleva RAM | uvolní čistou cache a zkompaktuje paměť podle volné RAM / PSI | ≥2 GB |
| baseline sysctl | malá sada tuningů, při stopu vrácena | procfs |
| snapshot/restore | každá zapsaná hodnota se pamatuje a vrátí | — |
| hardwarový profil | `detect --json` pro skripty, `detect` pro člověka | — |
| MCP wing | hlídá MCP servery spuštěné agenty a ukončuje ty, které už nikdo nevlastní (`so mcp`, viz [docs/MCP-WING.md](docs/MCP-WING.md)) | procfs |

## Rychlý start (Linux)

```bash
cargo build --release
sudo ./target/release/system-optimizerd --check
sudo ./target/release/system-optimizerd
sudo ./install.sh
system-optimizer status
```

Jazyk výstupu je ve výchozím stavu angličtina: `--lang cs` (nebo `SO_LANG=cs`).

## Kompatibilita

| OS | démon | detekce |
|---|---|---|
| Linux | ano (sysfs/sysctl, systemd) | ano |
| Windows | **zatím ne** — servisní vrstva je jen Linux | ne (hlásí `unsupported`) |
| macOS | zatím ne | ne |

Když něco chybí, nástroj to napíše a danou část vypne — místo aby předstíral, že
tuní.

## Ověření

`cargo test` → 21 testů, `cargo build --release` projde, `detect --json` vrátí
platný JSON.

## Licence

MIT.

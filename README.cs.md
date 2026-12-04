# system-optimizer

[English](README.md) · **Čeština**

Správce výkonnostních profilů, který se **nejdřív podívá, jaký stroj má před
sebou**. Hlídá běžící hry a těžké úlohy, přepíná CPU do výkonu, drží teplotní
pojistku a úlevu paměti, a při ukončení vrátí všechny zapsané hodnoty zpět.

Smysl téhle verze je v detekci: CPU bez EPP, deska bez teplotních senzorů nebo
notebook na baterii dostane jiný plán místo zápisů do sysfs, které tiše selžou.
Automatika přepíná profily podle zátěže, hlídá baterii a respektuje jen
možnosti, které daný CPU skutečně nabízí. Ruční profil má vždy přednost.

## Funkce

| funkce | co dělá | co potřebuje |
|---|---|---|
| profily | `eco` / `normal` / `performance`: governor, EPP, boost, napájení GPU | cpufreq |
| watchery | pozná běžící hru (Steam, Minecraft…) a drží `performance` | procfs |
| teplotní pojistka | nad limitem zpět do `normal`, návrat pod spodní prahem | senzory |
| úleva RAM v2 | stupňovitě podle tlaku: pagecache → slab+compact → `cgroup memory.reclaim`, s hysterezí proti cyklení | ≥2 GB |
| ovládání GPU | detekce Intel/AMD/NVIDIA, teplota/utilizace/frekvence/příkon; profil se aplikuje tam, kde to driver dovolí (i915 clamp, amdgpu DPM, volitelně NVIDIA power limit), při stopu restore | DRM karta |
| baseline sysctl | malá sada tuningů, při stopu vrácena | procfs |
| snapshot/restore | každá zapsaná hodnota se pamatuje a vrátí | — |
| hardwarový profil | `detect --json` pro skripty, `detect` pro člověka | — |
| MCP wing | hlídá MCP servery spuštěné agenty a ukončuje ty, které už nikdo nevlastní (`so mcp`, viz [docs/MCP-WING.md](docs/MCP-WING.md)) | procfs |
| LSP wing | jazykové servery po projektech (rust-analyzer, clangd, tsserver…), RAM per projekt, uklízí osiřelé a nečinné duplicity (`so lsp`) | procfs |
| Obsidian wing | Obsidianu sníží prioritu, když je na pozadí, a vrátí ji při návratu; jen reporting, nikdy nezabíjí ani netrimuje (`so obsidian`) | procfs, X11 pro fokus |

## Rychlý start (Linux)

```bash
cargo build --release
sudo ./target/release/system-optimizerd --check
sudo ./target/release/system-optimizerd
sudo ./install.sh
system-optimizer status
```

V terminálu příkaz `so` otevře interaktivní přehled; `so status` zobrazí jeden
stav a `so watch` jej průběžně obnovuje. Dashboard se přizpůsobí šířce terminálu;
`NO_COLOR=1` vypne ANSI barvy pro skripty a čistý výstup.

Jazyk výstupu je ve výchozím stavu angličtina: `--lang cs` (nebo `SO_LANG=cs`).

Chování automatiky lze upravit v `/etc/system-optimizer/config.conf` v sekci
`[auto]`: `profile` určuje profil při náročné zátěži a `battery_profile` výchozí
profil při napájení z baterie (`eco`, `normal`, `performance`, `boost` nebo
`off`). Ruční přepnutí profilu přes `so` má přednost; změny konfigurace se
načtou přes `so reload`.

## Kompatibilita

| OS | démon | detekce |
|---|---|---|
| Linux | ano (sysfs/sysctl, systemd) | ano |
| Windows | ano přes `windows/agent.ps1` (power scheme + CPU tuning, watcher, priorita, teplotní pojistka, GPU dle driveru, RAM úleva v2) | agent hlásí capability sám |
| macOS | zatím ne | ne |

Když něco chybí, nástroj to napíše a danou část vypne — místo aby předstíral, že
tuní.

## Windows

```powershell
cd windows
.\agent.ps1 -Once -DryRun      # rozhodne, nic nemění
.\agent.ps1 -Once              # jeden ostrý tik a vrátí stroj zpět
.\install.ps1                  # naplánovaná úloha při logonu, skrytě, bez admina
```

Ověřeno na jednom referenčním stroji (HP OMEN 17-cm2xxx, i7-13700HX, RTX 4070):
cyklus schémat, AC/DC tuning, watcher, návrat priority, cap na baterce,
install/uninstall i dry-run. Na dalších PC je chování probe-first a hlásí se,
ne předpokládá — matice ověření v [docs/WINDOWS-OMEN.md](docs/WINDOWS-OMEN.md).

## Ověření

`cargo test` → 56 testů, `cargo build --release` projde, `detect --json` vrátí
platný JSON.

## Licence

MIT.

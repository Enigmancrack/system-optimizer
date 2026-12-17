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
| diagnostika (jen čtení) | `so security`, `so health`, `so alerts`, `so doctor`: firewall/AppArmor/aktualizace, disk/teplota/paměť/selhané jednotky, nedávné kernel I/O chyby a opakované pády služeb se závažností a doporučením; chybějící nástroj nebo oprávnění hlásí `NEZNÁMÉ`, nikdy raw logy | procfs, sysfs, volitelně `ufw`/`nft`/`iptables`/`systemctl`/`journalctl` |
| monitor | démon adaptivně detekuje nové kernel I/O chyby a opakované pády služeb a umí kritické Telegram alerty v rámci telemetrického rozpočtu | `journalctl`/`systemctl`, opt-in Telegram token |

## Diagnostika a monitoring

Čtyři příkazy jen čtou a nic nemění. Každý probe má timeout 5 s a skončí kódem 0 i při
chybějícím nástroji nebo oprávnění; takový stav je `NEZNÁMÉ`, výstup nikdy neobsahuje raw
logy.

```bash
so security   # firewall (ufw/nft/iptables), AppArmor, čekající aktualizace
so health     # disk /, teplota CPU, paměť, selhané jednotky, kernel IO chyby
so alerts     # nedávné IO chyby a opakované pády služeb se závažností
so doctor     # souhrn tří oblastí a konkrétní doporučení
```

`so health` a `so alerts` berou data ze `status.json` démona, případně z `/proc/meminfo`
nebo sysfs. Závažnost: `KRITICKÉ`, `VAROVÁNÍ`, `V POŘÁDKU`, `NEZNÁMÉ`.

Démon při tiku pouští levný read-only monitor (`[monitor]` v `config.conf`):
`journalctl -k -p err` na nové kernel IO chyby za `window_s` sekund a
`systemctl show --type=service -p Id,NRestarts,ActiveState` na služby, jejichž `NRestarts`
dosáhnou `crash_threshold`. Sken běží v jednom background jobu (`so-monitor`), takže tick
spustí nejvýš jeden sken a hotový výsledek jen neblokujícím způsobem vyzvedne; po dobu
běhu skenu se pravidelný telemetrický vzorek přeskočí. Sken je bez shellu, s timeoutem a
ukládá jen počty a klíče událostí — žádný text logu. Perioda začíná na `interval_s` (30 s)
a zdvojnásobuje se až po `max_interval_s` (300 s); při nové události se zkrátí zpět. Stav
je v `runtime_dir/monitor.state` (mód 0600), souhrn v `monitor` ve status JSON.

Kritické nálezy lze poslat do stejného Telegram chatu jako telemetrie (`so telemetry`), se
sdíleným tokenem a rozpočtem odesílání, jen jako výslovný opt-in: musí platit zároveň
`[telemetry] enabled = 1` i `[monitor] telegram_enabled = 1`, přičemž `telegram_enabled`
má výchozí `0`. Jinak monitor stav dál eviduje lokálně a nic neposílá; `status_json`
ukazuje efektivní hodnotu `telegram_enabled`. Stejná událost se nehlásí častěji než za
`alert_cooldown_s` (1800 s), nejvýš `max_alerts_per_scan` (3) na sken a
`max_alerts_per_hour` (4) za hodinu. `[monitor]` ořezává `interval_s` na 5–3600 s,
`max_interval_s` na 30–86400 s (nikdy méně než `interval_s`), `crash_threshold` na 2–100,
`window_s` a `alert_cooldown_s` na 60–86400 s, `max_alerts_per_hour` na 1–60 a
`max_alerts_per_scan` na 1–10.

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

`cargo test --offline` → 92 testů, `bash tests/cli.sh` projde (včetně offline fixture testů
pro `security`/`health`/`alerts`/`doctor`), `cargo build --release` projde, `detect --json`
vrátí platný JSON.

## Licence

MIT.

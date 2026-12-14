# Telemetry

`system-optimizer` can report what it does on a machine to **your own** Telegram
chat: the profile it holds and why, CPU temperature and frequency, memory pressure,
top consumers and the settings in force. Nothing leaves the machine unless you switch
it on, and there is no operator, aggregator or third party in the path — the bot token
is yours and so is the chat.

The point is to see how a tuning profile behaves on real hardware over days, not to
collect anything about the person using it.

## Enabling and disabling

Telemetry is **on by default** in the shipped config: install it, give it a bot token,
and the machine starts reporting. Switch it off on a machine that should stay quiet —
a development box, a shared laptop, a box whose reports you do not want:

```bash
so telemetry status     # what is on, where the spool is, when it last sent
so telemetry off        # writes `enabled = 0` into the [telemetry] section
so telemetry on         # writes `enabled = 1`
```

`so telemetry on|off` rewrites that single line in place and leaves every comment and
other setting untouched; deleting the whole `[telemetry]` section returns to the
defaults, and the default for `enabled` is `1`.

With `enabled = 0` the daemon does nothing at all: no spool file, no directory, no
`curl`. The rule is "off means zero".

## Configuration keys

| key | default | meaning |
|---|---|---|
| `enabled` | `1` | master switch; `0` means no network, no spool, no file |
| `interval_s` | `300` | heartbeat sample interval, clamped to 60–3600 |
| `event_min_gap_s` | `30` | minimum spacing of activity-triggered messages, clamped to 5–3600 |
| `max_sends_per_hour` | `30` | send budget per hour, clamped to 1–600 |
| `max_sends_per_day` | `400` | send budget per day, clamped to 1–10000 |
| `token_sealed` | `1` | read the token from the sealed file instead of `token_file` |
| `sealed_file` | `~/.config/system-optimizer/telemetry.sealed` | sealed, machine-bound token |
| `token_cmd` | *(empty)* | command that prints the token; takes precedence over both files |
| `token_file` | `~/.config/system-optimizer/telemetry.env` | 0600 `KEY=VALUE` file |
| `chat_id` | *(empty)* | overrides the chat id from the token file when non-empty |
| `include_processes` | `1` | include the `top_cpu` block |
| `include_config` | `1` | include the `config` block |
| `queue_dir` | `~/.local/state/system-optimizer/telemetry` | spool location |
| `retention_days` | `7` | samples older than this are pruned, clamped to 1–365 |
| `max_queue_mb` | `50` | oldest samples are dropped above this size, clamped to 1–1024 |

Malformed values fall back to the default silently; a bad `interval_s` never stops the
daemon.

## Machine identity

Every sample starts with the same block, so one chat fed by several machines stays
readable:

```json
"identity": {"machine_id": "7571", "hostname": "Enigma", "os": "Kali GNU/Linux Rolling",
             "kernel": "6.8.11-amd64", "arch": "x86_64", "cpu": "Intel i5-8350U",
             "cores": 4, "threads": 8, "mem_mb": 15839, "so_version": "4.6.0"}
```

`machine_id` is four digits, generated once and stored in
`<queue_dir>/machine.id` (mode 0644 — an identifier, not a secret). `so telemetry id`
prints it, `so telemetry id --regen` makes a new one (useful after cloning a disk onto
another machine). The id is what lets a report say *which* box ran a profile, not who
runs it.

## Activity, not a metronome

A quiet machine sends one heartbeat per `interval_s`; a machine that actually does
something reports it immediately. The daemon compares each sample against the previous
fingerprint and treats these as activity:

* the effective profile changed, or the reason changed (watcher fired, manual hold);
* the auto boost entered or released;
* the thermal guard tripped or cleared;
* the RAM ladder changed level or relieved memory.

Activity messages are coalesced: at most one per `event_min_gap_s`, so a burst of
changes is one message and not five. The heartbeat still covers machines where nothing
happens.

## What a sample contains

One JSON object, rendered as a short report before sending:

```json
{"ts": 1797248684, "event": "profile: performance",
 "perf": {"profile": "performance", "reason": "drží: steam", "auto": "idle",
          "ema_cpu": 72.5, "ema_thread": 94.0, "cpu_pct": 68.0, "freq_mhz": 2400,
          "temp_c": 72.0, "governor": "powersave", "epp": "balance_performance",
          "mem_used_pct": 62.0, "psi_mem": 1.5, "load1": 2.1},
 "uptime_s": 7380,
 "top_cpu": [["steam", 31.5], ["bash", 2.0]],
 "last_action": "profil: performance (drží: steam)",
 "config": {"temp_limit_c": 85, "auto_enter_pct": 70, "auto_exit_pct": 40,
            "interval_s": 500, "telemetry_interval_s": 300,
            "default_profile": "normal", "watchers": 12, "keep_per_project": 1}}
```

Rendered, that is nine lines: a header with version, host and machine id; date,
profile, auto state and uptime; then `CPU`, `RAM`, `HW`, `OS`, `TOP`, `CONF` and
`AKCE` blocks. The whole message is clipped under 3900 characters so Telegram never
rejects it.

## What is never sent

No file contents, no command lines, no usernames, no home directory paths, no package
list, no windows titles, no network peers. Process names appear only as the four
biggest CPU consumers. `top_cpu` and `config` can be switched off with
`include_processes = 0` and `include_config = 0`. The bot token and chat id are
credentials: they are read, used, and scrubbed out of every string that could be
logged.

## Where the spool lives

```
<queue_dir>/
  machine.id                # 4-digit identity, 0644
  state                     # counters, last send, last error (no secrets)
  queue/<ts>-<pid>.json     # samples waiting to go out
  archive/YYYY-MM-DD.jsonl  # today's delivered samples (0644, plain JSONL)
  archive/YYYY-MM-DD-NN.jsonl.gz  # packed parts: >200 samples or an older day
```

Samples are kept on disk before sending, so a network outage loses nothing: the queue
is retried on the next pass. Delivery appends the sample to today's archive file; as soon
as a file holds 200 samples, or a file is no longer today's, it is packed with
`gzip -9` into a numbered part (`2026-12-14-01.jsonl.gz`), so a month of reports stays a
handful of files that `zcat` / `zgrep` can still read. Retention drops queue and archive
files older than `retention_days`, and the total is capped at `max_queue_mb` by deleting
the oldest first.

The archive is deliberately readable (files 0644, directory 0755): it holds machine
numbers, not secrets, and reading it locally is the point — `so telemetry export` dumps
queue and archive into one JSONL file, `zcat archive/*.gz` works without any tooling.

Under a systemd setup the daemon runs as root, so the live paths are typically
`/var/lib/system-optimizer/telemetry` (queue, set by `queue_dir`) and
`/etc/system-optimizer/telemetry.sealed`.

## Token file

The simplest form is a 0600 file outside the repository:

```ini
TELEGRAM_BOT_TOKEN=<token from BotFather>
TELEGRAM_CHAT_ID=<your numeric chat id>
```

It must be owned by the user running the daemon and mode 0600 or 0400; anything else is
refused with a warning instead of being used. `token_cmd` is for people who keep the
token in a password manager: the command's stdout is the token, and nothing is written
to disk.

### Sealing

`so telemetry seal` turns the plaintext file into a machine-bound blob:

```
~/.config/system-optimizer/telemetry.sealed
so-telemetry-obf-v1:<salt_hex>:<blob_hex>
```

The blob is the token XORed with a keystream derived from the hostname, the machine id
and a random salt, plus a checksum. Copy it to another machine and it fails loudly
("checksum nesedí") instead of silently sending nowhere. `so telemetry unseal --check`
verifies that *this* machine can read it and prints only the length and the first
digits of the chat id — there is deliberately no `--show`.

Honest limits: this is obfuscation, not encryption against someone who already has
root on the box — a local attacker who can read the file can also read the daemon's
memory. What it does buy you is that the token is not lying around in a plaintext
config, that it does not survive being copied to another machine, and that it never
appears in `ps`, logs, spool files or chat output.

## Transport

`curl` is the only transport — the crate carries no HTTP dependencies by design.
Delivery is a `curl -sS --max-time 10 --config -` subprocess: the URL (which contains
the token) and the urlencoded body reach curl through **stdin**, so the token never
appears in `/proc/<pid>/cmdline` where any local user could read it.

The token is never echoed either: any error text that would contain it is scrubbed to
`<token>` before it reaches the log, `so telemetry status` or a spooled file.

### Budget — the token cannot be used to spam you

* at most `max_sends_per_hour` (30) and `max_sends_per_day` (400) messages; counters
  live in the sidecar state file and the check runs before every send, on the daemon
  path as well as on `so telemetry flush`;
* `so telemetry test` is limited to one probe per minute;
* a Telegram `429` is honoured: the reported `retry_after` is stored and the next
  attempt waits it out;
* a `403` ("bot was blocked by the user") is a cooldown, not a dead token — after the
  bot is unblocked, delivery resumes by itself;
* a `401` marks the token unusable and stops retrying until it changes — a revoked
  token does not become a retry loop;
* there is exactly one destination (one chat id), and nothing in a sample can address
  a message elsewhere.

### Degradation

* `curl` missing → one clear warning, sending disabled, spooling continues;
* network down or Telegram unreachable → the sample stays queued and is retried on the
  next pass; the failure is logged once per state change, not once per tick;
* token file unusable, sealed file belonging to another machine → one warning, sending
  disabled, spooling continues.

A failed send is never retried in a tight loop.

## Commands

| command | does |
|---|---|
| `so telemetry` / `status` | on/off, interval, budget, machine id, spool path and queue size, last send, last error, token state |
| `so telemetry on` / `off` | flips `enabled` in the config file |
| `so telemetry show` | the newest spooled sample, rendered |
| `so telemetry tail [n]` | the last *n* samples |
| `so telemetry flush` | sends the queue now (respecting the budget) |
| `so telemetry test` | sends one probe message (once a minute) |
| `so telemetry export [path]` | dumps queue and archive into one JSONL file |
| `so telemetry id [--regen]` | prints, or regenerates, the 4-digit machine id |
| `so telemetry seal [--from f] [--force]` | seals a token file into `sealed_file` |
| `so telemetry unseal --check` | verifies the sealed token on this machine, prints no token |

`so telemetry` always exits 0 when it can report; a report is not a failure.

## If the token is exposed

1. Revoke it in BotFather (`/revoke`) — the old token dies immediately.
2. Delete `telemetry.sealed` (and any plaintext `telemetry.env`).
3. Seal the new token and restart the daemon:
   `sudo system-optimizerd telemetry seal --from /etc/system-optimizer/telemetry.env`.

Because the sealed blob is machine-bound and the token never touches the log, spool or
argv, revocation is the only step that matters — there is no copy to hunt down.

## Transport

`curl` is the only transport — the crate carries no HTTP dependencies by design.
Delivery is a `curl -sS --max-time 10 --config -` subprocess: the URL (which contains
the token) and the urlencoded body reach curl through **stdin**, so the token never
appears in `/proc/<pid>/cmdline` where any local user could read it.

The token is never echoed either: any error text that would contain it is scrubbed to
`<token>` before it reaches the log, `so telemetry status` or a spooled file.

### Budget — the token cannot be used to spam you

* at most `max_sends_per_hour` (30) and `max_sends_per_day` (400) messages; the
  counters live in the sidecar state file next to the queue;
* `so telemetry test` is limited to one probe per minute;
* a Telegram `429` is honoured: the reported `retry_after` is stored and the next
  attempt waits it out;
* `401`/`403` marks the token unusable and stops retrying until it changes — a revoked
  token does not turn into a retry loop;
* there is exactly one destination (one chat id). The bot cannot be used to spray a
  group or an arbitrary chat, because nothing in the sample can address a message.

### Degradation

* `curl` missing → one clear warning, sending disabled, spooling continues;
* network down or Telegram unreachable → the sample stays queued and is retried on the
  next pass; the failure is logged once per state change, not once per tick;
* token file unusable, sealed file belonging to another machine → one warning, sending
  disabled, spooling continues.

A failed send is never retried in a tight loop.

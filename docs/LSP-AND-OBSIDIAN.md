# LSP wing and Obsidian wing

Both wings follow the same rule as the MCP wing: **they only exist to stop
waste, never to change what the user is working on.** They activate themselves
when their subject is detected; with nothing to do they are silent.

## LSP wing (`so lsp`)

A language server is expensive (rust-analyzer routinely 300 MB – 2 GB) and
easily forgotten: closing a project or crashing an editor leaves it running.
The wing scans `/proc` for the configured patterns, groups them by **server
type and project** (`/proc/<pid>/cwd`), and reports RSS per project.

| policy | what it does |
|---|---|
| `orphans` (default) | terminates a server only when its ancestor chain no longer contains a live editor/agent (`owners`: opencode, code, zed, nvim, idea, …) |
| `duplicates` (opt-in) | additionally terminates idle extras above `keep_per_project`, where idle = CPU delta since the previous scan |

A wrapper and its child (`npx` → `sh` → `node`) count as one server. A live
server is never killed: ownership is checked against the whole ancestor chain,
not just the parent.

```
so lsp            # servers, projects, RSS, orphans, last cleanup
so lsp now        # run the decision now
so lsp on|off     # runtime switch (until reload)
```

`status.json.lsp` carries the same data including the top projects.

## Obsidian wing (`so obsidian`)

Obsidian is an Electron app: it is heavy and it competes with the game or the
compiler whenever it is in the background. The wing does **not** kill it and
does **not** trim its working set — a renderer that has to be re-read from disk
stutters the UI. It only changes scheduling:

| situation | action |
|---|---|
| in the background and idle for `idle_scans` scans | nice set to `nice` (default 10) |
| in the foreground, or used CPU since the last scan | original nice restored |
| focus cannot be determined (Wayland without xdotool/xprop) | nothing happens |

Foreground is read from `xdotool getactivewindow getwindowpid`, falling back to
`xprop -root _NET_ACTIVE_WINDOW` + `_NET_WM_PID`. Original nice values are
remembered per PID and restored on `so obsidian restore`, `so obsidian off` and
daemon shutdown, so a stop never leaves Obsidian throttled.

```
so obsidian           # running?, RSS, background state, adjusted processes
so obsidian on|off    # switch (off also restores priorities)
so obsidian restore   # put every adjusted process back
so obsidian now       # evaluate immediately
```

`status.json.obsidian` reports `detected`, `processes`, `rss_mb`,
`background`, `adjusted` and the target nice.

## Configuration

```ini
[lsp]
enabled = 1
policy = orphans
interval_s = 60
keep_per_project = 1
idle_ticks_max = 100
patterns = rust-analyzer, clangd, tsserver, …
owners = opencode, code-insiders, codium, cursor, zed, nvim, …

[obsidian]
enabled = 1
interval_s = 10
nice = 10
idle_ticks_max = 100
idle_scans = 2
pattern = obsidian
```

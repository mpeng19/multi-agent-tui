# agentdeck

A fast popup TUI for managing coding-agent harnesses — **Claude Code**, **Codex**, **PI** (and any
custom command) — both *across* instances and *inside* one: every session is shown as a tree of
`agent → turn → tool call`, with subagents nested under the tool call that spawned them.

```
 agentdeck  2 live instances · 114 sessions (3 active) · $57 last 24h                       daemon ●
┌ agents ────────────────────────────────────────────┐┌ preview ─────────────────────────────────────┐
│▾ ● #2 claude Multi-agent popup TUI      $14.28 9s  ││instance #2 claude  live                       │
│  ▾ ◆ main                    122 tools · 35.8M · $39││command    claude --session-id 7f4c…           │
│    ▸ › Ok the goal of this is to…    6 tools · 7m22s││state      working · running Bash              │
│    ▾ › it should work for pdf…      18 tools · 18m40s││tokens     in 252  cache r 34.0M  w 1.5M  out …│
│        ✓ Bash: cargo build 2>&1 | tail          2s  ││cost       $39.99                              │
│        ✓ Agent: Write LaTeX→Unicode math converter  ││                                               │
│          ↳ Write LaTeX→Unicode math…  31 tools · $4 ││last prompt                                    │
│  ○ #1 custom /tmp                              now  ││  it should work for pdf …                     │
│▸ · codex  Fix flaky integration test    $0.42 2h ago││── screen ─────────────────────────────────────│
└────────────────────────────────────────────────────┘└───────────────────────────────────────────────┘
 enter attach/open  n new  r resume  x kill  space toggle  f filter  / search  ? help  q quit
```

## Features

- **Multi-harness**: reads Claude Code (`~/.claude/projects`), Codex (`~/.codex/sessions`) and PI
  (`~/.pi/agent/sessions`) transcripts. Adding a harness is one parser module.
- **Managed instances**: launch harnesses from the deck (`n`) or the CLI (`agentdeck new claude`).
  They run in PTYs owned by a small daemon, so they keep running when the popup closes.
- **Attach in-TUI**: `enter` on a live instance opens the harness in an overlay box (75% of the
  deck) — type into it like a normal terminal, scroll its history with the wheel or
  Shift+PgUp/PgDn, `esc` or a click outside closes it, `Ctrl-\` promotes it to full screen
  (and `Ctrl-\` there returns to the deck). `attach_mode = "full"` skips the overlay.
- **Preview before you click**: selecting anything shows a summary — state (working / waiting
  for input), model, cwd, duration, turns, tool calls, tokens (input / cache read / cache write /
  output), cost, last prompt, last reply — plus a live peek at the instance's screen.
- **Tree**: instance/session → agent → turn → tool call; subagents nest under the `Agent` call
  that spawned them, with their own usage and cost rolled up.
- **Batches**: headless runs (Claude Agent SDK, `claude -p`, `codex exec`) launched by one script
  are folded into a single `⚙ claude·sdk-py ×37` row — expand it to see each run and its tree.
  Grouping is by harness + entrypoint + prompt template, split at gaps of more than an hour.
- **Persistent records**: a SQLite database (`~/Library/Application Support/agentdeck/agentdeck.db`
  on macOS, `~/.local/share/agentdeck` on Linux) keeps a shortened record of every session:
  cost, token usage by category, turns, tool calls, subagents, title, cwd, timestamps.
  `agentdeck stats` aggregates it; `agentdeck sessions` lists it.
- **Fast**: Rust, incremental parsing (only changed transcripts are re-read, ~1 ms per MB),
  cached summaries for an instant first paint, background threads for everything I/O.

## Install

Prebuilt binaries for macOS (Apple Silicon / Intel) and Linux (x86_64 / arm64) are on the
[releases page](https://github.com/mpeng19/multi-agent-tui/releases): download the tarball for
your platform and put `agentdeck` somewhere on your `PATH`.

From source (Rust 1.85+):

```sh
cargo install --git https://github.com/mpeng19/multi-agent-tui --locked
# or, from a checkout:
make install          # cargo install --path . --locked
```

`agentdeck --version` prints the release version (plus the git describe when built from a checkout).

## Use

```sh
agentdeck                 # open the deck
agentdeck popup           # inside tmux: open as a display-popup (else same as above)
agentdeck new claude      # launch Claude Code in the current dir, managed by the daemon
agentdeck new codex --cwd ~/proj -- --model gpt-5-codex
agentdeck new custom -- -c 'htop'
agentdeck ls              # managed instances
agentdeck kill 2          # SIGHUP an instance (--force for SIGKILL)
agentdeck sessions -n 20  # recent sessions across all harnesses
agentdeck show 7f4c603c   # print the agent tree of one session
agentdeck stats --days 7  # tokens + cost per harness
agentdeck daemon --stop   # stop the daemon (terminates managed instances)
agentdeck daemon --restart # replace a daemon left over from an older build
```

### tmux popup binding

```tmux
bind-key a display-popup -E -w 92% -h 88% -d '#{pane_current_path}' "agentdeck tui"
```

or simply bind `agentdeck popup`. The deck is a regular full-screen TUI, so it also works in a
split, a floating window in Zellij/WezTerm, or a plain terminal tab.

### Keys

| key | action |
|---|---|
| `j/k` `↑/↓` | move |
| `h/l` `←/→` | collapse / expand (`h` on a leaf jumps to its parent) |
| `space` | toggle node |
| `enter` | attach to a live instance · resume an external session in a new instance · open node |
| `E` / `C` | expand / collapse the whole subtree |
| `n` | launch a new instance (harness, cwd, extra args) |
| `r` | resume the selected session in a new instance (`claude --resume`, `codex resume`, `pi --session`) |
| `x` / `X` | live instance: terminate (SIGHUP) / SIGKILL · exited instance, session or batch: **delete the transcript(s) from disk** — always asks for `y` |
| `d` | forget an exited instance without touching its transcript |
| `f` | cycle harness filter · `a` show all sessions · `/` search |
| `J/K` `PgUp/PgDn` | scroll the preview pane |
| `m` | toggle Markdown rendering of prompts/replies in the preview |
| `R` | rescan transcripts |
| `esc` / click outside | close the attach overlay |
| `Ctrl-\` | overlay → full screen · full screen → back to the deck (configurable) |
| wheel, `Shift+PgUp/PgDn` | scroll the attached terminal's history (any key returns to live) |
| `q` / `Q` | quit (instances keep running) / quit and stop the daemon |

Mouse: click selects, double-click opens/attaches, wheel scrolls.

## Configuration

`~/.config/agentdeck/config.toml` (all keys optional):

```toml
recent_limit = 60          # sessions shown in the deck (a shows all)
markdown = true            # render prompts/replies as Markdown in the preview (m toggles)
attach_mode = "overlay"    # what enter opens for a live instance: "overlay" or "full"
live_window_secs = 120     # a transcript touched within this window counts as active
detach_key = "ctrl-\\"     # or "ctrl-]", "ctrl-q", "f12", ...
scrollback = 5000

[claude]
command = "claude"
args = []                  # e.g. ["--model", "opus"]
session_roots = []         # extra transcript dirs to scan

[codex]
command = "codex"

[pi]
command = "pi"

[custom]
command = "/bin/zsh"

# Per-model prices in USD per 1M tokens (override or add models)
[pricing."claude-opus-5"]
input = 5.0
output = 25.0
cache_read = 0.5           # defaults to 10% of input
cache_write = 6.25         # defaults to 125% of input
```

Environment: `AGENTDECK_SOCK` overrides the daemon socket path (`/tmp/agentdeck-$USER/default.sock`),
`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR` are honoured for transcript discovery.

## How it works

```
┌────────────┐  unix socket   ┌──────────────┐   pty    ┌──────────┐
│ agentdeck  │◀──────────────▶│   daemon     │◀────────▶│  claude  │
│ (popup TUI)│  attach/input  │ vt100 screens│          │  codex…  │
└─────┬──────┘  output/list   └──────────────┘          └────┬─────┘
      │ scan (1 s, stat-only; reparse on change)             │ writes
      ▼                                                      ▼
  SQLite records  ◀──────────────────────────  ~/.claude/projects/**.jsonl
                                               ~/.codex/sessions/**.jsonl
                                               ~/.pi/agent/sessions/**.jsonl
```

- The daemon outlives the deck. After upgrading agentdeck, the deck restarts an idle daemon
  from the old build by itself; if that daemon still has live instances it says so in the header
  and `Q` (or `agentdeck daemon --restart`) restarts it once you're ready to lose them.
- Instances launched through the deck are linked to their transcript deterministically where
  the harness allows it (Claude Code: `--session-id`), otherwise by cwd + start time.
- Costs are computed from the token counts with a built-in price table (Anthropic first-party
  rates incl. cache read/write multipliers; OpenAI rates for Codex). PI records its own cost,
  which is used as-is. Unknown models show a `?` and can be added in the config.
- Sessions that were *not* started through the deck are still listed with their full tree and
  usage; they just can't be attached (use `r` to resume them in a managed instance).

## Development

```sh
make check      # fmt-check + clippy -D warnings + tests + release build (what CI runs)
make fmt        # rustfmt (max_width 140, see rustfmt.toml)
make lint
make test
```

Releases: push a `v*` tag; the release workflow builds the four platform tarballs, attaches them
(with sha256 sums) to a GitHub release and generates the notes from the commits.

## Layout

```
src/main.rs        CLI + TUI event loop
src/app.rs         deck state, tree rows, key/mouse handling
src/ui.rs          rendering (tree, preview, popups, attached terminal)
src/term.rs        vt100 → ratatui rendering, key encoding for the PTY
src/scan.rs        transcript discovery + incremental parsing thread
src/harness/       per-harness adapters: claude.rs, codex.rs, pi.rs
src/daemon/        PTY-hosting daemon + wire protocol
src/store.rs       SQLite persistence
src/pricing.rs     model price table
src/model.rs       shared data model
```

## License

MIT — see [LICENSE](LICENSE).

# agentdeck

A fast popup TUI for managing coding-agent harnesses — **Claude Code**, **Codex**, **PI** (and any
custom command) — both *across* instances and *inside* one: every session is shown as a tree of
`agent → turn → tool call`, with subagents nested under the tool call that spawned them.

![agentdeck — instances and sessions on the left, live preview with usage, cost and the last exchange on the right](imgs/example.png)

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

## Development

```sh
make check      # fmt-check + clippy -D warnings + tests + release build (what CI runs)
make fmt        # rustfmt (max_width 140, see rustfmt.toml)
make lint
make test
```

Releases: push a `v*` tag; the release workflow builds the four platform tarballs, attaches them
(with sha256 sums) to a GitHub release and generates the notes from the commits.

## License

MIT — see [LICENSE](LICENSE).

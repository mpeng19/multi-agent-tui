mod app;
mod client;
mod config;
mod daemon;
mod harness;
mod md;
mod model;
mod pricing;
mod scan;
mod store;
mod term;
mod ui;

use anyhow::{Context, Result};
use app::{App, AppEvent};
use clap::{Parser, Subcommand};
use client::DaemonClient;
use config::Config;
use daemon::proto::{Event, Request};
use model::*;
use std::sync::mpsc;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "agentdeck", version = env!("AGENTDECK_VERSION"), about = "Popup TUI for managing coding-agent harnesses (Claude Code, Codex, PI) and their agent trees")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the deck TUI (default).
    Tui,
    /// Open the deck as a tmux popup when inside tmux, otherwise like `tui`.
    Popup {
        /// Popup width, e.g. 90%
        #[arg(long, default_value = "92%")]
        width: String,
        /// Popup height, e.g. 85%
        #[arg(long, default_value = "88%")]
        height: String,
    },
    /// Run the PTY-hosting daemon in the foreground (normally auto-started).
    Daemon {
        /// Ask a running daemon to shut down (terminates managed instances).
        #[arg(long)]
        stop: bool,
        /// Stop the running daemon (if any) and start one from this binary.
        #[arg(long)]
        restart: bool,
    },
    /// Launch a new harness instance in the daemon (claude | codex | pi | custom).
    New {
        harness: String,
        /// Working directory (default: current directory)
        #[arg(long)]
        cwd: Option<String>,
        /// Attach to it right away
        #[arg(short, long)]
        attach: bool,
        /// Extra arguments passed to the harness
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List managed instances.
    Ls,
    /// Terminate a managed instance (SIGHUP; --force for SIGKILL).
    Kill {
        id: u32,
        #[arg(long)]
        force: bool,
    },
    /// List discovered sessions (all harnesses), most recent first.
    Sessions {
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: usize,
        /// Re-parse everything instead of using the cache
        #[arg(long)]
        fresh: bool,
    },
    /// Show the agent tree of one session (by id prefix or path).
    Show { session: String },
    /// Aggregate token/cost stats from the persisted records.
    Stats {
        #[arg(long, default_value_t = 30)]
        days: i64,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load();
    match cli.cmd {
        None | Some(Cmd::Tui) => run_tui(cfg),
        Some(Cmd::Popup { width, height }) => run_popup(cfg, &width, &height),
        Some(Cmd::Daemon { stop, restart }) => {
            if restart {
                cmd_daemon_restart()
            } else if stop {
                let _ = DaemonClient::oneshot(&Request::Shutdown, |_| true);
                println!("shutdown sent");
                Ok(())
            } else {
                daemon::run(&cfg)
            }
        }
        Some(Cmd::New { harness, cwd, attach, args }) => cmd_new(&cfg, &harness, cwd, attach, args),
        Some(Cmd::Ls) => cmd_ls(),
        Some(Cmd::Kill { id, force }) => {
            DaemonClient::oneshot(&Request::Kill { id, force }, |_| true).map(|_| ()).or_else(|_| Ok::<(), anyhow::Error>(()))?;
            println!("signal sent to #{id}");
            Ok(())
        }
        Some(Cmd::Sessions { limit, fresh }) => cmd_sessions(&cfg, limit, fresh),
        Some(Cmd::Show { session }) => cmd_show(&cfg, &session),
        Some(Cmd::Stats { days }) => cmd_stats(days),
    }
}

// ---------------------------------------------------------------------------
// TUI
// ---------------------------------------------------------------------------

fn run_popup(cfg: Config, width: &str, height: &str) -> Result<()> {
    if std::env::var("TMUX").is_ok() && std::env::var("AGENTDECK_IN_POPUP").is_err() {
        let exe = std::env::current_exe()?;
        let cwd = std::env::current_dir()?;
        let status = std::process::Command::new("tmux")
            .args(["display-popup", "-E", "-w", width, "-h", height, "-d", &cwd.to_string_lossy()])
            .arg(format!("AGENTDECK_IN_POPUP=1 {} tui", shell_quote(&exe.to_string_lossy())))
            .status()
            .context("run tmux display-popup")?;
        if !status.success() {
            anyhow::bail!("tmux display-popup failed");
        }
        return Ok(());
    }
    run_tui(cfg)
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn run_tui(cfg: Config) -> Result<()> {
    use crossterm::event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
    use ratatui::backend::CrosstermBackend;
    use ratatui::Terminal;

    let (tx, rx) = mpsc::channel::<AppEvent>();
    let (daemon, daemon_error, daemon_info) = app::connect_daemon(&tx);
    let scan_tx = scan::start(cfg.clone(), tx.clone(), AppEvent::Scan);

    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let size = terminal.size()?;

    // Restore the terminal on panic so the shell isn't left in raw mode.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = crossterm::execute!(std::io::stdout(), LeaveAlternateScreen, DisableMouseCapture, DisableBracketedPaste);
        default_hook(info);
    }));

    {
        let tx = tx.clone();
        std::thread::Builder::new().name("input".into()).spawn(move || {
            while let Ok(ev) = crossterm::event::read() {
                if tx.send(AppEvent::Input(ev)).is_err() {
                    break;
                }
            }
        })?;
    }
    {
        let tx = tx.clone();
        std::thread::Builder::new().name("tick".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            if tx.send(AppEvent::Tick).is_err() {
                break;
            }
        })?;
    }

    let mut app = App::new(cfg, scan_tx, tx.clone(), daemon, daemon_error, (size.width, size.height));
    app.apply_daemon_info(daemon_info);
    if let Some(id) = std::env::var("AGENTDECK_ATTACH").ok().and_then(|v| v.parse::<u32>().ok()) {
        app.attach_when_listed = Some(id);
    }
    let result = (|| -> Result<()> {
        loop {
            terminal.draw(|f| ui::draw(f, &mut app))?;
            let ev = rx.recv().context("event channel closed")?;
            app.handle(ev);
            // Coalesce bursts (PTY output, key repeat) into one frame.
            let mut n = 0;
            while let Ok(ev) = rx.try_recv() {
                app.handle(ev);
                n += 1;
                if n > 500 {
                    break;
                }
            }
            if app.should_quit {
                break;
            }
        }
        Ok(())
    })();

    if let Some(a) = app.attached.take() {
        let _ = app.daemon.as_ref().map(|d| d.send(&Request::Detach { id: a.id }));
    }
    disable_raw_mode()?;
    crossterm::execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture, DisableBracketedPaste)?;
    terminal.show_cursor()?;
    result
}

// ---------------------------------------------------------------------------
// CLI commands
// ---------------------------------------------------------------------------

fn cmd_new(cfg: &Config, harness: &str, cwd: Option<String>, attach: bool, args: Vec<String>) -> Result<()> {
    let kind = HarnessKind::parse(harness).ok_or_else(|| anyhow::anyhow!("unknown harness {harness} (claude | codex | pi | custom)"))?;
    let (command, hargs, hint) = harness::launch_command(cfg, kind, &args);
    let cwd = cwd
        .map(|c| app::expand_tilde(&c))
        .unwrap_or_else(|| std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default());
    let (cols, rows) = crossterm::terminal::size().unwrap_or((120, 40));
    let events = DaemonClient::oneshot(
        &Request::Spawn { harness: kind, command, args: hargs, cwd, session_hint: hint, rows: rows.saturating_sub(1), cols, name: None },
        |e| matches!(e, Event::Spawned { .. } | Event::Error { .. }),
    )?;
    for e in events {
        match e {
            Event::Spawned { id } => {
                println!("spawned instance #{id}");
                if attach {
                    let mut cfg = cfg.clone();
                    cfg.recent_limit = cfg.recent_limit.max(1);
                    // Open the deck and attach immediately.
                    std::env::set_var("AGENTDECK_ATTACH", id.to_string());
                    return run_tui(cfg);
                }
            }
            Event::Error { msg } => anyhow::bail!("{msg}"),
            _ => {}
        }
    }
    Ok(())
}

fn cmd_daemon_restart() -> Result<()> {
    let (tx, _rx) = mpsc::channel::<AppEvent>();
    match DaemonClient::connect(tx, AppEvent::Daemon, AppEvent::DaemonClosed) {
        Ok((client, info)) => {
            let live = info.instances.iter().filter(|i| i.alive).count();
            client.shutdown_and_wait()?;
            println!(
                "stopped daemon {} (pid {}, {live} live instance{} terminated)",
                info.version,
                info.pid,
                if live == 1 { "" } else { "s" }
            );
        }
        Err(e) => {
            println!("could not talk to the running daemon ({e:#}); forcing it to stop");
            DaemonClient::force_shutdown()?;
        }
    }
    daemon::ensure_running()?;
    println!("started daemon {}", daemon::proto::BUILD_VERSION);
    Ok(())
}

fn cmd_ls() -> Result<()> {
    let events = DaemonClient::oneshot(&Request::List, |e| matches!(e, Event::Instances(_)))?;
    for e in events {
        if let Event::Instances(list) = e {
            if list.is_empty() {
                println!("no managed instances");
            }
            println!("{:<4} {:<7} {:<7} {:<8} {:<10} {:<36} CWD", "ID", "HARNESS", "STATE", "PID", "STARTED", "SESSION");
            for i in list {
                println!(
                    "{:<4} {:<7} {:<7} {:<8} {:<10} {:<36} {}",
                    i.id,
                    i.harness.label(),
                    if i.alive { "live" } else { "exited" },
                    i.pid.map(|p| p.to_string()).unwrap_or("-".into()),
                    fmt_ago(chrono::DateTime::from_timestamp(i.spawned_at, 0).unwrap_or(chrono::Utc::now())),
                    i.session_hint.as_deref().unwrap_or("-"),
                    fmt_path(&i.cwd, 50)
                );
            }
        }
    }
    Ok(())
}

fn refresh_all(cfg: &Config, fresh: bool) -> Result<Vec<SessionSummary>> {
    let store = store::Store::open_default()?;
    let mut found = harness::discover_all(cfg);
    found.sort_by_key(|a| std::cmp::Reverse(a.mtime));
    let mut out = Vec::with_capacity(found.len());
    for d in found {
        if !fresh {
            if let Some(cached) = store.session_by_path(&d.path)? {
                if cached.file_size == d.size && cached.file_mtime == d.mtime {
                    out.push(cached);
                    continue;
                }
            }
        }
        match harness::parse(d.kind, &d.path) {
            Ok(mut p) => {
                p.summary.file_size = d.size;
                p.summary.file_mtime = d.mtime;
                store.upsert_session(&p.summary)?;
                out.push(p.summary);
            }
            Err(e) => eprintln!("warn: {}: {e}", d.path.display()),
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
    Ok(out)
}

fn cmd_sessions(cfg: &Config, limit: usize, fresh: bool) -> Result<()> {
    let t0 = std::time::Instant::now();
    let all = refresh_all(cfg, fresh)?;
    println!(
        "{:<8} {:<7} {:<10} {:<9} {:>5} {:>5} {:>4} {:>7} {:>7} {:>7} {:>7} {:>8}  {:<28} TITLE",
        "ID", "HARNESS", "LAST", "STATE", "TURNS", "TOOLS", "SUB", "IN", "CACHE_R", "CACHE_W", "OUT", "COST", "CWD"
    );
    for s in all.iter().take(limit) {
        let state = match &s.state {
            SessionState::Working { tool: Some(t) } => format!("run:{}", truncate(t, 4)),
            SessionState::Working { tool: None } => "running".into(),
            SessionState::WaitingForUser => "waiting".into(),
            SessionState::Unknown => "-".into(),
        };
        println!(
            "{:<8} {:<7} {:<10} {:<9} {:>5} {:>5} {:>4} {:>7} {:>7} {:>7} {:>7} {:>8}  {:<28} {}",
            short_id(&s.id),
            s.harness.label(),
            s.last_activity.map(fmt_ago).unwrap_or("-".into()),
            state,
            s.turns,
            s.tool_calls,
            s.subagents,
            fmt_tokens(s.usage.input),
            fmt_tokens(s.usage.cache_read),
            fmt_tokens(s.usage.cache_write),
            fmt_tokens(s.usage.output),
            format!("{}{}", fmt_cost(s.cost_usd), if s.unpriced { "?" } else { "" }),
            fmt_path(&s.cwd, 28),
            truncate(&s.display_title(), 50)
        );
    }
    eprintln!("{} sessions in {:?}", all.len(), t0.elapsed());
    Ok(())
}

fn cmd_show(cfg: &Config, sel: &str) -> Result<()> {
    let all = refresh_all(cfg, false)?;
    let s = all
        .iter()
        .find(|s| s.id.starts_with(sel) || s.path.to_string_lossy() == sel)
        .ok_or_else(|| anyhow::anyhow!("no session matching {sel}"))?;
    let p = harness::parse(s.harness, &s.path)?;
    let root = p.root.expect("tree");
    println!("{} [{}] {}", s.display_title(), s.harness, s.path.display());
    println!(
        "cwd {}  model {}  cost {}  tokens in {} cr {} cw {} out {}",
        s.cwd,
        s.model.as_deref().unwrap_or("?"),
        fmt_cost(s.cost_usd),
        fmt_tokens(s.usage.input),
        fmt_tokens(s.usage.cache_read),
        fmt_tokens(s.usage.cache_write),
        fmt_tokens(s.usage.output)
    );
    print_agent(&root, 0);
    Ok(())
}

fn print_agent(a: &AgentNode, depth: usize) {
    let pad = "  ".repeat(depth);
    println!(
        "{pad}● {} [{}] {} tools, {} turns, {} {}",
        a.label,
        a.model.as_deref().unwrap_or("?"),
        a.tool_call_count(),
        a.turns.len(),
        fmt_tokens(a.usage.total()),
        fmt_cost(a.cost_usd)
    );
    for t in &a.turns {
        println!("{pad}  › {}", first_line(&t.prompt, 80));
        for tc in &t.tool_calls {
            let st = match (&tc.result, tc.is_error) {
                (None, _) => "…",
                (Some(_), true) => "✗",
                (Some(_), false) => "✓",
            };
            println!("{pad}    {st} {}: {}", tc.name, tc.summary);
            if let Some(c) = &tc.child_agent {
                print_agent(c, depth + 3);
            }
        }
    }
}

fn cmd_stats(days: i64) -> Result<()> {
    let store = store::Store::open_default()?;
    let since = chrono::Utc::now().timestamp() - days * 86_400;
    let rows = store.totals_since(since)?;
    println!("{:<8} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9}", "HARNESS", "COUNT", "IN", "CACHE_R", "CACHE_W", "OUT", "COST");
    let mut total = 0.0;
    for (h, n, u, c) in rows {
        total += c;
        println!(
            "{:<8} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9}",
            h,
            n,
            fmt_tokens(u.input),
            fmt_tokens(u.cache_read),
            fmt_tokens(u.cache_write),
            fmt_tokens(u.output),
            fmt_cost(c)
        );
    }
    println!("total cost (last {days}d): {}", fmt_cost(total));
    Ok(())
}

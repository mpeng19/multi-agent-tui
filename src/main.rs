mod config;
mod harness;
mod model;
mod pricing;
mod store;

use anyhow::Result;
use clap::{Parser, Subcommand};
use config::Config;
use model::*;

#[derive(Parser)]
#[command(name = "agentdeck", version, about = "Popup TUI for managing coding-agent harnesses and their agent trees")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// List discovered sessions (all harnesses), most recent first.
    Sessions {
        /// Max rows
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
        /// Only sessions active in the last N days
        #[arg(long, default_value_t = 30)]
        days: i64,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load();
    match cli.cmd {
        Some(Cmd::Sessions { limit, fresh }) => cmd_sessions(&cfg, limit, fresh),
        Some(Cmd::Show { session }) => cmd_show(&cfg, &session),
        Some(Cmd::Stats { days }) => cmd_stats(days),
        None => cmd_sessions(&cfg, 30, false),
    }
}

fn refresh_all(cfg: &Config, fresh: bool) -> Result<Vec<SessionSummary>> {
    let store = store::Store::open_default()?;
    let mut found = harness::discover_all(cfg);
    found.sort_by(|a, b| b.mtime.cmp(&a.mtime));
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
            Ok(p) => {
                store.upsert_session(&p.summary)?;
                out.push(p.summary);
            }
            Err(e) => eprintln!("warn: {}: {e}", d.path.display()),
        }
    }
    out.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
    Ok(out)
}

fn cmd_sessions(cfg: &Config, limit: usize, fresh: bool) -> Result<()> {
    let t0 = std::time::Instant::now();
    let all = refresh_all(cfg, fresh)?;
    println!("{:<8} {:<7} {:<10} {:<9} {:>5} {:>5} {:>4} {:>7} {:>7} {:>7} {:>7} {:>8}  {:<28} {}",
        "ID", "HARNESS", "LAST", "STATE", "TURNS", "TOOLS", "SUB", "IN", "CACHE_R", "CACHE_W", "OUT", "COST", "CWD", "TITLE");
    for s in all.iter().take(limit) {
        let state = match &s.state {
            SessionState::Working { tool: Some(t) } => format!("run:{}", truncate(t, 4)),
            SessionState::Working { tool: None } => "running".into(),
            SessionState::WaitingForUser => "waiting".into(),
            SessionState::Unknown => "-".into(),
        };
        println!("{:<8} {:<7} {:<10} {:<9} {:>5} {:>5} {:>4} {:>7} {:>7} {:>7} {:>7} {:>8}  {:<28} {}",
            short_id(&s.id), s.harness.label(),
            s.last_activity.map(fmt_ago).unwrap_or("-".into()),
            state, s.turns, s.tool_calls, s.subagents,
            fmt_tokens(s.usage.input), fmt_tokens(s.usage.cache_read), fmt_tokens(s.usage.cache_write), fmt_tokens(s.usage.output),
            format!("{}{}", fmt_cost(s.cost_usd), if s.unpriced { "?" } else { "" }),
            fmt_path(&s.cwd, 28), truncate(&s.display_title(), 50));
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
    println!("cwd {}  model {}  cost {}  tokens in {} cr {} cw {} out {}",
        s.cwd, s.model.as_deref().unwrap_or("?"), fmt_cost(s.cost_usd),
        fmt_tokens(s.usage.input), fmt_tokens(s.usage.cache_read), fmt_tokens(s.usage.cache_write), fmt_tokens(s.usage.output));
    print_agent(&root, 0);
    Ok(())
}

fn print_agent(a: &AgentNode, depth: usize) {
    let pad = "  ".repeat(depth);
    println!("{pad}● {} [{}] {} tools, {} turns, {} {}", a.label, a.model.as_deref().unwrap_or("?"), a.tool_call_count(), a.turns.len(), fmt_tokens(a.usage.total()), fmt_cost(a.cost_usd));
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
        println!("{:<8} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9}", h, n, fmt_tokens(u.input), fmt_tokens(u.cache_read), fmt_tokens(u.cache_write), fmt_tokens(u.output), fmt_cost(c));
    }
    println!("total cost (last {days}d): {}", fmt_cost(total));
    Ok(())
}

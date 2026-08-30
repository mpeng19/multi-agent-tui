//! Core data model shared by parsers, the store, the daemon and the UI.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Which harness produced a session / runs an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HarnessKind {
    Claude,
    Codex,
    Pi,
    /// Any other command launched through the deck; no transcript parsing.
    Custom,
}

impl HarnessKind {
    pub fn label(self) -> &'static str {
        match self {
            HarnessKind::Claude => "claude",
            HarnessKind::Codex => "codex",
            HarnessKind::Pi => "pi",
            HarnessKind::Custom => "custom",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "cc" => Some(HarnessKind::Claude),
            "codex" => Some(HarnessKind::Codex),
            "pi" => Some(HarnessKind::Pi),
            "custom" | "shell" | "sh" => Some(HarnessKind::Custom),
            _ => None,
        }
    }
}

impl std::fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Token usage. Semantics are normalised across providers:
/// `input` never includes cached tokens; `cache_read` / `cache_write` are separate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// Tokens that were cache-written with a 1h TTL (subset of `cache_write`, Anthropic only).
    pub cache_write_1h: u64,
}

impl Usage {
    pub fn add(&mut self, o: &Usage) {
        self.input += o.input;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.output += o.output;
        self.cache_write_1h += o.cache_write_1h;
    }
    pub fn total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.output
    }
    pub fn is_zero(&self) -> bool {
        self.total() == 0
    }
}

/// Coarse liveness of a session as inferred from its transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionState {
    /// The model is mid-turn: the last thing recorded is a tool call without a result,
    /// or an assistant message that has not finished.
    Working { tool: Option<String> },
    /// The last recorded item is a completed assistant turn; the harness is waiting for a prompt.
    WaitingForUser,
    /// Nothing decisive in the transcript.
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallNode {
    pub id: String,
    pub name: String,
    /// One-line human summary of the input (command, file path, ...).
    pub summary: String,
    /// Pretty-printed input, truncated.
    pub input: String,
    /// Result text, truncated. `None` while still running.
    pub result: Option<String>,
    pub is_error: bool,
    pub started: Option<DateTime<Utc>>,
    pub ended: Option<DateTime<Utc>>,
    /// Sub-agent spawned by this tool call (e.g. Claude Code `Agent`).
    pub child_agent: Option<Box<AgentNode>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub prompt: String,
    pub started: Option<DateTime<Utc>>,
    pub ended: Option<DateTime<Utc>>,
    pub tool_calls: Vec<ToolCallNode>,
    /// Last assistant text of the turn, truncated.
    pub assistant_text: String,
    pub usage: Usage,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentKind {
    Main,
    Sub,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentNode {
    pub id: String,
    pub kind: AgentKind,
    /// Display label (subagent description / agent type).
    pub label: String,
    pub agent_type: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
    pub cost_usd: f64,
    pub started: Option<DateTime<Utc>>,
    pub last_activity: Option<DateTime<Utc>>,
    pub turns: Vec<Turn>,
    pub state: SessionState,
}

impl AgentNode {
    pub fn tool_call_count(&self) -> usize {
        self.turns.iter().map(|t| t.tool_calls.len()).sum::<usize>()
    }
    /// Number of subagents (recursive).
    pub fn subagent_count(&self) -> usize {
        self.turns
            .iter()
            .flat_map(|t| t.tool_calls.iter())
            .filter_map(|tc| tc.child_agent.as_ref())
            .map(|a| 1 + a.subagent_count())
            .sum()
    }
    /// Usage including all subagents.
    pub fn usage_recursive(&self) -> (Usage, f64) {
        let mut u = self.usage;
        let mut c = self.cost_usd;
        for tc in self.turns.iter().flat_map(|t| t.tool_calls.iter()) {
            if let Some(a) = &tc.child_agent {
                let (su, sc) = a.usage_recursive();
                u.add(&su);
                c += sc;
            }
        }
        (u, c)
    }
}

/// Everything we know about one session transcript.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedSession {
    pub summary: SessionSummary,
    /// Root agent (the harness's main loop). `None` for summary-only loads.
    pub root: Option<AgentNode>,
}

/// The shortened, persisted record of a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub harness: HarnessKind,
    pub path: PathBuf,
    pub cwd: String,
    pub title: Option<String>,
    pub model: Option<String>,
    pub started: Option<DateTime<Utc>>,
    pub last_activity: Option<DateTime<Utc>>,
    pub usage: Usage,
    pub cost_usd: f64,
    /// `true` if some usage could not be priced (unknown model).
    pub unpriced: bool,
    pub turns: u32,
    pub messages: u32,
    pub tool_calls: u32,
    pub subagents: u32,
    pub last_prompt: Option<String>,
    pub last_assistant: Option<String>,
    pub state: SessionState,
    pub file_size: u64,
    pub file_mtime: i64,
    /// How the harness was started: "cli", "sdk-py", "sdk-ts", "codex_exec", ...
    pub entrypoint: Option<String>,
    pub first_prompt: Option<String>,
}

impl SessionSummary {
    pub fn display_title(&self) -> String {
        if let Some(t) = &self.title {
            if !t.trim().is_empty() {
                return t.trim().to_string();
            }
        }
        if let Some(p) = self.first_prompt.as_ref().or(self.last_prompt.as_ref()) {
            return first_line(p, 60);
        }
        short_id(&self.id)
    }
    /// Programmatic (non-interactive) run: Agent SDK, `claude -p`, `codex exec`, ...
    pub fn is_headless(&self) -> bool {
        match self.entrypoint.as_deref() {
            Some(e) => e.starts_with("sdk") || e.contains("exec") || e == "print",
            None => false,
        }
    }
    /// Key used to group headless runs that came from the same script: same harness,
    /// entrypoint and prompt template (first 48 normalised chars of the first prompt).
    pub fn batch_key(&self) -> Option<String> {
        if !self.is_headless() {
            return None;
        }
        let p = self.first_prompt.as_ref().or(self.last_prompt.as_ref())?;
        let norm: String = p.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase().chars().take(48).collect();
        Some(format!("{}|{}|{}", self.harness, self.entrypoint.as_deref().unwrap_or(""), norm))
    }
    pub fn duration(&self) -> Option<chrono::Duration> {
        Some(self.last_activity? - self.started?)
    }
}

pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub fn first_line(s: &str, max: usize) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    truncate(line, max)
}

pub fn truncate(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}

/// Keep at most `max` bytes worth of chars from the head of a string, on a char boundary.
pub fn clamp(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1e9)
    } else if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 10_000 {
        format!("{:.0}k", n as f64 / 1e3)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

pub fn fmt_cost(c: f64) -> String {
    if c == 0.0 {
        "$0".to_string()
    } else if c < 0.01 {
        format!("${:.3}", c)
    } else if c < 100.0 {
        format!("${:.2}", c)
    } else {
        format!("${:.0}", c)
    }
}

pub fn fmt_duration(d: chrono::Duration) -> String {
    let s = d.num_seconds().max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else if s < 86_400 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d{}h", s / 86_400, (s % 86_400) / 3600)
    }
}

pub fn fmt_ago(t: DateTime<Utc>) -> String {
    let d = Utc::now() - t;
    let s = d.num_seconds();
    if s < 5 {
        "now".into()
    } else if s < 60 {
        format!("{s}s ago")
    } else if s < 3600 {
        format!("{}m ago", s / 60)
    } else if s < 86_400 {
        format!("{}h ago", s / 3600)
    } else {
        format!("{}d ago", s / 86_400)
    }
}

/// Shorten a path with `~` and a max width, keeping the tail.
pub fn fmt_path(p: &str, max: usize) -> String {
    let home = dirs::home_dir().map(|h| h.to_string_lossy().to_string());
    let mut s = p.to_string();
    if let Some(h) = home {
        if s.starts_with(&h) {
            s = format!("~{}", &s[h.len()..]);
        }
    }
    if s.chars().count() <= max {
        return s;
    }
    let chars: Vec<char> = s.chars().collect();
    let tail: String = chars[chars.len() - (max.saturating_sub(1))..].iter().collect();
    format!("…{tail}")
}

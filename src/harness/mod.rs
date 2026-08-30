//! Harness adapters: where each harness stores sessions, how to parse them,
//! and how to launch a new instance.

pub mod claude;
pub mod codex;
pub mod pi;

use crate::config::Config;
use crate::model::*;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A session transcript found on disk.
#[derive(Debug, Clone)]
pub struct Discovered {
    pub kind: HarnessKind,
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
}

/// Enumerate all session transcripts for every known harness.
pub fn discover_all(cfg: &Config) -> Vec<Discovered> {
    let mut out = Vec::new();
    claude::discover(cfg, &mut out);
    codex::discover(cfg, &mut out);
    pi::discover(cfg, &mut out);
    out
}

/// Parse a session transcript into summary + tree.
pub fn parse(kind: HarnessKind, path: &Path) -> Result<ParsedSession> {
    match kind {
        HarnessKind::Claude => claude::parse(path),
        HarnessKind::Codex => codex::parse(path),
        HarnessKind::Pi => pi::parse(path),
        HarnessKind::Custom => anyhow::bail!("custom instances have no transcript"),
    }
}

/// Command line to launch a fresh instance of a harness.
/// Returns (program, args, session_id_hint) where the hint is a session id we
/// asked the harness to use (so the transcript can be linked deterministically).
pub fn launch_command(cfg: &Config, kind: HarnessKind, extra: &[String]) -> (String, Vec<String>, Option<String>) {
    let hc = cfg.harness(kind);
    let mut args = hc.args.clone();
    let mut hint = None;
    match kind {
        HarnessKind::Claude => {
            if !extra.iter().any(|a| a == "--session-id" || a == "-r" || a == "--resume" || a == "-c" || a == "--continue") {
                let id = uuid::Uuid::new_v4().to_string();
                args.push("--session-id".into());
                args.push(id.clone());
                hint = Some(id);
            }
        }
        HarnessKind::Codex | HarnessKind::Pi | HarnessKind::Custom => {}
    }
    args.extend(extra.iter().cloned());
    (hc.command.clone(), args, hint)
}

/// Extra args to resume an existing session in a new instance.
pub fn resume_args(kind: HarnessKind, s: &SessionSummary) -> Option<Vec<String>> {
    match kind {
        HarnessKind::Claude => Some(vec!["--resume".into(), s.id.clone()]),
        HarnessKind::Codex => Some(vec!["resume".into(), s.id.clone()]),
        HarnessKind::Pi => Some(vec!["--session".into(), s.path.to_string_lossy().to_string()]),
        HarnessKind::Custom => None,
    }
}

/// Permanently delete a session transcript (and, for Claude Code, the sibling
/// directory holding its subagent transcripts and tool results).
pub fn delete_session_files(kind: HarnessKind, path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
    }
    if kind == HarnessKind::Claude {
        let dir = path.with_extension("");
        if dir.is_dir() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("remove {}", dir.display()))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

pub(crate) const INPUT_MAX: usize = 4000;
pub(crate) const RESULT_MAX: usize = 3000;
pub(crate) const TEXT_MAX: usize = 2000;

pub(crate) fn file_meta(p: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(p).ok()?;
    let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((m.len(), mtime))
}

/// Read a JSONL file into values, skipping malformed lines (a file being
/// written may end with a partial line).
pub(crate) fn read_jsonl(path: &Path) -> Result<Vec<Value>> {
    let data = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let mut out = Vec::with_capacity(data.len() / 512 + 1);
    for line in data.split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(line) {
            out.push(v);
        }
    }
    Ok(out)
}

pub(crate) fn parse_ts(v: &Value) -> Option<DateTime<Utc>> {
    match v {
        Value::String(s) => DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc)),
        Value::Number(n) => {
            let f = n.as_f64()?;
            // seconds vs milliseconds
            let (secs, nanos) =
                if f > 1e12 { ((f / 1000.0).floor(), ((f % 1000.0) * 1e6) as u32) } else { (f.floor(), ((f.fract()) * 1e9) as u32) };
            DateTime::from_timestamp(secs as i64, nanos)
        }
        _ => None,
    }
}

pub(crate) fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub(crate) fn u64_of(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// Concatenate all text blocks in a content value (string or block array).
pub(crate) fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            let mut out = String::new();
            for b in blocks {
                let t = match b.get("type").and_then(Value::as_str) {
                    Some("text") | Some("input_text") | Some("output_text") => b.get("text").and_then(Value::as_str),
                    _ => None,
                };
                if let Some(t) = t {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(t);
                }
            }
            out
        }
        Value::Object(_) => content.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
        _ => String::new(),
    }
}

/// Strip `<system-reminder>…</system-reminder>` blocks and similar wrappers that
/// harnesses inject into user messages.
pub(crate) fn clean_prompt(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        match rest.find("<system-reminder>") {
            Some(i) => {
                out.push_str(&rest[..i]);
                match rest[i..].find("</system-reminder>") {
                    Some(j) => rest = &rest[i + j + "</system-reminder>".len()..],
                    None => {
                        rest = "";
                    }
                }
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }
    out.trim().to_string()
}

/// Human one-liner for a tool invocation.
pub(crate) fn tool_summary(name: &str, input: &Value) -> String {
    let get = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);
    let s =
        match name {
            "Bash" | "bash" | "shell" | "exec_command" | "local_shell" | "container.exec" => get("command")
                .or_else(|| get("cmd"))
                .or_else(|| {
                    input.get("command").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                })
                .or_else(|| get("description")),
            "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "read" | "write" | "edit" | "read_file" | "write_file"
            | "edit_file" => get("file_path").or_else(|| get("path")).or_else(|| get("notebook_path")),
            "Glob" | "glob" | "Grep" | "grep" | "ls" | "find" => {
                let p = get("pattern").unwrap_or_default();
                let path = get("path").unwrap_or_default();
                Some(if path.is_empty() { p } else { format!("{p}  in {path}") })
            }
            "Agent" | "Task" | "spawn_agent" | "subagent" => get("description").or_else(|| get("task")).or_else(|| get("prompt")),
            "WebFetch" | "WebSearch" | "web_fetch" | "web_search" | "fetch" => get("url").or_else(|| get("query")),
            "Skill" => get("skill"),
            "apply_patch" => get("input")
                .map(|p| p.lines().find(|l| l.starts_with("*** ") && !l.starts_with("*** Begin")).unwrap_or("patch").to_string()),
            "update_plan" => Some("plan update".into()),
            _ => None,
        };
    let s = s
        .or_else(|| {
            // First short string field of the input.
            input.as_object().and_then(|o| o.values().find_map(|v| v.as_str().map(str::to_string)))
        })
        .unwrap_or_default();
    first_line(&s, 90)
}

pub(crate) fn pretty_input(input: &Value) -> String {
    let s = match input {
        Value::String(s) => s.clone(),
        v => serde_json::to_string_pretty(v).unwrap_or_default(),
    };
    clamp(&s, INPUT_MAX)
}

pub(crate) fn result_text(content: &Value) -> String {
    let s = match content {
        Value::String(s) => s.clone(),
        Value::Array(_) => content_text(content),
        Value::Object(o) => o
            .get("text")
            .or(o.get("output"))
            .or(o.get("stdout"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| serde_json::to_string_pretty(content).unwrap_or_default()),
        Value::Null => String::new(),
        v => v.to_string(),
    };
    clamp(&s, RESULT_MAX)
}

/// Derive the state of an agent from its parsed turns.
pub(crate) fn infer_state(turns: &[Turn], last_was_assistant_text: bool) -> SessionState {
    let Some(last) = turns.last() else { return SessionState::Unknown };
    if let Some(tc) = last.tool_calls.iter().rev().find(|t| t.result.is_none()) {
        return SessionState::Working { tool: Some(tc.name.clone()) };
    }
    if last_was_assistant_text {
        SessionState::WaitingForUser
    } else {
        SessionState::Working { tool: None }
    }
}

pub(crate) fn finish_agent(agent: &mut AgentNode) {
    for t in agent.turns.iter_mut() {
        t.cost_usd = crate::pricing::cost(agent.model.as_deref(), &t.usage).unwrap_or(0.0);
    }
}

/// Fill summary counters from the tree.
pub(crate) fn summarise(root: &AgentNode) -> (u32, u32, u32) {
    let turns = root.turns.len() as u32;
    let mut tools = 0u32;
    fn walk(a: &AgentNode, tools: &mut u32) {
        for t in &a.turns {
            *tools += t.tool_calls.len() as u32;
            for tc in &t.tool_calls {
                if let Some(c) = &tc.child_agent {
                    walk(c, tools);
                }
            }
        }
    }
    walk(root, &mut tools);
    (turns, tools, root.subagent_count() as u32)
}

pub(crate) fn walk_dir(root: &Path, depth: usize, f: &mut dyn FnMut(&Path)) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if depth > 0 {
                walk_dir(&p, depth - 1, f);
            }
        } else {
            f(&p);
        }
    }
}

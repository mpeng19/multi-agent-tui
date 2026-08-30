//! Claude Code: `~/.claude/projects/<encoded-cwd>/<session>.jsonl`
//! Subagents: `<encoded-cwd>/<session>/subagents/agent-<id>.jsonl` (+ `.meta.json`),
//! or legacy in-file lines with `isSidechain: true` and an `agentId`.

use super::*;
use crate::model::*;
use std::collections::HashMap;

pub fn roots(cfg: &Config) -> Vec<PathBuf> {
    let mut v = vec![Config::home().join(".claude").join("projects")];
    if let Ok(p) = std::env::var("CLAUDE_CONFIG_DIR") {
        v.push(PathBuf::from(p).join("projects"));
    }
    v.extend(cfg.claude.session_roots.iter().cloned());
    v
}

pub fn discover(cfg: &Config, out: &mut Vec<Discovered>) {
    for root in roots(cfg) {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for proj in rd.flatten() {
            let pp = proj.path();
            if !pp.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&pp) else { continue };
            for f in files.flatten() {
                let p = f.path();
                if p.extension().map(|e| e == "jsonl").unwrap_or(false) && p.is_file() {
                    if let Some((mut size, mut mtime)) = file_meta(&p) {
                        // Skip empty stubs.
                        if size == 0 {
                            continue;
                        }
                        // Subagent transcripts live next to the session; fold them into
                        // the change signature so a working subagent refreshes the tree.
                        let sub = p.with_extension("").join("subagents");
                        if let Ok(rd) = std::fs::read_dir(&sub) {
                            for e in rd.flatten() {
                                if let Some((sz, mt)) = file_meta(&e.path()) {
                                    size += sz;
                                    mtime = mtime.max(mt);
                                }
                            }
                        }
                        out.push(Discovered { kind: HarnessKind::Claude, path: p, size, mtime });
                    }
                }
            }
        }
    }
}

struct AgentBuilder {
    agent: AgentNode,
    seen_msg_ids: HashMap<String, usize>,     // message id -> turn index
    pending: HashMap<String, (usize, usize)>, // tool_use id -> (turn, idx)
    last_was_text: bool,
    messages: u32,
}

impl AgentBuilder {
    fn new(id: String, kind: AgentKind, label: String) -> Self {
        AgentBuilder {
            agent: AgentNode {
                id,
                kind,
                label,
                agent_type: None,
                model: None,
                usage: Usage::default(),
                cost_usd: 0.0,
                started: None,
                last_activity: None,
                turns: vec![],
                state: SessionState::Unknown,
            },
            seen_msg_ids: HashMap::new(),
            pending: HashMap::new(),
            last_was_text: false,
            messages: 0,
        }
    }

    fn touch(&mut self, ts: Option<DateTime<Utc>>) {
        if let Some(t) = ts {
            if self.agent.started.map(|s| t < s).unwrap_or(true) {
                self.agent.started = Some(t);
            }
            if self.agent.last_activity.map(|s| t > s).unwrap_or(true) {
                self.agent.last_activity = Some(t);
            }
            if let Some(turn) = self.agent.turns.last_mut() {
                turn.ended = Some(t);
            }
        }
    }

    fn current_turn(&mut self, ts: Option<DateTime<Utc>>) -> &mut Turn {
        if self.agent.turns.is_empty() {
            self.agent.turns.push(Turn {
                prompt: "(no prompt)".into(),
                started: ts,
                ended: ts,
                tool_calls: vec![],
                assistant_text: String::new(),
                usage: Usage::default(),
                cost_usd: 0.0,
            });
        }
        self.agent.turns.last_mut().unwrap()
    }

    fn feed(&mut self, v: &Value) {
        let ts = v.get("timestamp").and_then(parse_ts);
        let Some(msg) = v.get("message") else { return };
        match str_of(v, "type") {
            Some("user") => {
                self.messages += 1;
                let content = msg.get("content").cloned().unwrap_or(Value::Null);
                let mut had_result = false;
                if let Some(blocks) = content.as_array() {
                    for b in blocks {
                        if str_of(b, "type") == Some("tool_result") {
                            had_result = true;
                            let id = str_of(b, "tool_use_id").unwrap_or("").to_string();
                            let text = result_text(b.get("content").unwrap_or(&Value::Null));
                            let is_err = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            if let Some((ti, ci)) = self.pending.remove(&id) {
                                if let Some(tc) = self.agent.turns.get_mut(ti).and_then(|t| t.tool_calls.get_mut(ci)) {
                                    tc.result = Some(text);
                                    tc.is_error = is_err;
                                    tc.ended = ts;
                                }
                            }
                        }
                    }
                }
                if had_result {
                    self.touch(ts);
                    self.last_was_text = false;
                    return;
                }
                if v.get("isMeta").and_then(Value::as_bool).unwrap_or(false) {
                    return;
                }
                let text = clean_prompt(&content_text(&content));
                if text.is_empty() {
                    return;
                }
                // Skip local command echoes and interruption markers.
                if text.starts_with("<local-command") || text.starts_with("<command-name>") || text.starts_with("[Request interrupted") {
                    if text.starts_with("[Request interrupted") {
                        // Mark the current turn as cut short.
                        if let Some(t) = self.agent.turns.last_mut() {
                            t.ended = ts.or(t.ended);
                        }
                        self.last_was_text = true;
                    }
                    return;
                }
                self.agent.turns.push(Turn {
                    prompt: clamp(&text, TEXT_MAX),
                    started: ts,
                    ended: ts,
                    tool_calls: vec![],
                    assistant_text: String::new(),
                    usage: Usage::default(),
                    cost_usd: 0.0,
                });
                self.touch(ts);
                self.last_was_text = false;
            }
            Some("assistant") => {
                self.messages += 1;
                if let Some(m) = str_of(msg, "model") {
                    if !m.starts_with('<') {
                        self.agent.model = Some(m.to_string());
                    }
                }
                let msg_id = str_of(msg, "id").map(str::to_string);
                // Usage: identical across the split lines of one API message, count once.
                if let Some(u) = msg.get("usage") {
                    let count = match &msg_id {
                        Some(id) => !self.seen_msg_ids.contains_key(id),
                        None => true,
                    };
                    if count {
                        let mut usage = Usage {
                            input: u64_of(u, "input_tokens"),
                            cache_read: u64_of(u, "cache_read_input_tokens"),
                            cache_write: u64_of(u, "cache_creation_input_tokens"),
                            output: u64_of(u, "output_tokens"),
                            cache_write_1h: 0,
                        };
                        if let Some(cc) = u.get("cache_creation") {
                            usage.cache_write_1h = u64_of(cc, "ephemeral_1h_input_tokens");
                        }
                        let turn_idx = self.agent.turns.len().saturating_sub(1);
                        self.current_turn(ts).usage.add(&usage);
                        self.agent.usage.add(&usage);
                        if let Some(id) = &msg_id {
                            self.seen_msg_ids.insert(id.clone(), turn_idx);
                        }
                    }
                }
                let mut saw_text = false;
                if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                    for b in blocks {
                        match str_of(b, "type") {
                            Some("text") => {
                                let t = b.get("text").and_then(Value::as_str).unwrap_or("");
                                if !t.trim().is_empty() {
                                    saw_text = true;
                                    let turn = self.current_turn(ts);
                                    turn.assistant_text = clamp(t.trim(), TEXT_MAX);
                                }
                            }
                            Some("tool_use") => {
                                let id = str_of(b, "id").unwrap_or("").to_string();
                                let name = str_of(b, "name").unwrap_or("tool").to_string();
                                let input = b.get("input").cloned().unwrap_or(Value::Null);
                                let node = ToolCallNode {
                                    id: id.clone(),
                                    name: name.clone(),
                                    summary: tool_summary(&name, &input),
                                    input: pretty_input(&input),
                                    result: None,
                                    is_error: false,
                                    started: ts,
                                    ended: None,
                                    child_agent: None,
                                };
                                let ti = self.agent.turns.len().saturating_sub(1);
                                let turn = self.current_turn(ts);
                                turn.tool_calls.push(node);
                                let ci = turn.tool_calls.len() - 1;
                                let ti = if self.agent.turns.len() == 1 { 0 } else { ti };
                                self.pending.insert(id, (ti, ci));
                            }
                            _ => {}
                        }
                    }
                } else if let Some(t) = msg.get("content").and_then(Value::as_str) {
                    if !t.trim().is_empty() {
                        saw_text = true;
                        self.current_turn(ts).assistant_text = clamp(t.trim(), TEXT_MAX);
                    }
                }
                self.touch(ts);
                let stop = str_of(msg, "stop_reason");
                self.last_was_text = saw_text && stop != Some("tool_use") && self.pending.is_empty();
            }
            _ => {}
        }
    }

    fn finish(mut self) -> (AgentNode, u32) {
        self.agent.state = infer_state(&self.agent.turns, self.last_was_text);
        self.agent.cost_usd = crate::pricing::cost(self.agent.model.as_deref(), &self.agent.usage).unwrap_or(0.0);
        finish_agent(&mut self.agent);
        (self.agent, self.messages)
    }
}

/// Find (turn, tool call) by tool_use id, mutable.
fn find_tool_call<'a>(agent: &'a mut AgentNode, id: &str) -> Option<&'a mut ToolCallNode> {
    agent.turns.iter_mut().flat_map(|t| t.tool_calls.iter_mut()).find(|tc| tc.id == id)
}

pub fn parse(path: &Path) -> Result<ParsedSession> {
    let (size, mtime) = file_meta(path).unwrap_or((0, 0));
    let lines = read_jsonl(path)?;
    let mut session_id = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut cwd = String::new();
    let mut title: Option<String> = None;
    let mut summary_title: Option<String> = None;
    let mut last_prompt: Option<String> = None;
    let mut entrypoint: Option<String> = None;
    let mut main = AgentBuilder::new("main".into(), AgentKind::Main, "main".into());
    let mut sidechains: HashMap<String, AgentBuilder> = HashMap::new();
    let mut sidechain_order: Vec<String> = vec![];

    for v in &lines {
        if cwd.is_empty() {
            if let Some(c) = str_of(v, "cwd") {
                cwd = c.to_string();
            }
        }
        if let Some(s) = str_of(v, "sessionId") {
            if !s.is_empty() {
                session_id = s.to_string();
            }
        }
        if entrypoint.is_none() {
            if let Some(e) = str_of(v, "entrypoint") {
                entrypoint = Some(e.to_string());
            }
        }
        match str_of(v, "type") {
            Some("ai-title") => title = str_of(v, "aiTitle").map(str::to_string),
            Some("summary") => summary_title = str_of(v, "summary").map(str::to_string),
            Some("last-prompt") => last_prompt = str_of(v, "lastPrompt").map(str::to_string),
            Some("user") | Some("assistant") => {
                let sidechain = v.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);
                if sidechain {
                    let aid = str_of(v, "agentId").unwrap_or("sidechain").to_string();
                    let b = sidechains.entry(aid.clone()).or_insert_with(|| {
                        sidechain_order.push(aid.clone());
                        AgentBuilder::new(aid.clone(), AgentKind::Sub, format!("agent {}", short_id(&aid)))
                    });
                    b.feed(v);
                } else {
                    main.feed(v);
                }
            }
            _ => {}
        }
    }

    let (mut root, mut messages) = main.finish();

    // Subagent files.
    let mut subs: Vec<(AgentNode, Option<String>, u32)> = vec![];
    let sub_dir = path.with_extension("").join("subagents");
    if sub_dir.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&sub_dir)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().map(|e| e == "jsonl").unwrap_or(false)).collect())
            .unwrap_or_default();
        files.sort();
        for f in files {
            let stem = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let aid = stem.strip_prefix("agent-").unwrap_or(&stem).to_string();
            let meta_path = f.with_extension("meta.json");
            let meta: Option<Value> = std::fs::read(&meta_path).ok().and_then(|d| serde_json::from_slice(&d).ok());
            let label = meta
                .as_ref()
                .and_then(|m| str_of(m, "description").map(str::to_string))
                .unwrap_or_else(|| format!("agent {}", short_id(&aid)));
            let mut b = AgentBuilder::new(aid.clone(), AgentKind::Sub, label);
            b.agent.agent_type = meta.as_ref().and_then(|m| str_of(m, "agentType").map(str::to_string));
            if let Ok(sublines) = read_jsonl(&f) {
                for v in &sublines {
                    if matches!(str_of(v, "type"), Some("user") | Some("assistant")) {
                        b.feed(v);
                    }
                }
            }
            let tool_use_id = meta.as_ref().and_then(|m| str_of(m, "toolUseId").map(str::to_string));
            let (a, n) = b.finish();
            subs.push((a, tool_use_id, n));
        }
    }
    for aid in sidechain_order {
        if let Some(b) = sidechains.remove(&aid) {
            let (a, n) = b.finish();
            subs.push((a, None, n));
        }
    }

    // Attach subagents to the tool call that spawned them.
    for (agent, tool_use_id, n) in subs {
        messages += n;
        let mut agent = agent;
        if let Some(id) = &tool_use_id {
            if let Some(tc) = find_tool_call(&mut root, id) {
                if agent.label.starts_with("agent ") {
                    agent.label = tc.summary.clone();
                }
                if tc.result.is_none() {
                    // Background agent still running (or result not yet written).
                    tc.ended = agent.last_activity;
                }
                tc.child_agent = Some(Box::new(agent));
                continue;
            }
        }
        // Fallback: match by first prompt against Agent/Task tool inputs.
        let first_prompt = agent.turns.first().map(|t| t.prompt.clone()).unwrap_or_default();
        let head: String = first_prompt.chars().take(120).collect();
        let mut matched = false;
        if !head.is_empty() {
            for tc in root.turns.iter_mut().flat_map(|t| t.tool_calls.iter_mut()) {
                if (tc.name == "Agent" || tc.name == "Task") && tc.child_agent.is_none() && tc.input.contains(&head.replace('\n', "\\n")) {
                    if agent.label.starts_with("agent ") {
                        agent.label = tc.summary.clone();
                    }
                    tc.child_agent = Some(Box::new(agent.clone()));
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            // Orphan: synthesise an Agent tool call in the last turn.
            let ts = agent.started;
            let turn = if root.turns.is_empty() {
                root.turns.push(Turn {
                    prompt: "(no prompt)".into(),
                    started: ts,
                    ended: ts,
                    tool_calls: vec![],
                    assistant_text: String::new(),
                    usage: Usage::default(),
                    cost_usd: 0.0,
                });
                root.turns.last_mut().unwrap()
            } else {
                // Best effort: the turn active when the agent started.
                let idx = root
                    .turns
                    .iter()
                    .rposition(|t| t.started.zip(ts).map(|(a, b)| a <= b).unwrap_or(false))
                    .unwrap_or(root.turns.len() - 1);
                &mut root.turns[idx]
            };
            turn.tool_calls.push(ToolCallNode {
                id: format!("agent-{}", agent.id),
                name: "Agent".into(),
                summary: agent.label.clone(),
                input: String::new(),
                result: agent.last_activity.map(|_| String::new()),
                is_error: false,
                started: agent.started,
                ended: agent.last_activity,
                child_agent: Some(Box::new(agent)),
            });
        }
    }

    // If the main agent is idle but a subagent is still working, reflect that.
    let (usage, cost) = root.usage_recursive();
    let (turns, tool_calls, subagents) = summarise(&root);
    let last_activity = root.last_activity;
    let unpriced = root.model.as_deref().map(|m| crate::pricing::lookup(m).is_none()).unwrap_or(!usage.is_zero());
    let summary = SessionSummary {
        id: session_id,
        harness: HarnessKind::Claude,
        path: path.to_path_buf(),
        cwd,
        title: title.or(summary_title),
        model: root.model.clone(),
        started: root.started,
        last_activity,
        usage,
        cost_usd: cost,
        unpriced,
        turns,
        messages,
        tool_calls,
        subagents,
        last_prompt: last_prompt.or_else(|| root.turns.last().map(|t| t.prompt.clone())),
        last_assistant: root.turns.iter().rev().find(|t| !t.assistant_text.is_empty()).map(|t| t.assistant_text.clone()),
        state: root.state.clone(),
        file_size: size,
        file_mtime: mtime,
        entrypoint,
        first_prompt: root.turns.first().map(|t| t.prompt.clone()),
    };
    Ok(ParsedSession { summary, root: Some(root) })
}

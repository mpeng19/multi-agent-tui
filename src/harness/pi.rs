//! PI coding agent (badlogic/pi-mono): `~/.pi/agent/sessions/--<encoded-cwd>--/<ts>_<id>.jsonl`
//! Header `{type:"session", id, cwd, timestamp}` then entries with `type` in
//! message | model_change | session_info | compaction | ...

use super::*;
use crate::model::*;
use std::collections::HashMap;

pub fn roots(cfg: &Config) -> Vec<PathBuf> {
    let base = std::env::var("PI_CODING_AGENT_DIR").map(PathBuf::from).unwrap_or_else(|_| Config::home().join(".pi").join("agent"));
    let mut v = vec![base.join("sessions")];
    v.extend(cfg.pi.session_roots.iter().cloned());
    v
}

pub fn discover(cfg: &Config, out: &mut Vec<Discovered>) {
    for root in roots(cfg) {
        walk_dir(&root, 2, &mut |p| {
            if p.extension().map(|e| e == "jsonl").unwrap_or(false) {
                if let Some((size, mtime)) = file_meta(p) {
                    if size > 0 {
                        out.push(Discovered { kind: HarnessKind::Pi, path: p.to_path_buf(), size, mtime });
                    }
                }
            }
        });
    }
}

pub fn parse(path: &Path) -> Result<ParsedSession> {
    let (size, mtime) = file_meta(path).unwrap_or((0, 0));
    let lines = read_jsonl(path)?;
    let mut id = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if let Some((_, rest)) = id.split_once('_') {
        id = rest.to_string();
    }
    let mut cwd = String::new();
    let mut title: Option<String> = None;
    let mut model: Option<String> = None;
    let mut started: Option<DateTime<Utc>> = None;
    let mut last: Option<DateTime<Utc>> = None;
    let mut agent = AgentNode {
        id: "main".into(),
        kind: AgentKind::Main,
        label: "main".into(),
        agent_type: None,
        model: None,
        usage: Usage::default(),
        cost_usd: 0.0,
        started: None,
        last_activity: None,
        turns: vec![],
        state: SessionState::Unknown,
    };
    let mut pending: HashMap<String, (usize, usize)> = HashMap::new();
    let mut cost_total = 0.0f64;
    let mut have_cost = false;
    let mut last_was_text = false;
    let mut messages = 0u32;

    for v in &lines {
        let ts = v.get("timestamp").and_then(parse_ts);
        if let Some(t) = ts {
            if started.is_none() {
                started = Some(t);
            }
            last = Some(t);
        }
        match str_of(v, "type") {
            Some("session") => {
                if let Some(s) = str_of(v, "id") {
                    id = s.to_string();
                }
                if let Some(c) = str_of(v, "cwd") {
                    cwd = c.to_string();
                }
            }
            Some("session_info") => {
                if let Some(n) = str_of(v, "name") {
                    title = Some(n.to_string());
                }
            }
            Some("model_change") => {
                if let Some(m) = str_of(v, "modelId") {
                    model = Some(m.to_string());
                }
            }
            Some("message") => {
                let Some(msg) = v.get("message") else { continue };
                let ts = ts.or_else(|| msg.get("timestamp").and_then(parse_ts));
                match str_of(msg, "role") {
                    Some("user") => {
                        let text = content_text(msg.get("content").unwrap_or(&Value::Null));
                        if text.trim().is_empty() {
                            continue;
                        }
                        messages += 1;
                        agent.turns.push(Turn {
                            prompt: clamp(text.trim(), TEXT_MAX),
                            started: ts,
                            ended: ts,
                            tool_calls: vec![],
                            assistant_text: String::new(),
                            usage: Usage::default(),
                            cost_usd: 0.0,
                        });
                        last_was_text = false;
                    }
                    Some("assistant") => {
                        messages += 1;
                        if let Some(m) = str_of(msg, "model") {
                            model = Some(m.to_string());
                        }
                        if agent.turns.is_empty() {
                            agent.turns.push(Turn {
                                prompt: "(no prompt)".into(),
                                started: ts,
                                ended: ts,
                                tool_calls: vec![],
                                assistant_text: String::new(),
                                usage: Usage::default(),
                                cost_usd: 0.0,
                            });
                        }
                        let ti = agent.turns.len() - 1;
                        if let Some(u) = msg.get("usage") {
                            let usage = Usage {
                                input: u64_of(u, "input"),
                                output: u64_of(u, "output"),
                                cache_read: u64_of(u, "cacheRead"),
                                cache_write: u64_of(u, "cacheWrite"),
                                cache_write_1h: 0,
                            };
                            agent.usage.add(&usage);
                            agent.turns[ti].usage.add(&usage);
                            if let Some(c) = u.pointer("/cost/total").and_then(Value::as_f64) {
                                cost_total += c;
                                agent.turns[ti].cost_usd += c;
                                have_cost = true;
                            }
                        }
                        let mut saw_text = false;
                        let mut saw_tool = false;
                        if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                            for b in blocks {
                                match str_of(b, "type") {
                                    Some("text") => {
                                        let t = b.get("text").and_then(Value::as_str).unwrap_or("").trim();
                                        if !t.is_empty() {
                                            agent.turns[ti].assistant_text = clamp(t, TEXT_MAX);
                                            saw_text = true;
                                        }
                                    }
                                    Some("toolCall") | Some("tool_use") => {
                                        saw_tool = true;
                                        let cid = str_of(b, "id").unwrap_or("").to_string();
                                        let name = str_of(b, "name").unwrap_or("tool").to_string();
                                        let input = b.get("arguments").or(b.get("input")).cloned().unwrap_or(Value::Null);
                                        agent.turns[ti].tool_calls.push(ToolCallNode {
                                            id: cid.clone(),
                                            name: name.clone(),
                                            summary: tool_summary(&name, &input),
                                            input: pretty_input(&input),
                                            result: None,
                                            is_error: false,
                                            started: ts,
                                            ended: None,
                                            child_agent: None,
                                        });
                                        pending.insert(cid, (ti, agent.turns[ti].tool_calls.len() - 1));
                                    }
                                    _ => {}
                                }
                            }
                        } else if let Some(t) = msg.get("content").and_then(Value::as_str) {
                            if !t.trim().is_empty() {
                                agent.turns[ti].assistant_text = clamp(t.trim(), TEXT_MAX);
                                saw_text = true;
                            }
                        }
                        agent.turns[ti].ended = ts;
                        last_was_text = saw_text && !saw_tool;
                    }
                    Some("toolResult") | Some("tool_result") => {
                        let cid = str_of(msg, "toolCallId").or(str_of(msg, "tool_use_id")).unwrap_or("").to_string();
                        let text = result_text(msg.get("content").unwrap_or(&Value::Null));
                        let is_err = msg.get("isError").and_then(Value::as_bool).unwrap_or(false);
                        if let Some((ti, ci)) = pending.remove(&cid) {
                            if let Some(tc) = agent.turns.get_mut(ti).and_then(|t| t.tool_calls.get_mut(ci)) {
                                tc.result = Some(text);
                                tc.is_error = is_err;
                                tc.ended = ts;
                            }
                        }
                        if let Some(t) = agent.turns.last_mut() {
                            t.ended = ts;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    agent.model = model.clone();
    agent.started = started;
    agent.last_activity = last;
    agent.state = infer_state(&agent.turns, last_was_text);
    if have_cost {
        agent.cost_usd = cost_total;
    } else {
        agent.cost_usd = crate::pricing::cost(model.as_deref(), &agent.usage).unwrap_or(0.0);
        finish_agent(&mut agent);
    }
    let (turns, tool_calls, subagents) = summarise(&agent);
    let unpriced = !have_cost && model.as_deref().map(|m| crate::pricing::lookup(m).is_none()).unwrap_or(!agent.usage.is_zero());
    let summary = SessionSummary {
        id,
        harness: HarnessKind::Pi,
        path: path.to_path_buf(),
        cwd,
        title: title.or_else(|| agent.turns.first().map(|t| first_line(&t.prompt, 80))),
        model,
        started,
        last_activity: last,
        usage: agent.usage,
        cost_usd: agent.cost_usd,
        unpriced,
        turns,
        messages,
        tool_calls,
        subagents,
        last_prompt: agent.turns.last().map(|t| t.prompt.clone()),
        last_assistant: agent.turns.iter().rev().find(|t| !t.assistant_text.is_empty()).map(|t| t.assistant_text.clone()),
        state: agent.state.clone(),
        file_size: size,
        file_mtime: mtime,
        entrypoint: None,
        first_prompt: agent.turns.first().map(|t| t.prompt.clone()),
    };
    Ok(ParsedSession { summary, root: Some(agent) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_session() {
        let body = concat!(
            r#"{"type":"session","version":3,"id":"abc123","timestamp":"2026-08-01T10:00:00.000Z","cwd":"/tmp/pi"}"#,
            "\n",
            r#"{"type":"model_change","id":"m1","parentId":null,"timestamp":"2026-08-01T10:00:00.100Z","provider":"anthropic","modelId":"claude-sonnet-4-5"}"#,
            "\n",
            r#"{"type":"message","id":"u1","parentId":"m1","timestamp":"2026-08-01T10:00:01.000Z","message":{"role":"user","content":"list files"}}"#,
            "\n",
            r#"{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-08-01T10:00:03.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Listing."},{"type":"toolCall","id":"tc1","name":"bash","arguments":{"command":"ls -la"}}],"provider":"anthropic","model":"claude-sonnet-4-5","usage":{"input":100,"output":20,"cacheRead":50,"cacheWrite":10,"totalTokens":180,"cost":{"input":0.0003,"output":0.0003,"cacheRead":0.0000015,"cacheWrite":0.0000375,"total":0.001}},"stopReason":"toolUse"}}"#,
            "\n",
            r#"{"type":"message","id":"t1","parentId":"a1","timestamp":"2026-08-01T10:00:04.000Z","message":{"role":"toolResult","toolCallId":"tc1","toolName":"bash","content":[{"type":"text","text":"a.txt\nb.txt"}],"isError":false}}"#,
            "\n",
            r#"{"type":"message","id":"a2","parentId":"t1","timestamp":"2026-08-01T10:00:06.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Two files."}],"provider":"anthropic","model":"claude-sonnet-4-5","usage":{"input":150,"output":10,"cacheRead":0,"cacheWrite":0,"totalTokens":160,"cost":{"total":0.0005}},"stopReason":"stop"}}"#,
            "\n",
            r#"{"type":"session_info","id":"i1","parentId":"a2","timestamp":"2026-08-01T10:00:07.000Z","name":"List files"}"#,
            "\n",
        );
        let p = std::env::temp_dir().join(format!("agentdeck-test-{}-pi.jsonl", std::process::id()));
        std::fs::write(&p, body).unwrap();
        let parsed = parse(&p).unwrap();
        let s = &parsed.summary;
        assert_eq!(s.id, "abc123");
        assert_eq!(s.cwd, "/tmp/pi");
        assert_eq!(s.title.as_deref(), Some("List files"));
        assert_eq!(s.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(s.turns, 1);
        assert_eq!(s.tool_calls, 1);
        assert_eq!(s.usage.input, 250);
        assert_eq!(s.usage.cache_read, 50);
        assert_eq!(s.usage.cache_write, 10);
        assert_eq!(s.usage.output, 30);
        assert!((s.cost_usd - 0.0015).abs() < 1e-9);
        assert_eq!(s.state, SessionState::WaitingForUser);
        let root = parsed.root.unwrap();
        let tc = &root.turns[0].tool_calls[0];
        assert_eq!(tc.name, "bash");
        assert_eq!(tc.summary, "ls -la");
        assert_eq!(tc.result.as_deref(), Some("a.txt\nb.txt"));
        assert_eq!(root.turns[0].assistant_text, "Two files.");
        let _ = std::fs::remove_file(p);
    }
}

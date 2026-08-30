//! OpenAI Codex CLI: `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<id>.jsonl`
//! Lines: `{timestamp, type: session_meta|turn_context|response_item|event_msg|compacted, payload}`.

use super::*;
use crate::model::*;
use std::collections::HashMap;

pub fn roots(cfg: &Config) -> Vec<PathBuf> {
    let base = std::env::var("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|_| Config::home().join(".codex"));
    let mut v = vec![base.join("sessions"), base.join("archived_sessions")];
    v.extend(cfg.codex.session_roots.iter().cloned());
    v
}

pub fn discover(cfg: &Config, out: &mut Vec<Discovered>) {
    for root in roots(cfg) {
        walk_dir(&root, 4, &mut |p| {
            if p.extension().map(|e| e == "jsonl").unwrap_or(false) {
                if let Some((size, mtime)) = file_meta(p) {
                    // A rollout with only session_meta + env context is an empty session.
                    if size > 600 {
                        out.push(Discovered { kind: HarnessKind::Codex, path: p.to_path_buf(), size, mtime });
                    }
                }
            }
        });
    }
}

fn is_injected(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<environment_context>")
        || t.starts_with("<user_instructions>")
        || t.starts_with("<permissions")
        || t.starts_with("<turn_aborted>")
        || t.starts_with("<INSTRUCTIONS>")
        || t.starts_with("# AGENTS.md")
}

pub fn parse(path: &Path) -> Result<ParsedSession> {
    let (size, mtime) = file_meta(path).unwrap_or((0, 0));
    let lines = read_jsonl(path)?;
    let mut id = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    if let Some(i) = id.find("-T") {
        // rollout-2026-07-08T21-34-08-<uuid> -> uuid (after the time part)
        let rest = &id[i..];
        if let Some(j) = rest.char_indices().filter(|(_, c)| *c == '-').nth(3).map(|(k, _)| k) {
            id = rest[j + 1..].to_string();
        }
    }
    let mut cwd = String::new();
    let mut model: Option<String> = None;
    let mut started: Option<DateTime<Utc>> = None;
    let mut last: Option<DateTime<Utc>> = None;
    let mut subagent_parent: Option<String> = None;
    let mut entrypoint: Option<String> = None;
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
    let mut total: Option<Usage> = None;
    let mut summed = Usage::default();
    let mut last_was_text = false;
    let mut messages = 0u32;

    fn usage_of(v: &Value) -> Usage {
        let input = u64_of(v, "input_tokens");
        let cached = u64_of(v, "cached_input_tokens");
        Usage {
            input: input.saturating_sub(cached),
            cache_read: cached,
            cache_write: u64_of(v, "cache_write_input_tokens"),
            output: u64_of(v, "output_tokens"),
            cache_write_1h: 0,
        }
    }

    for v in &lines {
        let ts = v.get("timestamp").and_then(parse_ts);
        if let Some(t) = ts {
            if started.is_none() {
                started = Some(t);
            }
            last = Some(t);
        }
        let Some(payload) = v.get("payload") else { continue };
        match str_of(v, "type") {
            Some("session_meta") => {
                if let Some(s) = str_of(payload, "id") {
                    id = s.to_string();
                }
                if let Some(c) = str_of(payload, "cwd") {
                    cwd = c.to_string();
                }
                if let Some(t) = payload.get("timestamp").and_then(parse_ts) {
                    started = Some(t);
                }
                if let Some(o) = str_of(payload, "originator") {
                    entrypoint = Some(o.to_string());
                }
                if let Some(src) = payload.get("source") {
                    // {"subagent": {"thread_spawn": {"parent_thread_id": ...}}} or similar
                    let s = src.to_string();
                    if s.contains("subagent") {
                        subagent_parent = src
                            .pointer("/subagent/thread_spawn/parent_thread_id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .or(Some(String::new()));
                    }
                }
            }
            Some("turn_context") => {
                if let Some(m) = str_of(payload, "model") {
                    model = Some(m.to_string());
                }
                if cwd.is_empty() {
                    if let Some(c) = str_of(payload, "cwd") {
                        cwd = c.to_string();
                    }
                }
            }
            Some("response_item") => match str_of(payload, "type") {
                Some("message") => {
                    let role = str_of(payload, "role").unwrap_or("");
                    let text = content_text(payload.get("content").unwrap_or(&Value::Null));
                    if role == "user" {
                        if is_injected(&text) || text.trim().is_empty() {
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
                    } else if role == "assistant" {
                        messages += 1;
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
                        let t = agent.turns.last_mut().unwrap();
                        if !text.trim().is_empty() {
                            t.assistant_text = clamp(text.trim(), TEXT_MAX);
                            last_was_text = true;
                        }
                        t.ended = ts;
                    }
                }
                Some("function_call") | Some("custom_tool_call") | Some("local_shell_call") | Some("web_search_call") => {
                    let call_id = str_of(payload, "call_id").or(str_of(payload, "id")).unwrap_or("").to_string();
                    let mut name = str_of(payload, "name")
                        .unwrap_or(match str_of(payload, "type") {
                            Some("local_shell_call") => "shell",
                            Some("web_search_call") => "web_search",
                            _ => "tool",
                        })
                        .to_string();
                    let input: Value = if let Some(a) = str_of(payload, "arguments") {
                        serde_json::from_str(a).unwrap_or(Value::String(a.to_string()))
                    } else if let Some(i) = payload.get("input") {
                        i.clone()
                    } else if let Some(a) = payload.get("action") {
                        a.clone()
                    } else {
                        Value::Null
                    };
                    if name == "tool" && input.get("command").is_some() {
                        name = "shell".into();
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
                    let t = agent.turns.last_mut().unwrap();
                    t.tool_calls.push(ToolCallNode {
                        id: call_id.clone(),
                        name: name.clone(),
                        summary: tool_summary(&name, &input),
                        input: pretty_input(&input),
                        result: None,
                        is_error: false,
                        started: ts,
                        ended: None,
                        child_agent: None,
                    });
                    pending.insert(call_id, (ti, t.tool_calls.len() - 1));
                    t.ended = ts;
                    last_was_text = false;
                }
                Some("function_call_output") | Some("custom_tool_call_output") => {
                    let call_id = str_of(payload, "call_id").unwrap_or("").to_string();
                    let out = payload.get("output").cloned().unwrap_or(Value::Null);
                    // Output may be a JSON string with {"output": "...", "metadata": {"exit_code": N}}
                    let (text, is_err) = match &out {
                        Value::String(s) => match serde_json::from_str::<Value>(s) {
                            Ok(j) if j.get("output").is_some() => {
                                let code = j.pointer("/metadata/exit_code").and_then(Value::as_i64).unwrap_or(0);
                                (result_text(j.get("output").unwrap()), code != 0)
                            }
                            _ => (clamp(s, RESULT_MAX), false),
                        },
                        other => (result_text(other), false),
                    };
                    if let Some((ti, ci)) = pending.remove(&call_id) {
                        if let Some(tc) = agent.turns.get_mut(ti).and_then(|t| t.tool_calls.get_mut(ci)) {
                            tc.result = Some(text);
                            tc.is_error = is_err;
                            tc.ended = ts;
                        }
                    }
                }
                _ => {}
            },
            Some("event_msg") => match str_of(payload, "type") {
                Some("token_count") => {
                    if let Some(info) = payload.get("info") {
                        if let Some(t) = info.get("total_token_usage") {
                            total = Some(usage_of(t));
                        }
                        if let Some(l) = info.get("last_token_usage") {
                            let u = usage_of(l);
                            summed.add(&u);
                            if let Some(t) = agent.turns.last_mut() {
                                t.usage.add(&u);
                            }
                        }
                    }
                }
                Some("task_complete") => last_was_text = true,
                _ => {}
            },
            _ => {}
        }
    }

    agent.model = model.clone();
    agent.usage = total.unwrap_or(summed);
    agent.started = started;
    agent.last_activity = last;
    agent.state = infer_state(&agent.turns, last_was_text);
    agent.cost_usd = crate::pricing::cost(model.as_deref(), &agent.usage).unwrap_or(0.0);
    finish_agent(&mut agent);
    if let Some(p) = &subagent_parent {
        agent.kind = AgentKind::Sub;
        agent.label = if p.is_empty() { "subagent".into() } else { format!("subagent of {}", short_id(p)) };
    }

    let (turns, tool_calls, subagents) = summarise(&agent);
    let unpriced = model.as_deref().map(|m| crate::pricing::lookup(m).is_none()).unwrap_or(!agent.usage.is_zero());
    let first_prompt = agent.turns.first().map(|t| first_line(&t.prompt, 80));
    let summary = SessionSummary {
        id,
        harness: HarnessKind::Codex,
        path: path.to_path_buf(),
        cwd,
        title: first_prompt,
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
        entrypoint,
        first_prompt: agent.turns.first().map(|t| t.prompt.clone()),
    };
    Ok(ParsedSession { summary, root: Some(agent) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str, body: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("agentdeck-test-{}-{name}", std::process::id()));
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn parses_rollout() {
        let body = concat!(
            r#"{"timestamp":"2026-07-09T00:55:13.242Z","type":"session_meta","payload":{"id":"019f445f-224b-70a2-ba0e-a20332c5f851","timestamp":"2026-07-09T00:55:13.227Z","cwd":"/tmp/proj","originator":"codex_cli_rs","cli_version":"0.42.0","instructions":null}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:13.242Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>\n<cwd>/tmp/proj</cwd>\n</environment_context>"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:14.000Z","type":"turn_context","payload":{"cwd":"/tmp/proj","model":"gpt-5-codex","effort":"medium"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:14.100Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"fix the failing test"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:16.000Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"bash\",\"-lc\",\"cargo test\"]}","call_id":"call_1"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:19.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"{\"output\":\"test result: FAILED\",\"metadata\":{\"exit_code\":101}}"}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:20.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":5000,"cached_input_tokens":4000,"output_tokens":300,"reasoning_output_tokens":100,"total_tokens":5300},"last_token_usage":{"input_tokens":5000,"cached_input_tokens":4000,"output_tokens":300,"reasoning_output_tokens":100,"total_tokens":5300}}}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:21.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fixed the test."}]}}"#,
            "\n",
            r#"{"timestamp":"2026-07-09T00:55:21.500Z","type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Fixed the test."}}"#,
            "\n",
        );
        let p = tmp("rollout.jsonl", body);
        let parsed = parse(&p).unwrap();
        let s = &parsed.summary;
        assert_eq!(s.id, "019f445f-224b-70a2-ba0e-a20332c5f851");
        assert_eq!(s.cwd, "/tmp/proj");
        assert_eq!(s.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(s.turns, 1);
        assert_eq!(s.tool_calls, 1);
        assert_eq!(s.usage.input, 1000);
        assert_eq!(s.usage.cache_read, 4000);
        assert_eq!(s.usage.output, 300);
        assert!(s.cost_usd > 0.0);
        assert_eq!(s.state, SessionState::WaitingForUser);
        let root = parsed.root.unwrap();
        let tc = &root.turns[0].tool_calls[0];
        assert_eq!(tc.name, "shell");
        assert_eq!(tc.summary, "bash -lc cargo test");
        assert!(tc.is_error);
        assert_eq!(tc.result.as_deref(), Some("test result: FAILED"));
        assert_eq!(root.turns[0].assistant_text, "Fixed the test.");
        let _ = std::fs::remove_file(p);
    }
}

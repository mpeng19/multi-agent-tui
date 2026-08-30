//! Model pricing (USD per 1M tokens) and cost computation.
//!
//! Anthropic prices are first-party API rates. Cache reads cost 0.1x input,
//! cache writes 1.25x (5-minute TTL) or 2x (1-hour TTL).
//! Override or extend via `[pricing."model-id"]` tables in the config file.

use crate::model::Usage;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

#[derive(Debug, Clone, Copy)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl Price {
    const fn anthropic(input: f64, output: f64) -> Self {
        Price { input, output, cache_read: input * 0.1, cache_write: input * 1.25 }
    }
    const fn openai(input: f64, output: f64, cached: f64) -> Self {
        Price { input, output, cache_read: cached, cache_write: input }
    }
}

/// (prefix, price). Matched by longest prefix on the normalised model id.
const TABLE: &[(&str, Price)] = &[
    ("claude-fable-5", Price::anthropic(10.0, 50.0)),
    ("claude-mythos-5", Price::anthropic(10.0, 50.0)),
    ("claude-mythos-preview", Price::anthropic(10.0, 50.0)),
    ("claude-opus-5", Price::anthropic(5.0, 25.0)),
    ("claude-opus-4-8", Price::anthropic(5.0, 25.0)),
    ("claude-opus-4-7", Price::anthropic(5.0, 25.0)),
    ("claude-opus-4-6", Price::anthropic(5.0, 25.0)),
    ("claude-opus-4-5", Price::anthropic(5.0, 25.0)),
    ("claude-opus-4-1", Price::anthropic(15.0, 75.0)),
    ("claude-opus-4", Price::anthropic(15.0, 75.0)),
    ("claude-3-opus", Price::anthropic(15.0, 75.0)),
    ("claude-sonnet-5", Price::anthropic(2.0, 10.0)),
    ("claude-sonnet-4-6", Price::anthropic(3.0, 15.0)),
    ("claude-sonnet-4-5", Price::anthropic(3.0, 15.0)),
    ("claude-sonnet-4", Price::anthropic(3.0, 15.0)),
    ("claude-3-7-sonnet", Price::anthropic(3.0, 15.0)),
    ("claude-3-5-sonnet", Price::anthropic(3.0, 15.0)),
    ("claude-haiku-4-5", Price::anthropic(1.0, 5.0)),
    ("claude-3-5-haiku", Price::anthropic(0.8, 4.0)),
    ("claude-3-haiku", Price::anthropic(0.25, 1.25)),
    // OpenAI (Codex)
    ("gpt-5-codex", Price::openai(1.25, 10.0, 0.125)),
    ("gpt-5.1-codex", Price::openai(1.25, 10.0, 0.125)),
    ("gpt-5.2-codex", Price::openai(1.25, 10.0, 0.125)),
    ("gpt-5-mini", Price::openai(0.25, 2.0, 0.025)),
    ("gpt-5-nano", Price::openai(0.05, 0.4, 0.005)),
    ("gpt-5", Price::openai(1.25, 10.0, 0.125)),
    ("gpt-4.1-mini", Price::openai(0.4, 1.6, 0.1)),
    ("gpt-4.1", Price::openai(2.0, 8.0, 0.5)),
    ("codex-mini", Price::openai(1.5, 6.0, 0.375)),
    ("o4-mini", Price::openai(1.1, 4.4, 0.275)),
    ("o3-pro", Price::openai(20.0, 80.0, 20.0)),
    ("o3", Price::openai(2.0, 8.0, 0.5)),
];

/// Family fallbacks when no prefix matches (e.g. "opus" in a Bedrock/Vertex id).
const FAMILY: &[(&str, Price)] = &[
    ("fable", Price::anthropic(10.0, 50.0)),
    ("mythos", Price::anthropic(10.0, 50.0)),
    ("opus", Price::anthropic(5.0, 25.0)),
    ("sonnet", Price::anthropic(3.0, 15.0)),
    ("haiku", Price::anthropic(1.0, 5.0)),
    ("gpt-5", Price::openai(1.25, 10.0, 0.125)),
    ("codex", Price::openai(1.25, 10.0, 0.125)),
];

fn overrides() -> &'static RwLock<HashMap<String, Price>> {
    static O: OnceLock<RwLock<HashMap<String, Price>>> = OnceLock::new();
    O.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn set_overrides(map: HashMap<String, Price>) {
    *overrides().write().unwrap() = map;
}

fn normalise(model: &str) -> String {
    let m = model.to_ascii_lowercase();
    // "openai/gpt-5" -> "gpt-5"; "…-v1:0" -> "…-v1"
    let m = m.rsplit('/').next().unwrap_or(&m);
    let m = m.split(':').next().unwrap_or(m);
    // Bedrock: "us.anthropic.claude-…" / "anthropic.claude-…"
    let m = m.strip_prefix("us.anthropic.").or(m.strip_prefix("eu.anthropic.")).or(m.strip_prefix("anthropic.")).unwrap_or(m);
    // Vertex: "claude-opus-4-5@20251101"
    m.split('@').next().unwrap_or(m).to_string()
}

pub fn lookup(model: &str) -> Option<Price> {
    let m = normalise(model);
    if let Some(p) = overrides().read().unwrap().get(&m) {
        return Some(*p);
    }
    let mut best: Option<(usize, Price)> = None;
    for (prefix, price) in TABLE {
        if m.starts_with(prefix) {
            if best.map(|(l, _)| prefix.len() > l).unwrap_or(true) {
                best = Some((prefix.len(), *price));
            }
        }
    }
    if let Some((_, p)) = best {
        return Some(p);
    }
    FAMILY.iter().find(|(f, _)| m.contains(f)).map(|(_, p)| *p)
}

/// Cost in USD for a usage record on a model. `None` if the model is unknown.
pub fn cost(model: Option<&str>, u: &Usage) -> Option<f64> {
    let p = lookup(model?)?;
    let per = 1e-6;
    let cw_5m = u.cache_write.saturating_sub(u.cache_write_1h);
    let cw_1h = u.cache_write_1h;
    Some(
        u.input as f64 * p.input * per
            + u.cache_read as f64 * p.cache_read * per
            + cw_5m as f64 * p.cache_write * per
            + cw_1h as f64 * (p.cache_write * 1.6) * per // 2x vs 1.25x
            + u.output as f64 * p.output * per,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefix_match() {
        assert_eq!(lookup("claude-opus-5").unwrap().input, 5.0);
        assert_eq!(lookup("claude-opus-4-1-20250805").unwrap().input, 15.0);
        assert_eq!(lookup("claude-sonnet-4-5-20250929").unwrap().input, 3.0);
        assert_eq!(lookup("us.anthropic.claude-opus-4-6-v1:0").unwrap().input, 5.0);
        assert_eq!(lookup("gpt-5-codex").unwrap().output, 10.0);
        assert!(lookup("llama-3").is_none());
    }
}

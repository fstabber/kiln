//! Usage counters from local CLI session logs. Conversation content is discarded.
use kiln_core::{usage::parse_timestamp, Agent};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

#[derive(Clone, Debug, Default)]
pub struct UsageRecord {
    pub at: u64,
    pub agent: Agent,
    pub session: String,
    pub model: String,
    pub input: u64,
    pub cached: u64,
    pub written: u64,
    pub output: u64,
    pub cost: Option<f64>,
}
impl UsageRecord {
    pub fn tokens(&self) -> u64 {
        self.input + self.cached + self.written + self.output
    }
}

pub fn read() -> Result<Vec<UsageRecord>, String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).ok_or("Home directory unavailable")?;
    let home = std::path::PathBuf::from(home);
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    let codex = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    let mut records = Vec::new();
    let mut messages = HashMap::new();
    for (root, agent) in [
        (claude.join("projects"), Agent::Claude),
        (codex.join("sessions"), Agent::Codex),
        (codex.join("archived_sessions"), Agent::Codex),
    ] {
        scan(&root, agent, &mut records, &mut messages, 0)?;
    }
    records.extend(messages.into_values());
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(90 * 86400);
    records.retain(|r| r.at >= since);
    records.sort_by(|a, b| {
        (
            a.agent.label(),
            &a.session,
            a.at,
            &a.model,
            a.input,
            a.cached,
            a.written,
            a.output,
        )
            .cmp(&(
                b.agent.label(),
                &b.session,
                b.at,
                &b.model,
                b.input,
                b.cached,
                b.written,
                b.output,
            ))
    });
    records.dedup_by(|a, b| {
        a.agent == b.agent
            && a.session == b.session
            && a.at == b.at
            && a.model == b.model
            && a.input == b.input
            && a.cached == b.cached
            && a.written == b.written
            && a.output == b.output
    });
    Ok(records)
}
fn scan(
    root: &Path,
    agent: Agent,
    records: &mut Vec<UsageRecord>,
    messages: &mut HashMap<String, UsageRecord>,
    depth: usize,
) -> Result<(), String> {
    if depth > 12 || !root.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(root).map_err(|e| format!("Could not read local usage: {e}"))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let path = entry.path();
        if kind.is_dir() {
            scan(&path, agent, records, messages, depth + 1)?;
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
            if entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age.as_secs() > 91 * 86400)
            {
                continue;
            }
            let file =
                fs::File::open(&path).map_err(|e| format!("Could not read local usage: {e}"))?;
            reduce(
                BufReader::new(file).lines().map_while(Result::ok),
                agent,
                &path.to_string_lossy(),
                records,
                messages,
            );
        }
    }
    Ok(())
}
fn reduce(
    lines: impl Iterator<Item = String>,
    agent: Agent,
    fallback_session: &str,
    records: &mut Vec<UsageRecord>,
    messages: &mut HashMap<String, UsageRecord>,
) {
    let mut model = "Unknown model".to_string();
    let mut session = fallback_session.to_string();
    let mut previous = [0u64; 4];
    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let p = &v["payload"];
        if agent == Agent::Codex {
            if v["type"] == "session_meta" {
                if let Some(id) = p["id"].as_str() {
                    session = id.into();
                }
            }
            if v["type"] == "turn_context" {
                if let Some(name) = p["model"].as_str() {
                    model = name.into();
                }
            }
            if p["type"] != "token_count" {
                continue;
            }
            let u = &p["info"]["total_token_usage"];
            let Some(input) = u["input_tokens"].as_u64() else {
                continue;
            };
            let current = [
                input,
                number(u, "cached_input_tokens"),
                number(u, "cache_write_input_tokens"),
                number(u, "output_tokens"),
            ];
            let delta = if current[0] < previous[0] {
                current
            } else {
                std::array::from_fn::<_, 4, _>(|i| current[i].saturating_sub(previous[i]))
            };
            previous = current;
            if delta.iter().all(|n| *n == 0) {
                continue;
            }
            let Some(at) = v["timestamp"].as_str().and_then(parse_timestamp) else {
                continue;
            };
            records.push(UsageRecord {
                at,
                agent,
                session: session.clone(),
                model: model.clone(),
                input: delta[0].saturating_sub(delta[1]).saturating_sub(delta[2]),
                cached: delta[1],
                written: delta[2],
                output: delta[3],
                cost: None,
            });
        } else if v["type"] == "assistant" {
            let m = &v["message"];
            let u = &m["usage"];
            if !u.is_object() {
                continue;
            }
            let Some(id) = m["id"].as_str() else { continue };
            let Some(at) = v["timestamp"].as_str().and_then(parse_timestamp) else {
                continue;
            };
            let session = v["sessionId"]
                .as_str()
                .unwrap_or(fallback_session)
                .to_string();
            let record = UsageRecord {
                at,
                agent,
                session: session.clone(),
                model: m["model"].as_str().unwrap_or("Unknown model").into(),
                input: number(u, "input_tokens"),
                cached: number(u, "cache_read_input_tokens"),
                written: number(u, "cache_creation_input_tokens"),
                output: number(u, "output_tokens"),
                cost: v["costUSD"].as_f64().filter(|v| v.is_finite() && *v >= 0.),
            };
            messages.insert(format!("{session}/{id}"), record);
        }
    }
}
fn number(v: &Value, key: &str) -> u64 {
    v[key].as_u64().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cumulative_codex_events_are_counted_once() {
        let event = |n| {
            serde_json::json!({"timestamp":"2026-11-29T10:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":n,"cached_input_tokens":10,"output_tokens":5}}}}).to_string()
        };
        let mut records = vec![];
        reduce(
            [event(100), event(100), event(150)].into_iter(),
            Agent::Codex,
            "test",
            &mut records,
            &mut HashMap::new(),
        );
        assert_eq!(records.iter().map(UsageRecord::tokens).sum::<u64>(), 155);
        assert_eq!(records.len(), 2);
    }
    #[test]
    fn claude_message_chunks_are_deduplicated() {
        let event = |n| {
            serde_json::json!({"type":"assistant","timestamp":"2026-11-29T10:00:00Z","message":{"id":"msg1","usage":{"input_tokens":10,"output_tokens":n}}}).to_string()
        };
        let mut messages = HashMap::new();
        reduce(
            [event(1), event(5)].into_iter(),
            Agent::Claude,
            "test",
            &mut vec![],
            &mut messages,
        );
        assert_eq!(messages.values().map(UsageRecord::tokens).sum::<u64>(), 15);
    }
}

//! Subscription usage limits, read from each provider's own CLI without starting a turn.

use kiln_core::usage::{parse_timestamp, window_label, SubscriptionUsage, UsageReset, UsageResets, UsageWindow};
use kiln_core::Agent;
use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// How long a provider may take to report usage.
const TIMEOUT: Duration = Duration::from_secs(20);
/// How long a provider whose input has closed may take to exit before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(2);
const CLAUDE_REQUEST: &str = "kiln-usage";
const CODEX_REQUEST: u64 = 2;

/// Ask the provider how much of the signed-in subscription is used. The error
/// is a sentence to show in place of the limits.
pub fn read(agent: Agent) -> Result<SubscriptionUsage, String> {
    let (cmd, requests) = match agent {
        Agent::Claude => (claude_command(), vec![
            json!({ "type": "control_request", "request_id": "kiln-init", "request": { "subtype": "initialize" } }),
            // Rate limits only: the behaviours section scans a week of local transcripts.
            json!({ "type": "control_request", "request_id": CLAUDE_REQUEST,
                "request": { "subtype": "get_usage", "skip_behaviors": true } }),
        ]),
        Agent::Codex => (codex_command(), vec![
            json!({ "id": 1, "method": "initialize",
                "params": { "clientInfo": { "name": "kiln", "version": env!("CARGO_PKG_VERSION") } } }),
            json!({ "method": "initialized" }),
            json!({ "id": CODEX_REQUEST, "method": "account/rateLimits/read" }),
        ]),
        Agent::Antigravity => (antigravity_command(), vec![]),
        Agent::OpenCode | Agent::Acp(_) => return Err(format!("{} does not report subscription limits to Kiln.", agent.name())),
    };
    let is_answer = |message: &Value| match agent {
        Agent::Claude => message["type"] == "control_response" && message["response"]["request_id"] == CLAUDE_REQUEST,
        Agent::Codex => message["id"] == CODEX_REQUEST,
        Agent::Antigravity => message["command"]["name"] == "usage" || message["status"].is_string(),
        Agent::OpenCode | Agent::Acp(_) => false,
    };
    let answer = ask(cmd, &requests, is_answer).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => format!("{} is not installed.", agent.name()),
        io::ErrorKind::Other => format!("{} {e}.", agent.name()),
        _ => format!("{} could not report usage ({e}).", agent.name()),
    })?;
    match agent {
        Agent::Claude => claude_usage(&answer),
        Agent::Codex => codex_usage(&answer),
        Agent::Antigravity => antigravity_usage(&answer),
        Agent::OpenCode | Agent::Acp(_) => Err(format!("{} does not report subscription limits to Kiln.", agent.name())),
    }
}

/// Redeem one free banked reset. The caller retains the key if the result is uncertain.
pub fn redeem_codex_reset(credit_id: Option<&str>, key: &str) -> Result<String, String> {
    let answer = ask(codex_command(), &[
        json!({ "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "kiln", "version": env!("CARGO_PKG_VERSION") } } }),
        json!({ "method": "initialized" }),
        json!({ "id": 2, "method": "account/rateLimitResetCredit/consume", "params": { "creditId": credit_id, "idempotencyKey": key } }),
    ], |m| m["id"] == 2).map_err(|_| "Could not confirm the reset. Refresh usage before retrying; retrying this reset uses the same request key.".to_string())?;
    reset_outcome(&answer)
}

fn reset_outcome(answer: &Value) -> Result<String, String> {
    if let Some(error) = answer["error"]["message"].as_str() {
        return Err(format!("Codex could not redeem the reset: {error}"));
    }
    match answer["result"]["outcome"].as_str() {
        Some("reset" | "alreadyRedeemed") => Ok("Reset redeemed. Usage may take a moment to update.".into()),
        Some("nothingToReset") => Ok("No allowance is eligible for a reset. Your reset was not used.".into()),
        Some("noCredit") => Ok("No banked resets are available.".into()),
        _ => Err("Codex returned an unknown reset result. Refresh usage before trying again.".into()),
    }
}

pub(crate) fn claude_command() -> Command {
    let mut cmd = crate::process::command("claude");
    // Away from any project, so no project settings or hooks apply.
    cmd.current_dir(std::env::temp_dir())
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .args(["--no-session-persistence", "--strict-mcp-config"])
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env("DISABLE_BUG_COMMAND", "1")
        // Claude Code reads usage only while nonessential traffic is allowed.
        // The variables above still keep its telemetry and reports off.
        .env_remove("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC");
    cmd
}

fn antigravity_command() -> Command {
    let mut cmd = crate::process::command("agy");
    cmd.current_dir(std::env::temp_dir()).args(["usage", "--json"]);
    cmd
}

pub(crate) fn codex_command() -> Command {
    let mut cmd = crate::process::command("codex");
    cmd.current_dir(std::env::temp_dir()).args([
        "app-server", "--listen", "stdio://",
        "-c", "analytics.enabled=false",
        "-c", "feedback.enabled=false",
    ]);
    cmd
}

/// Send `requests` to a provider and return the first message it answers
/// with that `is_answer` accepts. The provider is ended before this returns.
pub(crate) fn ask(mut cmd: Command, requests: &[Value], is_answer: impl Fn(&Value) -> bool) -> io::Result<Value> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut input = child.stdin.take().expect("piped stdin");
    let output = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if let Ok(message) = serde_json::from_str::<Value>(&line) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        }
    });
    let answer = (|| {
        for request in requests {
            writeln!(input, "{request}")?;
        }
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(message) if is_answer(&message) => return Ok(message),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return Err(io::Error::other("did not report usage in time")),
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("exited before reporting usage")),
            }
        }
    })();
    // End of input asks both providers to exit.
    drop(input);
    let grace = Instant::now() + EXIT_GRACE;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < grace {
        thread::sleep(Duration::from_millis(20));
    }
    // The child has not been reaped, so it still owns its id; kill does nothing once it has exited.
    let _ = child.kill();
    let _ = child.wait();
    answer
}

/// The windows in Claude's `get_usage` reply.
fn claude_usage(answer: &Value) -> Result<SubscriptionUsage, String> {
    let response = &answer["response"];
    if response["subtype"] == "error" {
        let error = response["error"].as_str().unwrap_or("an unknown error");
        return Err(format!("Claude Code could not report usage: {error}."));
    }
    let usage = &response["response"];
    if usage["rate_limits_available"] == false {
        return Err("This Claude account has no subscription limits.".into());
    }
    let limits = &usage["rate_limits"];
    if limits.is_null() {
        return Err("Claude Code could not fetch usage from your subscription.".into());
    }
    let windows = match limits["limits"].as_array() {
        // The server's own rows, which name every meter that applies.
        Some(rows) => rows.iter().filter_map(claude_row).collect(),
        None => [("five_hour", 300), ("seven_day", 10_080)].into_iter().filter_map(|(key, minutes)| {
            let window = &limits[key];
            Some(UsageWindow {
                label: window_label(minutes),
                used_percent: percent(&window["utilization"])?,
                resets_at: window["resets_at"].as_str().and_then(parse_timestamp),
                minutes: Some(minutes),
            })
        }).collect(),
    };
    Ok(SubscriptionUsage { plan: usage["subscription_type"].as_str().map(Into::into), windows, resets: None })
}

fn claude_row(row: &Value) -> Option<UsageWindow> {
    let group = row["group"].as_str().unwrap_or_default();
    let minutes = match group {
        "session" => Some(300),
        "weekly" => Some(10_080),
        _ => None,
    };
    let mut label = minutes.map_or_else(|| capitalized(group), window_label);
    let scope = &row["scope"];
    if let Some(name) = scope["model"]["display_name"].as_str().or(scope["surface"]["display_name"].as_str()) {
        label = format!("{label} · {name}");
    }
    Some(UsageWindow {
        label,
        used_percent: percent(&row["percent"])?,
        resets_at: row["resets_at"].as_str().and_then(parse_timestamp),
        minutes,
    })
}

/// The windows in Codex's `account/rateLimits/read` reply.
fn codex_usage(answer: &Value) -> Result<SubscriptionUsage, String> {
    if let Some(error) = answer["error"]["message"].as_str() {
        return Err(format!("Codex could not report usage: {error}."));
    }
    let result = &answer["result"];
    let main = &result["rateLimits"];
    let main_id = main["limitId"].as_str().unwrap_or("codex");
    let mut windows = codex_windows(main, None);
    // Allowances of their own, such as one for a single model.
    for (id, snapshot) in result["rateLimitsByLimitId"].as_object().into_iter().flatten() {
        if id != main_id {
            windows.extend(codex_windows(snapshot, Some(snapshot["limitName"].as_str().unwrap_or(id))));
        }
    }
    if windows.is_empty() {
        return Err("Codex reports no usage limits for this account.".into());
    }
    let resets = result["rateLimitResetCredits"]["availableCount"].as_u64().map(|available| UsageResets {
        available,
        credits: result["rateLimitResetCredits"]["credits"].as_array().into_iter().flatten()
            .filter(|credit| credit["status"] == "available" && credit["resetType"] == "codexRateLimits")
            .filter_map(|credit| Some(UsageReset {
                id: credit["id"].as_str()?.into(),
                title: credit["title"].as_str().unwrap_or("Codex allowance reset").into(),
                description: credit["description"].as_str().map(Into::into),
                expires_at: credit["expiresAt"].as_u64(),
            })).collect(),
    });
    Ok(SubscriptionUsage { plan: main["planType"].as_str().map(Into::into), windows, resets })
}

/// The quota buckets `agy usage --json` reports, one pair per model group.
fn antigravity_usage(answer: &Value) -> Result<SubscriptionUsage, String> {
    if answer["status"] != "SUCCESS" {
        return Err("Antigravity could not report usage. Sign in with the Antigravity CLI and refresh.".into());
    }
    let mut windows = Vec::new();
    for group in answer["command"]["data"]["groups"].as_array().into_iter().flatten() {
        let name = group["name"].as_str().unwrap_or("Antigravity");
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let minutes = match bucket["window"].as_str() {
                Some("5h") => 300,
                Some("weekly") => 10_080,
                _ => continue,
            };
            let Some(left) = bucket["remaining_fraction"].as_f64() else { continue };
            windows.push(UsageWindow {
                label: format!("{name} · {}", window_label(minutes)),
                used_percent: percent(&json!((1. - left) * 100.)).unwrap_or(0),
                resets_at: bucket["reset_time"].as_str().and_then(parse_timestamp),
                minutes: Some(minutes),
            });
        }
    }
    if windows.is_empty() {
        return Err("Antigravity reports no usage limits for this account.".into());
    }
    Ok(SubscriptionUsage { plan: None, windows, resets: None })
}

fn codex_windows(snapshot: &Value, name: Option<&str>) -> Vec<UsageWindow> {
    ["primary", "secondary"].into_iter().filter_map(|key| {
        let window = &snapshot[key];
        let minutes = window["windowDurationMins"].as_u64();
        let label = minutes.map_or_else(|| capitalized(key), window_label);
        Some(UsageWindow {
            label: name.map_or_else(|| label.clone(), |name| format!("{name} · {label}")),
            used_percent: percent(&window["usedPercent"])?,
            resets_at: window["resetsAt"].as_u64(),
            minutes,
        })
    }).collect()
}

fn percent(value: &Value) -> Option<u8> {
    Some(value.as_f64()?.round().clamp(0., 100.) as u8)
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_antigravity_groups_and_windows() {
        let answer = json!({ "status": "SUCCESS", "command": { "name": "usage", "data": { "groups": [
            { "name": "Gemini Models", "buckets": [
                { "window": "weekly", "remaining_fraction": 0.75, "reset_time": "1970-01-01T00:00:10Z" },
                { "window": "5h", "remaining_fraction": 0, "reset_time": "1970-01-01T00:00:05Z" },
                { "window": "monthly", "remaining_fraction": 1 },
            ] },
        ] } } });
        let usage = antigravity_usage(&answer).unwrap();
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "Gemini Models · Weekly");
        assert_eq!(usage.windows[0].used_percent, 25);
        assert_eq!(usage.windows[1].used_percent, 100);
        assert_eq!(usage.windows[1].resets_at, Some(5));
        assert!(antigravity_usage(&json!({ "status": "ERROR" })).is_err());
    }

    #[test]
    fn reads_banked_resets_without_confusing_unknown_with_empty() {
        let mut answer = json!({ "result": { "rateLimits": {
            "primary": { "usedPercent": 95 }
        } } });
        assert!(codex_usage(&answer).unwrap().resets.is_none());
        answer["result"]["rateLimitResetCredits"] = json!({ "availableCount": 3, "credits": [
            { "id": "one", "status": "available", "resetType": "codexRateLimits", "title": "Full reset", "expiresAt": 2000 },
            { "id": "used", "status": "redeemed", "resetType": "codexRateLimits" },
            { "id": "future", "status": "available", "resetType": "unknown" }
        ] });
        let resets = codex_usage(&answer).unwrap().resets.unwrap();
        assert_eq!(resets.available, 3);
        assert_eq!(resets.credits.len(), 1);
        assert_eq!(resets.credits[0].id, "one");
        assert_eq!(resets.credits[0].expires_at, Some(2000));
        answer["result"]["rateLimitResetCredits"] = json!({ "availableCount": 2, "credits": null });
        let resets = codex_usage(&answer).unwrap().resets.unwrap();
        assert_eq!(resets.available, 2);
        assert!(resets.credits.is_empty());
    }

    #[test]
    fn explains_reset_results_and_does_not_assume_success() {
        for outcome in ["reset", "alreadyRedeemed", "nothingToReset", "noCredit"] {
            assert!(reset_outcome(&json!({ "result": { "outcome": outcome } })).is_ok());
        }
        assert!(reset_outcome(&json!({ "result": {} })).is_err());
        assert!(reset_outcome(&json!({ "error": { "message": "Not eligible" } })).unwrap_err().contains("Not eligible"));
    }

    #[test]
    fn reads_claude_usage_rows() {
        let answer = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": CLAUDE_REQUEST,
            "response": { "subscription_type": "pro", "rate_limits_available": true, "rate_limits": {
                "five_hour": { "utilization": 8, "resets_at": "2026-11-29T14:39:59.990584+00:00" },
                "limits": [
                    { "kind": "session", "group": "session", "percent": 8,
                      "resets_at": "2026-11-29T14:39:59.990584+00:00", "scope": null },
                    { "kind": "weekly_all", "group": "weekly", "percent": 23,
                      "resets_at": "2026-12-04T11:59:59.990602+00:00", "scope": null },
                    { "kind": "weekly_scoped", "group": "weekly", "percent": 40.6, "resets_at": null,
                      "scope": { "model": { "display_name": "Opus" } } },
                ],
            } } } });
        let usage = claude_usage(&answer).unwrap();
        assert_eq!(usage.plan.as_deref(), Some("pro"));
        assert_eq!(usage.windows, vec![
            UsageWindow { label: "5-hour".into(), used_percent: 8, resets_at: Some(1_795_963_199), minutes: Some(300) },
            UsageWindow { label: "Weekly".into(), used_percent: 23, resets_at: Some(1_796_385_599), minutes: Some(10_080) },
            UsageWindow { label: "Weekly · Opus".into(), used_percent: 41, resets_at: None, minutes: Some(10_080) },
        ]);
    }

    #[test]
    fn reads_claude_windows_without_rows() {
        let answer = json!({ "response": { "subtype": "success", "response": { "rate_limits_available": true,
            "rate_limits": { "five_hour": null, "seven_day": { "utilization": 50, "resets_at": null } } } } });
        let windows = claude_usage(&answer).unwrap().windows;
        assert_eq!(windows, vec![UsageWindow { label: "Weekly".into(), used_percent: 50, resets_at: None, minutes: Some(10_080) }]);
    }

    #[test]
    fn explains_missing_claude_usage() {
        let answer = |usage| json!({ "response": { "subtype": "success", "response": usage } });
        assert_eq!(claude_usage(&answer(json!({ "rate_limits_available": false, "rate_limits": null }))),
            Err("This Claude account has no subscription limits.".into()));
        assert_eq!(claude_usage(&answer(json!({ "rate_limits_available": true, "rate_limits": null }))),
            Err("Claude Code could not fetch usage from your subscription.".into()));
        assert_eq!(claude_usage(&json!({ "response": { "subtype": "error", "error": "Unsupported request" } })),
            Err("Claude Code could not report usage: Unsupported request.".into()));
    }

    #[test]
    fn reads_codex_rate_limits() {
        let snapshot = |id: &str, name: Value| json!({ "limitId": id, "limitName": name, "planType": "plus",
            "primary": { "usedPercent": 33, "windowDurationMins": 300, "resetsAt": 1_795_958_534 },
            "secondary": { "usedPercent": 50, "windowDurationMins": 10_080, "resetsAt": 1_796_149_100 } });
        let answer = json!({ "id": CODEX_REQUEST, "result": {
            "rateLimits": snapshot("codex", Value::Null),
            "rateLimitsByLimitId": { "codex": snapshot("codex", Value::Null), "spark": snapshot("spark", json!("Spark")) },
        } });
        let usage = codex_usage(&answer).unwrap();
        assert_eq!(usage.plan.as_deref(), Some("plus"));
        let labels: Vec<_> = usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["5-hour", "Weekly", "Spark · 5-hour", "Spark · Weekly"]);
        assert_eq!(usage.windows[0], UsageWindow { label: "5-hour".into(), used_percent: 33,
            resets_at: Some(1_795_958_534), minutes: Some(300) });
    }

    #[test]
    fn explains_missing_codex_usage() {
        let error = json!({ "id": CODEX_REQUEST, "error": { "code": -32600, "message": "not signed in with ChatGPT" } });
        assert_eq!(codex_usage(&error), Err("Codex could not report usage: not signed in with ChatGPT.".into()));
        let empty = json!({ "id": CODEX_REQUEST, "result": { "rateLimits": { "primary": null, "secondary": null } } });
        assert_eq!(codex_usage(&empty), Err("Codex reports no usage limits for this account.".into()));
    }

    #[test]
    fn asks_until_the_answer_and_ends_the_provider() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", r#"read request; echo 'not json'; echo '{"id":1}'; echo '{"id":2,"ok":true}'; exec sleep 60"#]);
        let start = Instant::now();
        let answer = ask(cmd, &[json!({ "id": 2 })], |m| m["id"] == 2).unwrap();
        assert_eq!(answer["ok"], true);
        assert!(start.elapsed() < Duration::from_secs(10), "it should not wait for the provider to exit on its own");
    }

    #[test]
    fn a_provider_that_exits_without_answering_is_an_error() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read request; echo '{}'"]);
        let error = ask(cmd, &[json!({})], |m| m["id"] == 2).unwrap_err();
        assert_eq!(error.to_string(), "exited before reporting usage");
    }
}

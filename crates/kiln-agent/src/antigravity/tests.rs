use super::*;

const START: &str = r#"
    IFS= read -r line
    case "$line" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
    case "$line" in *'"elicitation":{"form":{}}'*) ;; *) exit 1 ;; esac
    echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}'
"#;

fn fixture(
    script: &str,
    resume: Option<&str>,
    model: &str,
) -> (Process, Client, async_channel::Receiver<AgentEvent>) {
    let dir = std::env::temp_dir();
    let turn = Turn {
        dir,
        prompt: "Hello".into(),
        attachments: vec![],
        permission_mode: PermissionMode::Manual,
        resume: resume.map(str::to_owned),
        model: model.into(),
        policy: Policy::default(),
        compact: false,
    };
    let mut command = Command::new("sh");
    command.args(["-c", &format!("{START}\n{script}")]);
    run_command(command, turn).unwrap()
}

#[test]
fn resumes_and_applies_config_before_prompting() {
    let (_, _, events) = fixture(
        r#"
        IFS= read -r line
        case "$line" in *'"method":"session/resume"'*'"sessionId":"previous"'*) ;; *) exit 1 ;; esac
        echo '{"jsonrpc":"2.0","id":2,"result":{"configOptions":[{"id":"model","currentValue":"one","options":[{"value":"two","name":"Model Two"}]},{"id":"mode","currentValue":"accept-edits"}]}}'
        IFS= read -r line
        case "$line" in *'"method":"session/set_mode"'*'"modeId":"default"'*) ;; *) exit 1 ;; esac
        echo '{"jsonrpc":"2.0","id":3,"result":{}}'
        IFS= read -r line
        case "$line" in *'"method":"session/set_config_option"'*'"value":"two"'*) ;; *) exit 1 ;; esac
        echo '{"jsonrpc":"2.0","id":4,"result":{}}'
        IFS= read -r line
        case "$line" in *'"method":"session/prompt"'*) ;; *) exit 1 ;; esac
        case "$line" in *'"text":"Hello"'*) ;; *) exit 1 ;; esac
        case "$line" in *'"sessionId":"previous"'*) ;; *) exit 1 ;; esac
        echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"previous","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hi"}}}}'
        echo '{"jsonrpc":"2.0","id":5,"result":{"stopReason":"end_turn"}}'
    "#,
        Some("previous"),
        "two",
    );
    let received: Vec<_> = std::iter::from_fn(|| events.recv_blocking().ok()).collect();
    assert!(matches!(&received[0], AgentEvent::Models(models) if models.len() == 1 && models[0].name == "Model Two"));
    assert!(received.contains(&AgentEvent::Session("previous".into())));
    assert!(received.contains(&AgentEvent::Model("two".into())));
    assert!(received.contains(&AgentEvent::TextDelta("Hi".into())));
    assert!(received.contains(&AgentEvent::Text("Hi".into())));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

const NEW: &str = r#"
    IFS= read -r line
    case "$line" in *'"method":"session/new"'*) ;; *) exit 1 ;; esac
    echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"new","modes":{"currentModeId":"default"}}}'
    IFS= read -r line
    case "$line" in *'"method":"session/prompt"'*) ;; *) exit 1 ;; esac
"#;

#[test]
fn answers_permissions_and_questions_with_the_servers_ids() {
    let script = format!(
        r#"{NEW}
        echo '{{"jsonrpc":"2.0","id":"permission","method":"session/request_permission","params":{{"sessionId":"new","toolCall":{{"toolCallId":"command","kind":"execute","title":"Run tests"}},"options":[{{"kind":"allow_always","optionId":"always"}},{{"kind":"allow_once","optionId":"run-this-time"}},{{"kind":"reject_once","optionId":"do-not-run"}}]}}}}'
        IFS= read -r line
        case "$line" in *'"id":"permission"'*'"optionId":"run-this-time"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":18,"method":"elicitation/create","params":{{"sessionId":"new","mode":"form","message":"Pick a target","requestedSchema":{{"type":"object","properties":{{"target":{{"type":"string","enum":["all","lib"]}}}}}}}}}}'
        IFS= read -r line
        case "$line" in *'"id":18'*'"action":"accept"'*'"target":"lib"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":5,"result":{{"stopReason":"end_turn"}}}}'
    "#
    );
    let (_, client, events) = fixture(&script, None, Agent::Antigravity.default_model());
    assert_eq!(
        events.recv_blocking().unwrap(),
        AgentEvent::PermissionMode(PermissionMode::Manual)
    );
    assert_eq!(
        events.recv_blocking().unwrap(),
        AgentEvent::Session("new".into())
    );
    let AgentEvent::ApprovalRequested(permission) = events.recv_blocking().unwrap() else {
        panic!("expected permission")
    };
    client.respond(&permission, true).unwrap();
    let AgentEvent::ApprovalRequested(question) = events.recv_blocking().unwrap() else {
        panic!("expected question")
    };
    assert!(client
        .answer(&question, Some(&[vec!["bad".into()]]))
        .is_err());
    client
        .answer(&question, Some(&[vec!["lib".into()]]))
        .unwrap();
    assert_eq!(
        events.recv_blocking().unwrap(),
        AgentEvent::Done { error: None }
    );
}

#[test]
fn stops_the_active_session_through_acp() {
    let script = format!(
        r#"{NEW}
        IFS= read -r line
        case "$line" in *'"method":"session/cancel"'*'"sessionId":"new"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":5,"result":{{"stopReason":"cancelled"}}}}'
    "#
    );
    let (process, client, events) = fixture(&script, None, Agent::Antigravity.default_model());
    events.recv_blocking().unwrap();
    assert_eq!(
        events.recv_blocking().unwrap(),
        AgentEvent::Session("new".into())
    );
    client.stop(&process);
    assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Stopped);
}

#[test]
fn authentication_failure_has_a_recovery_message() {
    let (_, _, events) = fixture(
        r#"
        IFS= read -r line
        echo '{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"Authentication required"}}'
    "#,
        None,
        Agent::Antigravity.default_model(),
    );
    assert!(
        matches!(events.recv_blocking().unwrap(), AgentEvent::Done { error: Some(error) }
        if error.contains("Sign in with the Antigravity CLI"))
    );
}

#[test]
fn parses_cli_models_matching_acp_model_options() {
    let output = "\
gemini-4-neon-high\tGemini 4 Neon (High)
gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)
gemini-4-neon-medium\tGemini 4 Neon (Medium)
gemini-4-neon-low\tGemini 4 Neon (Low)
gemini-4-carbon-medium\tGemini 4 Carbon (Medium)
gemini-4-carbon-high\tGemini 4 Carbon (High)
gemini-4-carbon-low\tGemini 4 Carbon (Low)
gemini-pro-orchestrator-neon\tOrchestrator (Neon)
gemini-pro-orchestrator\tOrchestrator (Carbon)
gemini-3.7-flash-high\tGemini 3.7 Flash (High)
claude-opus-5-5-low\tClaude Opus 5.5 (Low)
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)
claude-opus-5-5-high\tClaude Opus 5.5 (High)
";
    let choices = choices_from_output(output).unwrap();
    let pairs: Vec<_> = choices
        .iter()
        .map(|choice| (choice.id.as_str(), choice.name.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("gemini-4-neon", "Gemini 4 Neon"),
            ("gemini-4-carbon", "Gemini 4 Carbon"),
            ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
            ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
            ("gemini-3.7-flash-high", "Gemini 3.7 Flash (High)"),
            ("claude-opus-5-5", "Claude Opus 5.5"),
        ]
    );
}

#[test]
fn cli_model_discovery_reports_authentication_errors() {
    let mut cmd = Command::new("sh");
    cmd.args([
        "-c",
        "printf 'Fetching available models...\\nError: Authentication required\\n' >&2; exit 1",
    ]);
    let error = models_from_command(cmd).unwrap_err();
    assert!(error.contains("Sign in with the Antigravity CLI"), "{error}");
}

#[test]
fn a_usage_limit_warning_ends_the_turn_as_an_error() {
    let script = format!(
        r#"{NEW}
        echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"new","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"⚠ 5-hour third-party usage limit reached. Resets in 4h50m37s."}}}}}}}}'
        echo '{{"jsonrpc":"2.0","id":5,"result":{{"stopReason":"end_turn"}}}}'
    "#
    );
    let (_, _, events) = fixture(&script, None, Agent::Antigravity.default_model());
    let received: Vec<_> = std::iter::from_fn(|| events.recv_blocking().ok()).collect();
    assert!(!received.iter().any(|e| matches!(e, AgentEvent::TextDelta(_) | AgentEvent::Text(_))));
    assert!(matches!(received.last(), Some(AgentEvent::Done { error: Some(error) })
        if error.starts_with("5-hour third-party usage limit reached")));
}

use super::*;
use kiln_core::acp::AcpId;

fn agent() -> AcpAgent {
    AcpAgent { id: AcpId(7), name: "Dev Agent".into(), program: "dsh".into(), args: vec!["acp".into()], enabled: true }
}

/// Answer `initialize` with `capabilities`, after checking what Kiln sent.
fn start(capabilities: &str) -> String {
    format!(
        r#"
        IFS= read -r line
        case "$line" in *'"method":"initialize"'*'"protocolVersion":1'*) ;; *) exit 1 ;; esac
        case "$line" in *'"terminal":false'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1,"agentCapabilities":{capabilities}}}}}'
        "#
    )
}

fn fixture(
    script: &str,
    resume: Option<&str>,
    model: &str,
    permission_mode: PermissionMode,
    policy: Policy,
) -> async_channel::Receiver<AgentEvent> {
    let turn = Turn {
        agent: agent(),
        dir: std::env::temp_dir(),
        prompt: "Hello".into(),
        attachments: vec![],
        resume: resume.map(str::to_owned),
        model: model.into(),
        options: vec![],
        policy,
        permission_mode,
    };
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    run_command(command, turn).unwrap().2
}

fn events(receiver: async_channel::Receiver<AgentEvent>) -> Vec<AgentEvent> {
    std::iter::from_fn(|| receiver.recv_blocking().ok()).collect()
}

const DEFAULT: &str = "acp-default";

#[test]
fn selects_the_model_option_and_streams_the_reply() {
    let script = format!(
        r#"{}
        IFS= read -r line
        case "$line" in *'"method":"session/new"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s1","configOptions":[{{"id":"llm","category":"model","type":"select","currentValue":"small","options":[{{"value":"small","name":"Small"}},{{"value":"large","name":"Large"}}]}}]}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/set_config_option"'*'"configId":"llm"'*'"value":"large"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":3,"result":{{}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/prompt"'*'"text":"Hello"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Hi"}}}}}}}}'
        echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"tool_call","toolCallId":"t1","kind":"execute","title":"Run","rawInput":{{"command":"ls"}}}}}}}}'
        echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Done"}}}}}}}}'
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start(r#"{"loadSession":true}"#)
    );
    let received = events(fixture(&script, None, "large", PermissionMode::Manual, Policy::default()));
    assert!(received.contains(&AgentEvent::Models(vec![
        kiln_core::ModelChoice { id: "small".into(), name: "Small".into() },
        kiln_core::ModelChoice { id: "large".into(), name: "Large".into() },
    ])));
    assert!(received.contains(&AgentEvent::Model("large".into())));
    assert!(received.contains(&AgentEvent::Session("s1".into())));
    let texts: Vec<_> = received.iter().filter_map(|event| match event {
        AgentEvent::Text(text) => Some(text.as_str()),
        _ => None,
    }).collect();
    assert_eq!(texts, ["Hi", "Done"]);
    assert!(received.iter().any(|event| matches!(event, AgentEvent::Tool { name, input, .. } if name == "Shell" && input == "$ ls")));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

#[test]
fn a_loaded_session_does_not_replay_its_history() {
    let script = format!(
        r#"{}
        IFS= read -r line
        case "$line" in *'"method":"session/load"'*'"sessionId":"old"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"old","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Earlier"}}}}}}}}'
        echo '{{"jsonrpc":"2.0","id":2,"result":{{}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/prompt"'*'"sessionId":"old"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"old","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Now"}}}}}}}}'
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start(r#"{"loadSession":true}"#)
    );
    let received = events(fixture(&script, Some("old"), DEFAULT, PermissionMode::Manual, Policy::default()));
    assert!(received.contains(&AgentEvent::Session("old".into())));
    assert!(received.contains(&AgentEvent::Text("Now".into())));
    assert!(!received.contains(&AgentEvent::Text("Earlier".into())));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

#[test]
fn a_session_the_agent_cannot_pick_up_again_is_not_kept() {
    let script = format!(
        r#"{}
        IFS= read -r line
        case "$line" in *'"method":"session/new"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"once"}}}}'
        IFS= read -r line
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start("{}")
    );
    let received = events(fixture(&script, Some("earlier"), DEFAULT, PermissionMode::Manual, Policy::default()));
    assert!(!received.iter().any(|event| matches!(event, AgentEvent::Session(_))));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

const PERMISSION: &str = r#"
    IFS= read -r line
    echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}'
    IFS= read -r line
    echo '{"jsonrpc":"2.0","id":"ask","method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c","kind":"execute","title":"Run tests"},"options":[{"kind":"allow_always","optionId":"always"},{"kind":"allow_once","optionId":"yes"},{"kind":"reject_once","optionId":"no"}]}}'
"#;

#[test]
fn full_access_answers_permission_requests_itself() {
    let script = format!(
        r#"{}{PERMISSION}
        IFS= read -r line
        case "$line" in *'"id":"ask"'*'"optionId":"yes"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start("{}")
    );
    let received = events(fixture(&script, None, DEFAULT, PermissionMode::FullAccess, Policy::default()));
    assert!(!received.iter().any(|event| matches!(event, AgentEvent::ApprovalRequested(_))));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

#[test]
fn a_denied_capability_is_refused_without_asking() {
    let script = format!(
        r#"{}{PERMISSION}
        IFS= read -r line
        case "$line" in *'"id":"ask"'*'"optionId":"no"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start("{}")
    );
    let policy = Policy { exec: Decision::Deny, ..Policy::default() };
    let received = events(fixture(&script, None, DEFAULT, PermissionMode::FullAccess, policy));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

#[test]
fn manual_permissions_ask_and_answer_with_the_one_time_option() {
    let script = format!(
        r#"{}{PERMISSION}
        IFS= read -r line
        case "$line" in *'"id":"ask"'*'"optionId":"no"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start("{}")
    );
    let turn = Turn {
        agent: agent(),
        dir: std::env::temp_dir(),
        prompt: "Hello".into(),
        attachments: vec![],
        resume: None,
        model: DEFAULT.into(),
        options: vec![],
        policy: Policy::default(),
        permission_mode: PermissionMode::Manual,
    };
    let mut command = Command::new("sh");
    command.args(["-c", &script]);
    let (_process, client, receiver) = run_command(command, turn).unwrap();
    let mut received = vec![];
    while let Ok(event) = receiver.recv_blocking() {
        if let AgentEvent::ApprovalRequested(request) = &event {
            assert_eq!(request.tool, "Shell");
            assert_eq!(request.needs, [kiln_core::policy::Capability::Exec]);
            client.respond(request, false).unwrap();
        }
        received.push(event);
    }
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

#[test]
fn another_protocol_version_is_a_clear_error() {
    let script = r#"
        IFS= read -r line
        echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"agentCapabilities":{}}}'
        sleep 1
    "#;
    let received = events(fixture(script, None, DEFAULT, PermissionMode::Manual, Policy::default()));
    assert!(matches!(received.last(), Some(AgentEvent::Done { error: Some(error) }) if error.contains("ACP version 2")));
}

#[test]
fn a_sign_in_error_points_to_the_agent() {
    let script = format!(
        r#"{}
        IFS= read -r line
        echo '{{"jsonrpc":"2.0","id":2,"error":{{"code":-32000,"message":"Authentication required"}}}}'
        "#,
        start("{}")
    );
    let received = events(fixture(&script, None, DEFAULT, PermissionMode::Manual, Policy::default()));
    assert!(matches!(received.last(), Some(AgentEvent::Done { error: Some(error) }) if error.contains("Dev Agent needs you to sign in")));
}

#[test]
fn an_agent_that_exits_early_names_its_command() {
    let received = events(fixture("exit 0", None, DEFAULT, PermissionMode::Manual, Policy::default()));
    assert!(matches!(received.last(), Some(AgentEvent::Done { error: Some(error) }) if error.contains("`dsh acp`")));
}

#[test]
fn a_model_the_agent_no_longer_offers_is_not_sent() {
    let script = format!(
        r#"{}
        IFS= read -r line
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s","models":{{"currentModelId":"a","availableModels":[{{"modelId":"a","name":"A"}}]}}}}}}'
        sleep 1
        "#,
        start("{}")
    );
    let received = events(fixture(&script, None, "gone", PermissionMode::Manual, Policy::default()));
    assert!(matches!(received.last(), Some(AgentEvent::Done { error: Some(error) }) if error.contains("no longer offered")));
}

#[test]
fn a_check_reports_what_the_agent_supports_without_a_session() {
    let mut command = Command::new("sh");
    command.args(["-c", r#"
        IFS= read -r line
        case "$line" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
        echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"dev","title":"Dev","version":"0.3.1"},"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true}},"authMethods":[{"id":"login","name":"Log in"}]}}'
        IFS= read -r line
        case "$line" in *session*) echo made-a-session >&2 ;; esac
    "#]);
    let report = check_command(command).unwrap();
    assert_eq!(report, Report {
        info: Some("Dev 0.3.1".into()),
        sessions: true,
        images: true,
        documents: false,
        sign_in: vec!["Log in".into()],
    });
    let mut silent = Command::new("sh");
    silent.args(["-c", "echo not json"]);
    assert!(check_command(silent).unwrap_err().contains("did not answer as an ACP agent"));
}

fn with_options(script: &str, options: &[(&str, &str)]) -> Vec<AgentEvent> {
    let turn = Turn {
        agent: agent(),
        dir: std::env::temp_dir(),
        prompt: "Hello".into(),
        attachments: vec![],
        resume: None,
        model: DEFAULT.into(),
        options: options.iter().map(|(id, value)| ((*id).into(), (*value).into())).collect(),
        policy: Policy::default(),
        permission_mode: PermissionMode::Manual,
    };
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    events(run_command(command, turn).unwrap().2)
}

#[test]
fn chosen_options_are_applied_before_the_prompt() {
    let script = format!(
        r#"{}
        IFS= read -r line
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s","configOptions":[{{"id":"effort","name":"Effort","category":"thought_level","type":"select","currentValue":"low","options":[{{"value":"low","name":"Low"}},{{"value":"high","name":"High"}}]}},{{"id":"only","type":"select","currentValue":"x","options":[{{"value":"x","name":"X"}}]}}]}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/set_config_option"'*'"configId":"effort"'*'"value":"high"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":5,"result":{{"configOptions":[{{"id":"effort","name":"Effort","type":"select","currentValue":"high","options":[{{"value":"low","name":"Low"}},{{"value":"high","name":"High"}}]}}]}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/prompt"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start("{}")
    );
    let received = with_options(&script, &[("effort", "high"), ("gone", "1")]);
    let options: Vec<_> = received.iter().filter_map(|event| match event {
        AgentEvent::Options(options) => Some(options),
        _ => None,
    }).collect();
    assert_eq!(options[0].len(), 2);
    assert_eq!((options[0][0].name.as_str(), options[0][0].current.as_str()), ("Effort", "low"));
    assert_eq!(options[0][0].role, Some(kiln_core::OptionRole::Reasoning));
    assert_eq!(options.last().unwrap()[0].current, "high");
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

#[test]
fn session_modes_are_an_option_set_through_set_mode() {
    let script = format!(
        r#"{}
        IFS= read -r line
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s","modes":{{"currentModeId":"ask","availableModes":[{{"id":"ask","name":"Ask"}},{{"id":"code","name":"Code"}}]}}}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/set_mode"'*'"modeId":"code"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":5,"result":{{}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/prompt"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start("{}")
    );
    let received = with_options(&script, &[(options::SESSION_MODE, "code")]);
    let last = received.iter().rev().find_map(|event| match event {
        AgentEvent::Options(options) => Some(options),
        _ => None,
    });
    assert_eq!(last.map(|options| options[0].current.as_str()), Some("code"));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

#[test]
fn a_refused_option_is_a_notice_not_a_failure() {
    let script = format!(
        r#"{}
        IFS= read -r line
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"s","configOptions":[{{"id":"mode","name":"Mode","type":"select","currentValue":"a","options":[{{"value":"a","name":"A"}},{{"value":"b","name":"B"}}]}}]}}}}'
        IFS= read -r line
        echo '{{"jsonrpc":"2.0","id":5,"error":{{"code":-32602,"message":"locked"}}}}'
        IFS= read -r line
        case "$line" in *'"method":"session/prompt"'*) ;; *) exit 1 ;; esac
        echo '{{"jsonrpc":"2.0","id":4,"result":{{"stopReason":"end_turn"}}}}'
        "#,
        start("{}")
    );
    let received = with_options(&script, &[("mode", "b")]);
    assert!(received.contains(&AgentEvent::Notice("Dev Agent kept its own setting for Mode: locked".into())));
    assert_eq!(received.last(), Some(&AgentEvent::Done { error: None }));
}

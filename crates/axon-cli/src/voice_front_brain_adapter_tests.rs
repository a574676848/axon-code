//! 语音前脑适配器单测：模型解析、思考强度、工具彻底隔离、三协议前缀缓存高命中率与连接预热。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use axon_agent_runtime::{
    AgentToolRegistryRuntime, PromptCacheProviderWireFormat, PromptCacheProviderWireInput,
    PromptCacheProviderWireRuntime, ProviderStreamProtocol, ProviderStreamingHttpRequestInput,
    ProviderStreamingHttpRequestRuntime, ToolRegistry,
};
use axon_client_identity::ClientChannel;
use axon_config::{AxonConfig, ModelConfig, ProviderConfig, ThinkingOffWire};
use axon_daemon::{
    FrontBrainHandoffSnapshot, FrontBrainMessage, FrontBrainPendingQuestion, TOOL_ANSWER_QUESTION,
    TOOL_CANCEL_HANDOFF, TOOL_COMPACT_CONTEXT, TOOL_HANDOFF_TO_AGENT, TOOL_QUERY_HANDOFF,
    VoiceFrontBrain, build_front_brain_system_prompt, format_front_brain_handoff_snapshot,
    front_brain_tools,
};
use axon_domain::UserQuestionOption;

use super::*;

fn sample_config_with_protocol(protocol: &str, base_url: String) -> AxonConfig {
    let mut config = AxonConfig {
        providers: vec![ProviderConfig {
            name: "main-provider".to_owned(),
            protocol: protocol.to_owned(),
            base_url,
            api_key: Some("test-key".to_owned()),
            enabled: true,
            ..ProviderConfig::default()
        }],
        models: vec![
            ModelConfig {
                name: "smart".to_owned(),
                id: "gpt-5.4".to_owned(),
                provider: "main-provider".to_owned(),
                ..ModelConfig::default()
            },
            ModelConfig {
                name: "fast-voice".to_owned(),
                id: "gpt-5.4-mini".to_owned(),
                provider: "main-provider".to_owned(),
                ..ModelConfig::default()
            },
        ],
        ..AxonConfig::default()
    };
    config.agent.default_model = "smart".to_owned();
    config.agent.fast_model = "fast-voice".to_owned();
    config
}

fn sample_handoffs_running() -> Vec<FrontBrainHandoffSnapshot> {
    vec![FrontBrainHandoffSnapshot {
        handoff_id: "handoff-1".to_owned(),
        interaction_id: "int-1".to_owned(),
        instruction: "修改配置解析并跑单测".to_owned(),
        status: "running".to_owned(),
        pending_question: None,
    }]
}

fn sample_handoffs_waiting() -> Vec<FrontBrainHandoffSnapshot> {
    vec![FrontBrainHandoffSnapshot {
        handoff_id: "handoff-1".to_owned(),
        interaction_id: "int-1".to_owned(),
        instruction: "修改配置解析并跑单测".to_owned(),
        status: "waiting_question".to_owned(),
        pending_question: Some(FrontBrainPendingQuestion {
            call_id: "call-77".to_owned(),
            summary: "是否覆盖旧配置".to_owned(),
        }),
    }]
}

fn plan_http_body(
    balanced: &ChannelBalancedModel,
    messages: Vec<AgentModelMessage>,
) -> (
    axon_agent_runtime::ProviderPromptCachePlan,
    serde_json::Value,
    axon_agent_runtime::PromptCacheProviderWirePlan,
) {
    let transport_input = build_front_brain_transport_input(balanced, messages).expect("构建输入");
    let cache_plan = transport_input.prompt_cache_plan.clone();
    let format = match transport_input.protocol {
        ProviderStreamProtocol::OpenAiResponses => PromptCacheProviderWireFormat::OpenAiResponses,
        ProviderStreamProtocol::OpenAiCompatible => {
            PromptCacheProviderWireFormat::OpenAiCompatibleChat
        }
        ProviderStreamProtocol::AnthropicMessages => {
            PromptCacheProviderWireFormat::AnthropicMessages
        }
    };
    let wire_plan = PromptCacheProviderWireRuntime.lower(&PromptCacheProviderWireInput {
        format,
        capabilities: transport_input.capabilities,
        supports_vision: transport_input.supports_vision,
        messages: transport_input.messages.clone(),
        model_tools: transport_input.model_tools.clone(),
        prompt_cache_plan: cache_plan.clone(),
    });
    let req_plan = ProviderStreamingHttpRequestRuntime
        .plan_with_channel(
            ProviderStreamingHttpRequestInput {
                provider_name: transport_input.provider_name,
                capabilities: transport_input.capabilities,
                supports_vision: transport_input.supports_vision,
                protocol: transport_input.protocol,
                base_url: transport_input.base_url,
                model_id: transport_input.model_id,
                messages: transport_input.messages,
                attachment_archive_root: None,
                model_tools: transport_input.model_tools,
                prompt_cache_plan: transport_input.prompt_cache_plan,
                api_key_env: transport_input.api_key_env,
                api_key: transport_input.api_key,
                service_tier: transport_input.service_tier,
                reasoning_effort: transport_input.reasoning_effort,
                reasoning_summary: transport_input.reasoning_summary,
                structured_output: transport_input.structured_output,
                server_conversation_state_ref: None,
                anthropic_max_tokens: transport_input.anthropic_max_tokens,
            },
            ClientChannel::Desktop,
        )
        .expect("HTTP 请求规划");
    let body: serde_json::Value = serde_json::from_str(&req_plan.body_text).expect("请求 JSON");
    (cache_plan, body, wire_plan)
}

#[test]
fn resolve_front_model_prefers_voice_front_model_and_falls_back_to_default() {
    let mut config = sample_config_with_protocol("openai", "https://api.example.com".to_owned());
    let fallback = resolve_front_model(&config, "sess-1", 100).expect("fallback to default");
    assert_eq!(fallback.model.id, "gpt-5.4");

    config.voice.front_model = Some("fast-voice".to_owned());
    let preferred = resolve_front_model(&config, "sess-1", 100).expect("explicit front model");
    assert_eq!(preferred.model.id, "gpt-5.4-mini");

    config.providers[0].enabled = false;
    assert!(resolve_front_model(&config, "sess-1", 100).is_err());
}

#[test]
fn reasoning_effort_respects_protocol_and_thinking_off_wire() {
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::OpenAiResponses,
            ThinkingOffWire::ProtocolDefault,
        )
        .as_deref(),
        Some("none")
    );
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::OpenAiCompatible,
            ThinkingOffWire::ProtocolDefault,
        )
        .as_deref(),
        Some("none")
    );
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::AnthropicMessages,
            ThinkingOffWire::ProtocolDefault,
        ),
        None
    );
    assert_eq!(
        front_brain_reasoning_effort(
            ProviderStreamProtocol::AnthropicMessages,
            ThinkingOffWire::ThinkingType,
        )
        .as_deref(),
        Some("none")
    );
}

#[test]
fn five_voice_tools_are_strictly_isolated_from_backend_goal_subagent_and_cron() {
    let voice_tools = front_brain_tools();
    let voice_names: Vec<&str> = voice_tools.iter().map(|tool| tool.name).collect();
    assert_eq!(
        voice_names,
        vec![
            TOOL_HANDOFF_TO_AGENT,
            TOOL_QUERY_HANDOFF,
            TOOL_CANCEL_HANDOFF,
            TOOL_ANSWER_QUESTION,
            TOOL_COMPACT_CONTEXT,
        ]
    );
    for tool in &voice_tools {
        let schema_str = tool.parameters.to_string();
        assert!(!tool.description.contains("后台任务"));
        assert!(!tool.description.contains("目标"));
        assert!(!schema_str.contains("后台任务"));
        assert!(!schema_str.contains("目标"));
        assert!(!schema_str.to_ascii_lowercase().contains("goal"));
    }

    let mut registry = ToolRegistry::new();
    let report =
        AgentToolRegistryRuntime::register_builtin_tools(&mut registry).expect("注册主会话工具");
    let backend_names: Vec<&str> = report
        .registered_tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    for voice_tool in &voice_names {
        assert!(
            !backend_names.contains(voice_tool),
            "后脑（主会话/Goal/Subagent/Cron）工具表绝不应注入前脑工具 {voice_tool}"
        );
    }
}

#[test]
fn prefix_cache_stays_invariant_across_handoff_snapshots_budget_warnings_and_turns() {
    let static_system = build_front_brain_system_prompt("我是专注简洁中文播报的搭档。");
    assert!(!static_system.contains("后台任务"));
    assert!(!static_system.contains("目标"));

    let snap = format_front_brain_handoff_snapshot(&sample_handoffs_waiting()).expect("委派快照");
    assert!(!snap.contains("后台任务"));
    assert!(!snap.contains("目标"));

    let history_turn1 = vec![
        FrontBrainMessage::user("你好"),
        FrontBrainMessage::assistant("你好，有什么需要帮忙？"),
    ];
    let history_turn2 = vec![
        FrontBrainMessage::user("你好"),
        FrontBrainMessage::assistant("你好，有什么需要帮忙？"),
        FrontBrainMessage::user("帮我看看项目单测"),
        FrontBrainMessage::assistant("好的，已经转交主会话异步处理了。"),
    ];

    for protocol in ["openai", "openai-chatcompletions", "anthropic"] {
        let config = sample_config_with_protocol(protocol, "https://api.example.com".to_owned());
        let balanced = resolve_front_model(&config, "sess-cache", 100).expect("模型解析");

        let m_empty = build_model_messages(
            &static_system,
            "sess-alpha",
            None,
            &history_turn1,
            "帮我看看项目单测",
            &[],
            None,
        );
        let m_running = build_model_messages(
            &static_system,
            "sess-alpha",
            None,
            &history_turn1,
            "跑得怎么样",
            &sample_handoffs_running(),
            None,
        );
        let m_waiting = build_model_messages(
            &static_system,
            "sess-beta",
            None,
            &history_turn2,
            "覆盖吧",
            &sample_handoffs_waiting(),
            Some("窗口接近预算上限，请调用 compact_context"),
        );

        let (plan_empty, body_empty, wire_empty) = plan_http_body(&balanced, m_empty);
        let (plan_running, body_running, wire_running) = plan_http_body(&balanced, m_running);
        let (plan_waiting, body_waiting, wire_waiting) = plan_http_body(&balanced, m_waiting);

        assert_eq!(
            plan_empty.stable_prefix_hash,
            plan_running.stable_prefix_hash
        );
        assert_eq!(
            plan_empty.stable_prefix_hash,
            plan_waiting.stable_prefix_hash
        );
        assert_eq!(plan_empty.namespace_key, plan_running.namespace_key);
        assert_eq!(plan_empty.namespace_key, plan_waiting.namespace_key);

        if protocol == "openai" {
            assert!(
                !body_empty["instructions"]
                    .to_string()
                    .contains("voice-session-context")
            );
            assert_eq!(body_empty["instructions"], body_running["instructions"]);
            assert_eq!(body_empty["instructions"], body_waiting["instructions"]);
            assert_eq!(
                body_empty["prompt_cache_key"],
                body_waiting["prompt_cache_key"]
            );
            let input_empty = body_empty["input"].as_array().unwrap();
            let input_running = body_running["input"].as_array().unwrap();
            let input_waiting = body_waiting["input"].as_array().unwrap();
            assert!(
                input_empty
                    .last()
                    .unwrap()
                    .to_string()
                    .contains("session_id=sess-alpha")
            );
            assert_eq!(input_running[0..2], input_waiting[0..2]);
            let last_three: String = input_waiting[input_waiting.len() - 3..]
                .iter()
                .map(|v| v.to_string())
                .collect();
            assert!(last_three.contains("session_id=sess-beta"));
            assert!(last_three.contains("voice-handoff-snapshot"));
            assert!(last_three.contains("payload-budget-gate"));
        } else if protocol == "openai-chatcompletions" {
            let msgs_empty = body_empty["messages"].as_array().unwrap();
            let msgs_waiting = body_waiting["messages"].as_array().unwrap();
            assert_eq!(msgs_empty[0], msgs_waiting[0]);
            assert_eq!(msgs_empty[1..3], msgs_waiting[1..3]);
            assert!(
                msgs_empty
                    .last()
                    .unwrap()
                    .to_string()
                    .contains("session_id=sess-alpha")
            );
            let tail_waiting: String = msgs_waiting[msgs_waiting.len() - 3..]
                .iter()
                .map(|v| v.to_string())
                .collect();
            assert!(tail_waiting.contains("session_id=sess-beta"));
        } else {
            let sys_json = serde_json::to_string(&wire_empty.anthropic_system).unwrap();
            assert!(!sys_json.contains("voice-session-context"));
            assert_eq!(wire_empty.anthropic_system, wire_running.anthropic_system);
            assert_eq!(wire_empty.anthropic_system, wire_waiting.anthropic_system);
            assert_eq!(
                wire_waiting.anthropic_messages[0..3],
                body_waiting["messages"].as_array().unwrap()[0..3]
            );
            assert!(
                wire_waiting
                    .anthropic_messages
                    .last()
                    .unwrap()
                    .to_string()
                    .contains("session_id=sess-beta")
            );
        }
    }
}

#[test]
fn prewarm_sends_head_with_auth_respects_cooldown_and_resets_on_reload() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 1024];
            let mut req = Vec::new();
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            tx.send(String::from_utf8_lossy(&req).into_owned()).unwrap();
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let cfg = sample_config_with_protocol("openai-chatcompletions", format!("http://{addr}/v1"));
    std::fs::write(&cfg_path, toml::to_string(&cfg).unwrap()).unwrap();

    let brain = CliVoiceFrontBrain::new(cfg_path, cfg);
    brain.prewarm("简练科技助手");
    brain.prewarm("简练科技助手");

    let first = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(first.starts_with("HEAD /v1/chat/completions HTTP/1.1"));
    assert!(
        first
            .to_ascii_lowercase()
            .contains("authorization: bearer test-key")
    );
    assert!(rx.try_recv().is_err(), "冷却期内不得发送第二次预热请求");

    brain.reload();
    brain.prewarm("简练科技助手");
    let second = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(second.starts_with("HEAD /v1/chat/completions HTTP/1.1"));
    server.join().unwrap();
}

#[test]
fn spoken_answer_maps_matching_option_or_custom_text() {
    let questions = vec![UserQuestionItem {
        id: "q1".to_owned(),
        question: "是否继续?".to_owned(),
        header: None,
        detail: None,
        options: vec![
            UserQuestionOption {
                label: "确认覆盖".to_owned(),
                description: None,
            },
            UserQuestionOption {
                label: "取消".to_owned(),
                description: None,
            },
        ],
        multi_select: false,
    }];
    let matched = map_spoken_answer_to_items(&questions, "确认覆盖").expect("matched");
    assert_eq!(matched[0].selected, vec!["确认覆盖".to_owned()]);
    assert_eq!(matched[0].custom, None);

    let custom = map_spoken_answer_to_items(&questions, "先保留备份再继续").expect("custom");
    assert!(custom[0].selected.is_empty());
    assert_eq!(custom[0].custom.as_deref(), Some("先保留备份再继续"));
}

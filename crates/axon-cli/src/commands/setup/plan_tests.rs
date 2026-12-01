use super::{
    setup_interactive::InteractiveSetupInput,
    setup_interactive_config::AgentSetupConfig,
    setup_plan::{ExplicitEntry, build_setup_plan},
    setup_plan_entries::collect_explicit_entries,
};
use crate::{AxonCli, SetupCommand};
use axon_config::{
    AxonConfig, DEFAULT_MODEL_CONTEXT_WINDOW, DEFAULT_MODEL_MAX_OUTPUT_TOKENS, ModelConfig,
    ProviderConfig,
};

fn empty_setup_command() -> SetupCommand {
    let cli = AxonCli::parse_from_args(["axon", "setup", "--non-interactive"]);
    let Some(crate::AxonCommand::Setup(command)) = cli.command else {
        panic!("未解析到 setup 命令");
    };
    command
}

#[test]
fn interactive_clear_flags_create_clear_entries() {
    let input = InteractiveSetupInput {
        clear_websocket_url: true,
        clear_api_key: true,
        clear_reasoning_effort: true,
        clear_max_output_tokens: true,
        ..InteractiveSetupInput::default()
    };
    let entries =
        collect_explicit_entries(&empty_setup_command(), &AgentSetupConfig::default(), &input)
            .unwrap();

    assert!(matches!(entries.websocket_url, ExplicitEntry::Clear));
    assert!(matches!(entries.api_key, ExplicitEntry::Clear));
    assert!(matches!(
        entries.agent_reasoning_effort,
        ExplicitEntry::Clear
    ));
    assert!(matches!(entries.max_output_tokens, ExplicitEntry::Clear));
}

#[test]
fn untouched_interactive_defaults_leave_the_plan_unchanged() {
    let mut config = AxonConfig::default();
    config.providers.push(ProviderConfig::new(
        "existing",
        "openai",
        "https://example.test/v1",
    ));
    config.models.push(ModelConfig {
        name: "existing-model".to_owned(),
        id: "model-id".to_owned(),
        provider: "existing".to_owned(),
        context_window: DEFAULT_MODEL_CONTEXT_WINDOW,
        max_output_tokens: Some(DEFAULT_MODEL_MAX_OUTPUT_TOKENS),
        supports_vision: true,
        supports_embedding: false,
        embedding_dimension: 0,
        requires_reasoning_content_on_assistant_messages: false,
        thinking_off_wire: axon_config::ThinkingOffWire::ProtocolDefault,
    });

    let plan = build_setup_plan(
        &empty_setup_command(),
        &AgentSetupConfig::default(),
        &InteractiveSetupInput {
            interactive: true,
            ..InteractiveSetupInput::default()
        },
        &config,
    )
    .unwrap();

    assert_eq!(plan.candidate_config, config);
    assert!(plan.env_changes.is_empty());
    assert!(plan.changed_summary.is_empty());
}

#[test]
fn selected_provider_without_edits_only_changes_the_interactive_target() {
    let mut config = AxonConfig::default();
    config.providers.push(ProviderConfig::new(
        "first",
        "openai",
        "https://first.example.test/v1",
    ));
    config.providers.push(ProviderConfig::new(
        "second",
        "openai",
        "https://second.example.test/v1",
    ));

    let plan = build_setup_plan(
        &empty_setup_command(),
        &AgentSetupConfig::default(),
        &InteractiveSetupInput {
            interactive: true,
            selected_provider_name: Some("second".to_owned()),
            ..InteractiveSetupInput::default()
        },
        &config,
    )
    .unwrap();

    assert_eq!(plan.candidate_config, config);
    assert!(plan.changed_summary.is_empty());
    assert_eq!(plan.effective_provider_name, "second");
}

#[test]
fn interactive_provider_routing_fields_update_the_selected_provider() {
    let mut config = AxonConfig::default();
    config.providers.push(ProviderConfig::new(
        "provider",
        "openai",
        "https://example.test/v1",
    ));

    let plan = build_setup_plan(
        &empty_setup_command(),
        &AgentSetupConfig::default(),
        &InteractiveSetupInput {
            interactive: true,
            selected_provider_name: Some("provider".to_owned()),
            provider_enabled: Some(false),
            provider_priority: Some(42),
            provider_weight: Some(7),
            ..InteractiveSetupInput::default()
        },
        &config,
    )
    .unwrap();

    let provider = plan
        .candidate_config
        .providers
        .iter()
        .find(|provider| provider.name == "provider")
        .unwrap();
    assert!(!provider.enabled);
    assert_eq!(provider.priority, 42);
    assert_eq!(provider.weight, 7);
}

#[test]
fn selected_model_updates_agent_slots_only_after_plan_commit() {
    let mut config = AxonConfig::default();
    config.providers.push(ProviderConfig::new(
        "provider",
        "openai",
        "https://example.test/v1",
    ));
    for (name, id) in [("first", "first-id"), ("second", "second-id")] {
        config.models.push(ModelConfig {
            name: name.to_owned(),
            id: id.to_owned(),
            provider: "provider".to_owned(),
            context_window: DEFAULT_MODEL_CONTEXT_WINDOW,
            max_output_tokens: Some(DEFAULT_MODEL_MAX_OUTPUT_TOKENS),
            supports_vision: true,
            supports_embedding: false,
            embedding_dimension: 0,
            requires_reasoning_content_on_assistant_messages: false,
            thinking_off_wire: axon_config::ThinkingOffWire::ProtocolDefault,
        });
    }

    let plan = build_setup_plan(
        &empty_setup_command(),
        &AgentSetupConfig::default(),
        &InteractiveSetupInput {
            interactive: true,
            selected_provider_name: Some("provider".to_owned()),
            model: Some("second-id".to_owned()),
            model_name: Some("second".to_owned()),
            configure_model: Some(true),
            ..InteractiveSetupInput::default()
        },
        &config,
    )
    .unwrap();

    assert_eq!(plan.candidate_config.agent.default_model, "second");
    assert_eq!(plan.candidate_config.agent.fast_model, "second");
}

fn setup_command_with(args: &[&str]) -> SetupCommand {
    let mut argv = vec!["axon", "setup"];
    argv.extend_from_slice(args);
    let cli = AxonCli::parse_from_args(argv);
    let Some(crate::AxonCommand::Setup(command)) = cli.command else {
        panic!("未解析到 setup 命令");
    };
    command
}

fn config_with_one_model() -> AxonConfig {
    let mut config = AxonConfig::default();
    config.providers.push(ProviderConfig::new(
        "ark",
        "openai-chatcompletions",
        "https://ark.example.test/v1",
    ));
    config.models.push(ModelConfig {
        name: "doubao".to_owned(),
        id: "doubao-seed".to_owned(),
        provider: "ark".to_owned(),
        ..ModelConfig::default()
    });
    config
}

#[test]
fn thinking_off_wire_flag_writes_and_clears_the_model_entry() {
    let config = config_with_one_model();
    let command = setup_command_with(&[
        "--non-interactive",
        "--model",
        "doubao-seed",
        "--thinking-off-wire",
        "thinking-type",
    ]);
    let plan = build_setup_plan(
        &command,
        &AgentSetupConfig::default(),
        &InteractiveSetupInput::default(),
        &config,
    )
    .unwrap();
    let model = plan
        .candidate_config
        .models
        .iter()
        .find(|model| model.id == "doubao-seed")
        .expect("模型仍在配置里");
    assert_eq!(
        model.thinking_off_wire,
        axon_config::ThinkingOffWire::ThinkingType
    );

    let clearing = setup_command_with(&[
        "--non-interactive",
        "--model",
        "doubao-seed",
        "--clear-thinking-off-wire",
    ]);
    let plan = build_setup_plan(
        &clearing,
        &AgentSetupConfig::default(),
        &InteractiveSetupInput::default(),
        &plan.candidate_config,
    )
    .unwrap();
    let model = plan
        .candidate_config
        .models
        .iter()
        .find(|model| model.id == "doubao-seed")
        .expect("模型仍在配置里");
    assert_eq!(
        model.thinking_off_wire,
        axon_config::ThinkingOffWire::ProtocolDefault
    );
}

#[test]
fn agent_config_rejects_unknown_thinking_off_wire() {
    let config = config_with_one_model();
    let agent_config = AgentSetupConfig {
        thinking_off_wire: Some("thinking-disabled".to_owned()),
        ..AgentSetupConfig::default()
    };
    let error = match build_setup_plan(
        &setup_command_with(&["--non-interactive"]),
        &agent_config,
        &InteractiveSetupInput::default(),
        &config,
    ) {
        Ok(_) => panic!("非法 thinking_off_wire 必须被拒绝"),
        Err(error) => error,
    };
    assert!(
        error.contains("thinking_off_wire"),
        "错误应点名字段: {error}"
    );
    assert!(
        error.contains("thinking_type"),
        "错误应列出合法取值: {error}"
    );
}

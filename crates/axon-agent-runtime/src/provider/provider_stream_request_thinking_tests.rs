use super::*;

#[test]
fn vendor_thinking_switch_closes_thinking_on_chat_completions() {
    let mut input = request_input(Vec::new());
    input.reasoning_effort = Some(REASONING_EFFORT_NONE.to_owned());
    refresh_prompt_cache_plan(&mut input);
    input.capabilities = input
        .capabilities
        .with_thinking_off_wire(axon_config::ThinkingOffWire::ThinkingType);
    let plan = ProviderStreamingHttpRequestRuntime.plan(input).unwrap();
    let body: serde_json::Value = serde_json::from_str(&plan.body_text).unwrap();

    assert_eq!(
        body["thinking"]["type"],
        axon_config::THINKING_TYPE_DISABLED
    );
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn vendor_thinking_switch_uses_minimal_effort_on_responses() {
    let mut input = request_input(Vec::new());
    input.protocol = ProviderStreamProtocol::OpenAiResponses;
    refresh_prompt_cache_plan(&mut input);
    input.capabilities = input
        .capabilities
        .with_thinking_off_wire(axon_config::ThinkingOffWire::ThinkingType);
    input.reasoning_effort = Some(REASONING_EFFORT_NONE.to_owned());
    let plan = ProviderStreamingHttpRequestRuntime.plan(input).unwrap();
    let body: serde_json::Value = serde_json::from_str(&plan.body_text).unwrap();

    assert_eq!(
        body["reasoning"]["effort"],
        axon_config::OPENAI_RESPONSES_THINKING_OFF_EFFORT
    );
}

#[test]
fn vendor_thinking_switch_closes_thinking_on_anthropic_messages() {
    let mut input = request_input(Vec::new());
    input.protocol = ProviderStreamProtocol::AnthropicMessages;
    input.model_id = "deepseek-anthropic".to_owned();
    refresh_prompt_cache_plan(&mut input);
    input.capabilities = input
        .capabilities
        .with_thinking_off_wire(axon_config::ThinkingOffWire::ThinkingType);
    input.reasoning_effort = Some(REASONING_EFFORT_NONE.to_owned());
    let plan = ProviderStreamingHttpRequestRuntime.plan(input).unwrap();
    let body: serde_json::Value = serde_json::from_str(&plan.body_text).unwrap();

    assert_eq!(
        body["thinking"]["type"],
        axon_config::THINKING_TYPE_DISABLED
    );
    assert!(body.get("output_config").is_none());
}

#[test]
fn protocol_default_keeps_effort_none_wire_shape() {
    let mut input = request_input(Vec::new());
    input.reasoning_effort = Some(REASONING_EFFORT_NONE.to_owned());
    refresh_prompt_cache_plan(&mut input);
    let plan = ProviderStreamingHttpRequestRuntime.plan(input).unwrap();
    let body: serde_json::Value = serde_json::from_str(&plan.body_text).unwrap();

    assert_eq!(body["reasoning_effort"], REASONING_EFFORT_NONE);
    assert!(body.get("thinking").is_none());
}

use super::*;

const FINAL_TEXT: &str = "方案已落地并验证完成";
const WRITE_TOOL_NAME: &str = "builtin_write";

#[test]
fn protocol_stop_with_available_tools_completes_without_additional_model_request() {
    let mut input = test_transport_input();
    input.model_tools = vec![write_model_tool()];
    input.prompt_cache_plan = transport_prompt_cache_plan_for(
        ProviderStreamProtocol::OpenAiCompatible,
        input.model_tools.clone(),
    );
    let call_count = std::cell::Cell::new(0_u8);

    let report = AgentTurnRuntime
        .run(
            &input,
            |_request| {
                call_count.set(call_count.get() + 1);
                crate::test_stream_outcome(format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{FINAL_TEXT}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n"
                ))
            },
            |_transport_report, _provider_history, _turn_id| -> AxonResult<AgentTurnToolDecision<String>> {
                unreachable!("无工具调用时不应执行工具")
            },
            None,
            None,
        )
        .unwrap();

    assert_eq!(call_count.get(), 1);
    assert_eq!(report.content, FINAL_TEXT);
    assert_eq!(report.turn_reports.len(), 1);
    assert_eq!(
        report
            .turn_events
            .iter()
            .filter(|event| event.kind == AgentTurnEventKind::Completed)
            .count(),
        1
    );
}

#[test]
fn non_terminal_finish_reason_continues_until_protocol_stop() {
    let input = test_transport_input();
    let call_count = std::cell::Cell::new(0_u8);
    let second_request_body = std::cell::RefCell::new(String::new());

    let report = AgentTurnRuntime
        .run(
            &input,
            |request| {
                let attempt = call_count.get();
                call_count.set(attempt + 1);
                if attempt == 0 {
                    crate::test_stream_outcome(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"第一段\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n",
                    )
                } else {
                    second_request_body.replace(request.request.body_text.clone());
                    crate::test_stream_outcome(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"第二段\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n",
                    )
                }
            },
            |_transport_report, _provider_history, _turn_id| -> AxonResult<AgentTurnToolDecision<String>> {
                unreachable!("无工具调用时不应执行工具")
            },
            None,
            None,
        )
        .unwrap();

    assert_eq!(call_count.get(), 2);
    assert_eq!(report.content, "第二段");
    assert!(second_request_body.borrow().contains("第一段"));
    assert_eq!(
        report
            .turn_events
            .iter()
            .filter(|event| event.kind == AgentTurnEventKind::Completed)
            .count(),
        1
    );
}

fn write_model_tool() -> ModelToolDefinition {
    ModelToolDefinition {
        qualified_name: WRITE_TOOL_NAME.to_owned(),
        description: "写入文件".to_owned(),
        schema_hash: "write-tool-schema".to_owned(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"}
            },
            "required": ["path", "content"],
            "additionalProperties": false
        }),
        input_format: axon_domain::ToolInputFormat::JsonSchema,
    }
}

#[test]
fn overflow_error_does_not_retry_without_a_replaced_window() {
    // DSH 口径：溢出只允许「换窗成功后重试一次」。没有压缩运行时就不可能换窗，
    // 因此这里必须直接失败，而不是把同一个请求再发一次。
    let input = test_transport_input();
    let call_count = std::cell::Cell::new(0_u8);

    let error = AgentTurnRuntime
        .run(
            &input,
            |_request| {
                call_count.set(call_count.get() + 1);
                crate::ProviderStreamingTransportOutcome::Error(
                    crate::ProviderStreamingTransportError::new("上下文过长", None)
                        .with_failure_kind(
                            crate::ProviderStreamingTransportFailureKind::ContextOverflow,
                        ),
                )
            },
            |_transport_report,
             _provider_history,
             _turn_id|
             -> AxonResult<AgentTurnToolDecision<String>> {
                unreachable!("失败请求不应进入工具执行")
            },
            None,
            None,
        )
        .unwrap_err();

    assert_eq!(call_count.get(), 1, "未换窗时不得重发同一请求");
    assert!(
        format!("{error:?}").contains("放弃重试"),
        "失败结论必须点明放弃重试：{error:?}"
    );
}

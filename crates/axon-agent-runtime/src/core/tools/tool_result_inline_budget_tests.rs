//! 工具结果内联预算回归测试。
//!
//! 覆盖三条硬契约：约 2 MB 的工具结果入账后 inline 体积不超过预算；裁剪后仍能
//! 经既有归档通道逐字节读回原文；同一输入重复裁剪得到逐字节一致的结果。

use std::path::PathBuf;

use axon_domain::{
    OutputRef, ToolCallInput, ToolConcurrencyPolicy, ToolDefinition, ToolId, ToolOutput,
    ToolOutputPolicy, ToolPermissionPolicy, ToolSchema, ToolSchemaField, ToolSchemaFieldKind,
};

use crate::{
    AgentModelMessage, AgentModelToolCallMetadata, ContentArchiveRuntime, ToolRegistry,
    agent_model_tool_history::normalize_provider_history,
};

use super::*;

/// 约 2 MB 的 ASCII 多行工具输出：行数足够多，能同时覆盖头/中/尾三段。
///
/// 用 ASCII 而非中文是刻意的：既有入账预算按字节算（约 50 KB），中文会被
/// 提前压到 3 万字符以内，测不到本批次新增的字符预算分支。
fn two_megabyte_output() -> String {
    let mut text = String::with_capacity(2 * 1024 * 1024 + 128);
    let mut index = 0_usize;
    while text.len() < 2 * 1024 * 1024 {
        text.push_str(&format!(
            "line {index:05}: compile output chunk for inline budget regression.\n"
        ));
        index += 1;
    }
    text
}

fn test_root(tag: &str) -> PathBuf {
    axon_test_support::test_temp_root()
        .join(format!("axon-inline-budget-{tag}-{}", std::process::id()))
}

fn search_tool() -> ToolDefinition {
    ToolDefinition {
        id: ToolId(1),
        namespace: "builtin".to_owned(),
        name: "search".to_owned(),
        description: "验证工具结果内联预算的测试工具。".to_owned(),
        schema: ToolSchema::object(
            1,
            ["intent"],
            vec![ToolSchemaField::new(
                "intent",
                ToolSchemaFieldKind::NonBlankString,
                "测试意图。",
            )],
        ),
        enabled: true,
        concurrency_policy: ToolConcurrencyPolicy::Exclusive,
        output_policy: ToolOutputPolicy::BoundedSummary,
        permission_policy: ToolPermissionPolicy::ReadOnly,
    }
}

/// 构造历史里尚未裁剪的超大工具结果消息（旧会话或外部写入的形态）。
fn history_messages(text: &str, output_ref: &OutputRef) -> Vec<AgentModelMessage> {
    let payload = serde_json::json!({
        "tool": "builtin.search",
        "status": "completed",
        "error_type": "none",
        "remote_trigger_allowed": false,
        "filesystem_write_performed": false,
        "summary": text,
        "metadata": { "truncated": false },
        "session_id": "session-1",
        "output_ref": output_ref,
        "archive_read_hint": "输出已截断；如需查看完整输出，请读取归档。",
    })
    .to_string();
    let call = AgentModelMessage::text("assistant", "").with_tool_calls(vec![
        AgentModelToolCallMetadata {
            id: "call-1".to_owned(),
            name: "builtin.search".to_owned(),
            input: ToolCallInput::json(serde_json::json!({ "intent": "校验工具结果预算" })),
        },
    ]);
    vec![
        AgentModelMessage::text("user", "请继续"),
        call,
        AgentModelMessage::tool_result("call-1", payload, true),
    ]
}

fn tool_output(messages: &[AgentModelMessage]) -> &str {
    messages
        .iter()
        .find_map(|message| {
            message
                .provider_metadata
                .as_ref()
                .and_then(|metadata| metadata.tool_result.as_ref())
                .map(|result| result.output.as_str())
        })
        .expect("历史里必须存在工具结果消息")
}

#[test]
fn ingest_clips_two_megabyte_output_and_keeps_archive_readable() {
    let root = test_root("ingest");
    let text = two_megabyte_output();
    let mut registry = ToolRegistry::new();
    registry
        .register(search_tool())
        .expect("测试工具注册应成功");

    let result = registry
        .materialize_output_with_archive_root(
            "builtin",
            "search",
            &ToolOutput { text: text.clone() },
            None,
            Some(&root),
        )
        .expect("超预算工具结果必须能归档");

    assert!(result.metadata.truncated, "超预算结果必须标记截断");
    assert!(
        result.summary.chars().count() <= TOOL_RESULT_MAX_INLINE_CHARS,
        "入账后的 inline 体积必须不超过预算，实际 {} 字符",
        result.summary.chars().count()
    );
    assert!(
        result.inline_output.is_none(),
        "已归档结果不得再把全文塞回 inline_output"
    );
    assert!(result.summary.contains("line 00000"), "头部必须保留");
    let last_line = text.lines().last().expect("测试文本必须非空");
    assert!(
        result.summary.trim_end().ends_with(last_line),
        "尾部最后一行必须保留"
    );
    assert!(
        result.summary.contains("归档定位") && result.summary.contains("axon sessions output"),
        "裁剪结果必须给出归档定位与读取提示：{}",
        result.summary
    );

    let output_ref = result.output_ref.expect("裁剪结果必须带归档引用");
    assert_eq!(
        output_ref.preview, result.summary,
        "归档预览与 inline 正文必须同一口径"
    );
    let read_back = ContentArchiveRuntime::default()
        .read_output(&root, &output_ref)
        .expect("归档原文必须可通过既有通道读回");
    assert_eq!(
        read_back,
        text.as_bytes(),
        "归档回读必须与原文字节一致，SHA 校验不通过会直接报错"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ingest_without_archive_root_still_bounds_inline_without_fake_locator() {
    let text = two_megabyte_output();
    let mut registry = ToolRegistry::new();
    registry
        .register(search_tool())
        .expect("测试工具注册应成功");

    let result = registry
        .materialize_output("builtin", "search", &ToolOutput { text }, None)
        .expect("没有归档根时仍必须给出有界结果");

    assert!(result.metadata.truncated);
    assert!(result.output_ref.is_none(), "没有归档根时不得伪造归档引用");
    assert!(
        result.summary.chars().count() <= TOOL_RESULT_MAX_INLINE_CHARS,
        "没有归档根时 inline 上界同样成立"
    );
    assert!(
        !result.summary.contains("axon sessions output"),
        "没有归档时不得提示可读回全文：{}",
        result.summary
    );

    let small = registry
        .materialize_output(
            "builtin",
            "search",
            &ToolOutput {
                text: "search entries=3".to_owned(),
            },
            None,
        )
        .expect("预算内结果必须原样返回");
    assert!(!small.metadata.truncated);
    assert_eq!(small.summary, "search entries=3");
    assert_eq!(small.inline_output.as_deref(), Some("search entries=3"));
}

#[test]
fn history_projection_clips_two_megabyte_result_and_keeps_archive_reference() {
    let root = test_root("history");
    let text = two_megabyte_output();
    let output_ref = ContentArchiveRuntime::default()
        .archive_text(&root, "result", &text, "tool://builtin/search")
        .expect("原文归档应成功")
        .output_ref
        .expect("超限原文必须产生归档引用");

    let messages = history_messages(&text, &output_ref);
    let normalized = normalize_provider_history(&messages, true);
    let output = tool_output(normalized.messages.as_ref());

    assert!(
        output.chars().count() <= TOOL_RESULT_MAX_INLINE_CHARS,
        "历史投影后的 inline 体积必须不超过预算，实际 {} 字符",
        output.chars().count()
    );
    let payload: serde_json::Value =
        serde_json::from_str(output).expect("裁剪后的工具结果仍必须是合法 JSON");
    assert!(
        payload["inline_clip"]["omitted_chars"]
            .as_u64()
            .is_some_and(|omitted| omitted > 0),
        "裁剪必须落 inline_clip shadow 记录：{output}"
    );
    assert!(
        payload["inline_clip"]["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("axon sessions output")),
        "shadow 记录必须给出读取全文的提示"
    );
    assert!(
        normalized
            .reasons
            .iter()
            .any(|reason| reason == "provider_history:tool_result_inline_clipped"),
        "裁剪动作必须落可审计的原因码：{:?}",
        normalized.reasons
    );

    let kept: OutputRef =
        serde_json::from_value(payload["output_ref"].clone()).expect("裁剪后必须保留归档引用");
    let read_back = ContentArchiveRuntime::default()
        .read_output(&root, &kept)
        .expect("裁剪后仍必须能经既有归档通道读回原文");
    assert_eq!(read_back, text.as_bytes(), "回读内容必须与原文字节一致");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn history_clip_is_replayable_and_idempotent() {
    let root = test_root("replay");
    let text = two_megabyte_output();
    let output_ref = ContentArchiveRuntime::default()
        .archive_text(&root, "result", &text, "tool://builtin/search")
        .expect("原文归档应成功")
        .output_ref
        .expect("超限原文必须产生归档引用");
    let messages = history_messages(&text, &output_ref);

    let first = normalize_provider_history(&messages, true);
    let replay = normalize_provider_history(&messages, true);
    assert_eq!(
        first.messages.as_ref(),
        replay.messages.as_ref(),
        "同一输入的两次裁剪必须逐字节一致"
    );
    assert_eq!(first.reasons, replay.reasons, "重放原因码必须一致");

    let again = normalize_provider_history(first.messages.as_ref(), true);
    assert_eq!(
        again.messages.as_ref(),
        first.messages.as_ref(),
        "已裁剪历史再次归一化必须是不动点"
    );
    assert!(
        again.reasons.is_empty(),
        "不动点不应再产生新的裁剪事件：{:?}",
        again.reasons
    );
    let _ = std::fs::remove_dir_all(root);
}

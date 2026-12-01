//! 语音前脑 5 个专属控制工具的执行器（从 `gateway_voice_dual_brain.rs` 拆出）。
//!
//! 明确区分「静默回落文案（仅当前脑未开麦时补播）」与「必须向用户播报的结果/失败回执」
//! （如 `query_handoff` 真实进度及工具失败/去重/未命中），杜绝顺口回应吞掉核心事实。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use super::super::GatewayHttpState;
use super::super::gateway_voice_frames::StartRequest;
use super::super::gateway_voice_metrics::VoiceMetrics;
use super::super::gateway_voice_turn::handoff_turn_json;
use super::super::voice_front_brain::{
    FrontBrainToolCall, TOOL_ANSWER_QUESTION, TOOL_CANCEL_HANDOFF, TOOL_COMPACT_CONTEXT,
    TOOL_HANDOFF_TO_AGENT, TOOL_QUERY_HANDOFF,
};
use super::DualBrainSession;
use super::helpers::{spawn_handoff_subscription, voice_envelope};

/// 前脑工具执行后的口头回执语义。
pub(super) enum ToolCallFeedback {
    /// 仅当前脑尚未发出任何口头正文时作为兜底补播（模型通常已顺口回应）。
    FallbackOnly(String),
    /// 必须呈现给界面并朗读的真实结果或失败/拒单回执，即使模型已开麦也不可吞掉。
    MustSpeak(String),
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_tool_call(
    dual: &mut DualBrainSession,
    call: FrontBrainToolCall,
    epoch: u32,
    state: &Arc<GatewayHttpState>,
    metrics: &Arc<VoiceMetrics>,
    request: &StartRequest,
    connection_session_id: &str,
    compacted: &mut bool,
    out_frames: &mut Vec<String>,
) -> Option<ToolCallFeedback> {
    let Some(bound_sid) = dual.bound_session_id.clone() else {
        return Some(ToolCallFeedback::MustSpeak(
            "当前语音会话未绑定主会话。".to_owned(),
        ));
    };
    match call.name.as_str() {
        TOOL_HANDOFF_TO_AGENT => {
            let instruction = call
                .arguments
                .get("instruction")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())?
                .to_owned();
            if let Some(existing_id) = dual.handoffs.check_duplicate(&instruction, Instant::now()) {
                metrics.record_handoff_deduplicated();
                return Some(ToolCallFeedback::MustSpeak(format!(
                    "相同的委派事项 {existing_id} 正在处理中，稍后有结果告诉你。"
                )));
            }
            dual.handoff_seq = dual.handoff_seq.saturating_add(1);
            let envelope = voice_envelope(
                request,
                &bound_sid,
                connection_session_id,
                dual.handoff_seq,
                &instruction,
            );
            let context = state.context.clone();
            match tokio::task::spawn_blocking(move || context.submit_external_event(envelope)).await
            {
                Ok(Ok(receipt)) => {
                    metrics.record_handoff_dispatched();
                    let handoff_iid = receipt.interaction_id.as_str().to_owned();
                    let stop = Arc::new(AtomicBool::new(false));
                    dual.handoffs.register(
                        handoff_iid.clone(),
                        instruction.clone(),
                        Arc::clone(&stop),
                        Instant::now(),
                    );
                    out_frames.push(handoff_turn_json(
                        &handoff_iid,
                        epoch,
                        bound_sid.as_str(),
                        &instruction,
                    ));
                    spawn_handoff_subscription(
                        state.context.clone(),
                        request.workspace_id.clone(),
                        handoff_iid,
                        epoch,
                        dual.handoff_tx.clone(),
                        stop,
                    );
                    Some(ToolCallFeedback::FallbackOnly(
                        "好的，我已经转交主会话异步处理，完成后马上告诉你。".to_owned(),
                    ))
                }
                _ => Some(ToolCallFeedback::MustSpeak(
                    "委派提交失败，请稍后再试。".to_owned(),
                )),
            }
        }
        TOOL_QUERY_HANDOFF => {
            let handoff_id = call
                .arguments
                .get("handoff_id")
                .and_then(serde_json::Value::as_str);
            Some(ToolCallFeedback::MustSpeak(
                dual.handoffs.format_status_summary(handoff_id),
            ))
        }
        TOOL_CANCEL_HANDOFF => {
            let handoff_id = call
                .arguments
                .get("handoff_id")
                .and_then(serde_json::Value::as_str);
            let interrupted = match state.voice_session_control.as_ref() {
                Some(control) => control
                    .cancel_active_turn(bound_sid.as_str())
                    .unwrap_or(false),
                None => false,
            };
            if interrupted {
                dual.handoffs.mark_cancelled(handoff_id);
                metrics.record_handoff_cancelled();
                Some(ToolCallFeedback::FallbackOnly(
                    "好的，已经帮你停掉刚才那个委派处理了。".to_owned(),
                ))
            } else {
                Some(ToolCallFeedback::MustSpeak(
                    "当前没有正在执行的主会话委派。".to_owned(),
                ))
            }
        }
        TOOL_ANSWER_QUESTION => {
            let answer = call
                .arguments
                .get("answer")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())?;
            let call_id = call
                .arguments
                .get("call_id")
                .and_then(serde_json::Value::as_str);
            let Some(control) = state.voice_session_control.as_ref() else {
                return Some(ToolCallFeedback::MustSpeak(
                    "当前会话未装配问答通道。".to_owned(),
                ));
            };
            match control.answer_question(bound_sid.as_str(), call_id, answer) {
                Ok(settled_call_id) => {
                    dual.handoffs.resume_after_answer(&settled_call_id);
                    metrics.record_question_answered();
                    Some(ToolCallFeedback::FallbackOnly(
                        "好的，我已经把你的确认转达给主会话了。".to_owned(),
                    ))
                }
                Err(error) => Some(ToolCallFeedback::MustSpeak(format!(
                    "提交回答失败：{error}"
                ))),
            }
        }
        TOOL_COMPACT_CONTEXT => {
            let summary = call
                .arguments
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())?;
            if dual.history.compact_with_summary(summary) {
                *compacted = true;
                metrics.record_front_brain_compaction();
                Some(ToolCallFeedback::FallbackOnly(
                    "好的，我已经整理好前面的对话要点，继续说吧。".to_owned(),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

//! 语音双脑编排引擎：前脑快答、主会话异步委派（`handoff`）、安全插话与 M3 优雅回退。
//!
//! - 每次语音定稿优先交给前脑（`[voice].front_model` 或回退 `agent.default_model`）流式作答：
//!   增量文本一边切句送 TTS 合成播放，一边实时以轻气泡写入会话时间线，收口时定稿为
//!   已理解交互（不进 `work_items`）；
//! - 遇到需工具执行的长流程时，前脑仅调用 `handoff_to_agent` 投递 `ExternalEventEnvelope`
//!   （带 `voice: true` / 客户端 `"voice"` / 显式 `model` 与 `reasoning_effort`）并发出
//!   `background: true` 的 `turn` 帧让桌面挂载独立运行卡；
//! - 用户点击打断或上行 `CancelReason::UserCancel` **仅**中止当前前脑与 TTS，绝不中止主会话
//!   `Agent Run`；只有用户明确提出取消且前脑调用 `cancel_handoff` 时才调用 `cancel_active_turn`。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axon_domain::DaemonSessionId;
use axum::extract::ws::WebSocket;
use tokio::sync::mpsc as tokio_mpsc;

use super::GatewayHttpState;
use super::gateway_voice_frames::StartRequest;
use super::gateway_voice_handoffs::{SafeAnnouncement, SafeAnnouncer, VoiceHandoffRegistry};
use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_out_frames::state_json;
use super::gateway_voice_turn::{
    TurnPhase, VoiceTurn, handoff_turn_json, submit_rejected_json, turn_json,
};
use super::gateway_voice_turn_stream::TurnSignal;
use super::gateway_voice_worker::VoiceWorker;
use super::voice_front_brain::{
    FrontBrainHistory, FrontBrainRequest, FrontBrainToolCall, FrontBrainTurnOutput,
    TOOL_ANSWER_QUESTION, TOOL_CANCEL_HANDOFF, TOOL_COMPACT_CONTEXT, TOOL_HANDOFF_TO_AGENT,
    TOOL_QUERY_HANDOFF,
};

#[path = "gateway_voice_dual_brain_helpers.rs"]
mod helpers;
pub(super) use helpers::{
    apply_turn_complete_plan, new_session_id, reject_reason, send_speaks,
    spawn_front_brain_prewarm, voice_envelope,
};
use helpers::{send_json, spawn_handoff_subscription};

/// 前脑流式通道有界容量。
const FRONT_BRAIN_CHANNEL_CAPACITY: usize = 64;
/// 主会话委派事件聚合通道容量。
const HANDOFF_CHANNEL_CAPACITY: usize = 128;

/// RAII 工作区语音互斥锁：同工作区同一时刻只允许一路活跃语音会话。
pub(super) struct VoiceWorkspaceGuard {
    workspaces: Arc<Mutex<HashSet<String>>>,
    workspace_id: String,
}

impl VoiceWorkspaceGuard {
    /// 尝试占用工作区语音互斥名额；已被占用时返回 `None`。
    pub(super) fn try_acquire(
        workspaces: &Arc<Mutex<HashSet<String>>>,
        workspace_id: &str,
    ) -> Option<Self> {
        let mut guard = workspaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.insert(workspace_id.to_owned()) {
            return None;
        }
        Some(Self {
            workspaces: Arc::clone(workspaces),
            workspace_id: workspace_id.to_owned(),
        })
    }
}

impl Drop for VoiceWorkspaceGuard {
    fn drop(&mut self) {
        let mut guard = self
            .workspaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&self.workspace_id);
    }
}

/// 前脑流式线程向 WS 主循环回传的事件。
pub(super) enum FrontBrainEvent {
    /// 增量文本片段。
    Delta { epoch: u32, text: String },
    /// 本轮前脑生成收口。
    Finished {
        epoch: u32,
        result: Result<FrontBrainTurnOutput, String>,
    },
}

/// 主会话委派事件转发给双脑主循环的消息。
pub(super) struct HandoffEvent {
    interaction_id: String,
    signal: TurnSignal,
}

struct ActiveFrontTurn {
    epoch: u32,
    interaction_id: String,
    session_id: DaemonSessionId,
    utterance: String,
    cancel: Arc<AtomicBool>,
    is_announcement: bool,
}

/// 单条语音 WS 会话的双脑编排状态。
pub(super) struct DualBrainSession {
    bound_session_id: Option<DaemonSessionId>,
    history: FrontBrainHistory,
    handoffs: VoiceHandoffRegistry,
    announcer: SafeAnnouncer,
    active_front: Option<ActiveFrontTurn>,
    user_speaking: bool,
    handoff_seq: u32,
    fallback_recorded: bool,
    pub(super) front_tx: tokio_mpsc::Sender<FrontBrainEvent>,
    pub(super) front_rx: tokio_mpsc::Receiver<FrontBrainEvent>,
    pub(super) handoff_tx: tokio_mpsc::Sender<HandoffEvent>,
    pub(super) handoff_rx: tokio_mpsc::Receiver<HandoffEvent>,
}

impl DualBrainSession {
    pub(super) fn new() -> Self {
        let (front_tx, front_rx) = tokio_mpsc::channel(FRONT_BRAIN_CHANNEL_CAPACITY);
        let (handoff_tx, handoff_rx) = tokio_mpsc::channel(HANDOFF_CHANNEL_CAPACITY);
        Self {
            bound_session_id: None,
            history: FrontBrainHistory::new(),
            handoffs: VoiceHandoffRegistry::new(),
            announcer: SafeAnnouncer::new(),
            active_front: None,
            user_speaking: false,
            handoff_seq: 0,
            fallback_recorded: false,
            front_tx,
            front_rx,
            handoff_tx,
            handoff_rx,
        }
    }

    /// 在 `start` 阶段将当前语音 WS 不可变绑定到客户端声明的主会话标识。
    pub(super) fn bind_session(&mut self, session_id: &str) -> Result<DaemonSessionId, ()> {
        let parsed = DaemonSessionId::new(session_id.trim().to_owned()).map_err(|_| ())?;
        self.bound_session_id = Some(parsed.clone());
        Ok(parsed)
    }

    /// 返回当前语音连接绑定的主会话标识。
    pub(super) fn bound_session_id(&self) -> Option<&DaemonSessionId> {
        self.bound_session_id.as_ref()
    }

    /// 前脑已装配且当前模型/凭据可用时返回 `true`。
    pub(super) fn is_available(state: &GatewayHttpState) -> bool {
        state
            .voice_front_brain
            .as_ref()
            .is_some_and(|brain| brain.is_available())
    }

    /// 从宿主下发 JSON 文本帧中嗅探用户是否正在开口说话（`partial` 非空）。
    pub(super) fn observe_worker_text(&mut self, text: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        if value.get("type").and_then(serde_json::Value::as_str) == Some("partial") {
            let speaking = value
                .get("text")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|partial| !partial.trim().is_empty());
            if speaking {
                self.user_speaking = true;
            }
        }
    }

    /// 标记用户当前一句话结束（`Final` / 取消 / 切回聆听）。
    pub(super) fn clear_speaking(&mut self) {
        self.user_speaking = false;
    }

    /// 记录一次回退 M3 直投模式的指标（单会话去重记一次即可）。
    pub(super) fn record_fallback_if_configured(
        &mut self,
        state: &GatewayHttpState,
        metrics: &VoiceMetrics,
    ) {
        if state.voice_front_brain.is_some() && !self.fallback_recorded {
            self.fallback_recorded = true;
            metrics.record_front_brain_fallback();
        }
    }

    /// 取消当前正在生成的前脑与 TTS；绝不向主会话已委派 `Agent Run` 发送取消。
    pub(super) fn cancel_front_only(&mut self) {
        self.user_speaking = false;
        if let Some(active) = self.active_front.take() {
            active.cancel.store(true, Ordering::Release);
        }
    }

    /// 语音定稿进入前脑快答流；返回需要立即下发给 WS 客户端的状态/轮次帧。
    pub(super) async fn start_user_turn(
        &mut self,
        socket: &mut WebSocket,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        metrics: &Arc<VoiceMetrics>,
        request: &StartRequest,
        utterance: &str,
    ) -> Vec<String> {
        self.user_speaking = false;
        let content = utterance.trim();
        if content.is_empty() {
            voice.rejected();
            return vec![
                submit_rejected_json("转写文本为空"),
                state_json(TurnPhase::Listening.as_str()),
            ];
        }
        self.start_front_turn_inner(
            socket,
            state,
            voice,
            metrics,
            request,
            content.to_owned(),
            content.to_owned(),
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_front_turn_inner(
        &mut self,
        socket: &mut WebSocket,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        metrics: &Arc<VoiceMetrics>,
        request: &StartRequest,
        prompt_text: String,
        timeline_user_text: String,
        is_announcement: bool,
    ) -> Vec<String> {
        let Some(front_brain) = state.voice_front_brain.as_ref().map(Arc::clone) else {
            voice.rejected();
            return vec![state_json(TurnPhase::Listening.as_str())];
        };
        let Some(session_id) = self.bound_session_id.clone() else {
            voice.rejected();
            metrics.record_error("submit_rejected");
            return vec![
                submit_rejected_json("会话标识无效"),
                state_json(TurnPhase::Listening.as_str()),
            ];
        };
        send_json(socket, state_json(TurnPhase::Thinking.as_str())).await;

        let context = state.context.clone();
        let open_sid = session_id.clone();
        let workspace_id = request.workspace_id.clone();
        let reply_destination = request.reply_destination.clone();
        let opened = tokio::task::spawn_blocking(move || {
            context.open_voice_front_turn(
                &open_sid,
                &workspace_id,
                &reply_destination,
                &timeline_user_text,
            )
        })
        .await;

        let front_iid = match opened {
            Ok(Ok(id)) => id,
            Ok(Err(error)) => {
                voice.rejected();
                metrics.record_error("submit_rejected");
                return vec![
                    submit_rejected_json(reject_reason(&error)),
                    state_json(TurnPhase::Listening.as_str()),
                ];
            }
            Err(_) => {
                voice.rejected();
                metrics.record_error("submit_rejected");
                return vec![
                    submit_rejected_json("打开语音会话气泡失败"),
                    state_json(TurnPhase::Listening.as_str()),
                ];
            }
        };

        let assigned = voice.submitted(&front_iid);
        let turn_frame = turn_json(&front_iid, &assigned, session_id.as_str());
        let cancel = Arc::new(AtomicBool::new(false));
        let front_session_id = session_id.as_str().to_owned();
        self.active_front = Some(ActiveFrontTurn {
            epoch: assigned.epoch,
            interaction_id: front_iid,
            session_id,
            utterance: prompt_text.clone(),
            cancel: Arc::clone(&cancel),
            is_announcement,
        });

        let persona_instructions = state.voice_runtime.snapshot().persona_instructions();
        let front_request = FrontBrainRequest {
            session_id: front_session_id,
            persona_instructions,
            checkpoint: self.history.checkpoint().map(str::to_owned),
            history: self.history.messages(),
            active_handoffs: self.handoffs.snapshot(),
            budget_warning: self.history.budget_warning(),
            user_utterance: prompt_text,
            cancel,
        };
        let tx = self.front_tx.clone();
        let epoch = assigned.epoch;
        std::thread::spawn(move || {
            let delta_tx = tx.clone();
            let result = front_brain.stream_turn(
                front_request,
                Box::new(move |delta| {
                    let _ = delta_tx.blocking_send(FrontBrainEvent::Delta {
                        epoch,
                        text: delta.to_owned(),
                    });
                }),
            );
            let _ = tx.blocking_send(FrontBrainEvent::Finished { epoch, result });
        });

        vec![turn_frame]
    }

    /// 消费来自前脑流式线程的一条事件，返回需要下发到客户端 WS 的控制帧。
    pub(super) async fn handle_front_event(
        &mut self,
        event: FrontBrainEvent,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        worker: Option<&Arc<VoiceWorker>>,
        metrics: &Arc<VoiceMetrics>,
        request: Option<&StartRequest>,
        connection_session_id: &str,
    ) -> Vec<String> {
        match event {
            FrontBrainEvent::Delta { epoch, text } => {
                let Some(active) = self.active_front.as_ref() else {
                    return Vec::new();
                };
                if active.epoch != epoch || active.cancel.load(Ordering::Acquire) {
                    return Vec::new();
                }
                state.context.emit_voice_front_delta(
                    &active.session_id,
                    &active.interaction_id,
                    &text,
                );
                let speaks = voice.on_assistant_delta(&text);
                send_speaks(worker, &speaks);
                Vec::new()
            }
            FrontBrainEvent::Finished { epoch, result } => {
                let Some(active) = self.active_front.take() else {
                    return Vec::new();
                };
                if active.epoch != epoch {
                    self.active_front = Some(active);
                    return Vec::new();
                }
                if active.cancel.load(Ordering::Acquire) {
                    return Vec::new();
                }
                self.finish_front_turn(
                    active,
                    result,
                    state,
                    voice,
                    worker,
                    metrics,
                    request,
                    connection_session_id,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_front_turn(
        &mut self,
        active: ActiveFrontTurn,
        result: Result<FrontBrainTurnOutput, String>,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        worker: Option<&Arc<VoiceWorker>>,
        metrics: &Arc<VoiceMetrics>,
        request: Option<&StartRequest>,
        connection_session_id: &str,
    ) -> Vec<String> {
        let mut extra_frames = Vec::new();
        let mut compacted_in_turn = false;
        let final_spoken = match result {
            Ok(output) => {
                metrics.record_front_brain_turn(output.ttft_ms);
                let mut spoken = output.spoken_text;
                if let Some(req) = request {
                    for call in output.tool_calls {
                        if let Some(fallback_line) = self
                            .execute_tool_call(
                                call,
                                active.epoch,
                                state,
                                metrics,
                                req,
                                connection_session_id,
                                &mut compacted_in_turn,
                                &mut extra_frames,
                            )
                            .await
                            && spoken.trim().is_empty()
                        {
                            spoken = fallback_line;
                        }
                    }
                }
                spoken
            }
            Err(_) => {
                metrics.record_error("internal");
                "抱歉，刚才语音助手响应失败，请再说一次。".to_owned()
            }
        };

        let context = state.context.clone();
        let complete_sid = active.session_id.clone();
        let complete_iid = active.interaction_id.clone();
        let complete_text = final_spoken.clone();
        let _ = tokio::task::spawn_blocking(move || {
            context.complete_voice_front_turn(&complete_sid, &complete_iid, &complete_text)
        })
        .await;

        if !active.is_announcement
            && !compacted_in_turn
            && self.history.push_turn(&active.utterance, &final_spoken)
        {
            metrics.record_front_brain_compaction();
        }

        let plan = voice.on_turn_completed(Instant::now(), Some(&final_spoken));
        let complete_frames = apply_turn_complete_plan(plan, worker, &mut None);
        extra_frames.extend(complete_frames);
        extra_frames
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool_call(
        &mut self,
        call: FrontBrainToolCall,
        epoch: u32,
        state: &Arc<GatewayHttpState>,
        metrics: &Arc<VoiceMetrics>,
        request: &StartRequest,
        connection_session_id: &str,
        compacted: &mut bool,
        out_frames: &mut Vec<String>,
    ) -> Option<String> {
        let Some(bound_sid) = self.bound_session_id.clone() else {
            return Some("当前语音会话未绑定主会话。".to_owned());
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
                if let Some(existing_id) =
                    self.handoffs.check_duplicate(&instruction, Instant::now())
                {
                    metrics.record_handoff_deduplicated();
                    return Some(format!(
                        "相同的委派事项 {existing_id} 正在处理中，稍后有结果告诉你。"
                    ));
                }
                self.handoff_seq = self.handoff_seq.saturating_add(1);
                let envelope = voice_envelope(
                    request,
                    &bound_sid,
                    connection_session_id,
                    self.handoff_seq,
                    &instruction,
                );
                let context = state.context.clone();
                match tokio::task::spawn_blocking(move || context.submit_external_event(envelope))
                    .await
                {
                    Ok(Ok(receipt)) => {
                        metrics.record_handoff_dispatched();
                        let handoff_iid = receipt.interaction_id.as_str().to_owned();
                        let stop = Arc::new(AtomicBool::new(false));
                        self.handoffs.register(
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
                            self.handoff_tx.clone(),
                            stop,
                        );
                        Some("好的，我已经转交主会话异步处理，完成后马上告诉你。".to_owned())
                    }
                    _ => Some("委派提交失败，请稍后再试。".to_owned()),
                }
            }
            TOOL_QUERY_HANDOFF => {
                let handoff_id = call
                    .arguments
                    .get("handoff_id")
                    .and_then(serde_json::Value::as_str);
                Some(self.handoffs.format_status_summary(handoff_id))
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
                    self.handoffs.mark_cancelled(handoff_id);
                    metrics.record_handoff_cancelled();
                    Some("好的，已经帮你停掉刚才那个委派处理了。".to_owned())
                } else {
                    Some("当前没有正在执行的主会话委派。".to_owned())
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
                    return Some("当前会话未装配问答通道。".to_owned());
                };
                match control.answer_question(bound_sid.as_str(), call_id, answer) {
                    Ok(settled_call_id) => {
                        self.handoffs.resume_after_answer(&settled_call_id);
                        metrics.record_question_answered();
                        Some("好的，我已经把你的确认转达给主会话了。".to_owned())
                    }
                    Err(error) => Some(format!("提交回答失败：{error}")),
                }
            }
            TOOL_COMPACT_CONTEXT => {
                let summary = call
                    .arguments
                    .get("summary")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())?;
                if self.history.compact_with_summary(summary) {
                    *compacted = true;
                    metrics.record_front_brain_compaction();
                    Some("好的，我已经整理好前面的对话要点，继续说吧。".to_owned())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// 消费一条主会话委派通知（完成 / 提问 / 异常结束）并视情况入安全插话队列。
    pub(super) fn handle_handoff_event(&mut self, event: HandoffEvent) {
        match event.signal {
            TurnSignal::Question {
                call_id, summary, ..
            } => {
                if let Some(handoff_id) = self.handoffs.mark_waiting_question(
                    &event.interaction_id,
                    call_id.clone(),
                    summary.clone(),
                ) {
                    self.announcer.push(SafeAnnouncement::HandoffQuestion {
                        handoff_id,
                        call_id,
                        summary,
                    });
                }
            }
            TurnSignal::Completed { response, .. } => {
                if let Some((handoff_id, instruction)) = self
                    .handoffs
                    .mark_completed(&event.interaction_id, response.clone().unwrap_or_default())
                {
                    self.announcer.push(SafeAnnouncement::HandoffCompleted {
                        handoff_id,
                        instruction,
                        summary: response.unwrap_or_default(),
                    });
                }
            }
            TurnSignal::Closed { .. } => {
                let _ = self
                    .handoffs
                    .mark_failed(&event.interaction_id, "主会话事件流提前断开".to_owned());
            }
            TurnSignal::Delta { .. } | TurnSignal::ToolCall { .. } => {}
        }
    }

    /// 若当前处于安静的 `Listening` 且存在排队通知，拉起一条前脑安全插话轮次。
    pub(super) async fn maybe_announce_next(
        &mut self,
        socket: &mut WebSocket,
        state: &Arc<GatewayHttpState>,
        voice: &mut VoiceTurn,
        metrics: &Arc<VoiceMetrics>,
        request: Option<&StartRequest>,
    ) -> Vec<String> {
        let Some(request) = request else {
            return Vec::new();
        };
        if !Self::is_available(state) {
            return Vec::new();
        }
        let Some(announcement) = self.announcer.pop_if_ready(
            voice.phase(),
            self.user_speaking,
            self.active_front.is_some(),
        ) else {
            return Vec::new();
        };
        self.start_front_turn_inner(
            socket,
            state,
            voice,
            metrics,
            request,
            announcement.into_prompt_text(),
            "（委派进度播报）".to_owned(),
            true,
        )
        .await
    }
}

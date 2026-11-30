//! `/api/v1/voice` 的 WebSocket 入口：鉴权、升级、会话循环、超时与背压判决。
//!
//! 分工：本模块只管连接与编排；帧解析在 `gateway_voice_frames`，回合状态在
//! `gateway_voice_turn`，事件订阅在 `gateway_voice_turn_stream`，提供方工作线程与
//! 有界上行队列在 `gateway_voice_worker`，指标在 `gateway_voice_metrics`。

use super::GatewayHttpState;
use super::gateway_http_response::{bearer, unauthorized};
use super::gateway_voice_dual_brain::{
    DualBrainSession, VoiceWorkspaceGuard, apply_turn_complete_plan, new_session_id, reject_reason,
    send_speaks, spawn_front_brain_prewarm, voice_envelope,
};
use super::gateway_voice_frames::{CancelReason, Classified, StartRequest, classify};
use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_out_frames::{backpressure_json, error_json, state_json};
use super::gateway_voice_ready::ready_json;
use super::gateway_voice_turn::{
    DrainedOutcome, TurnPhase, VoiceTurn, drain_timeout_json, final_json, stop_audio_json,
    submit_rejected_json, turn_json,
};
use super::gateway_voice_turn_stream::{TurnSignal, spawn_turn_subscription};
use super::gateway_voice_worker::{
    MAX_AUDIO_FRAME_BYTES, PushOutcome, VoiceOut, VoiceOutSender, VoiceWorker,
};
use crate::infrastructure::gateway_auth::query_token;
use axon_domain::DaemonSessionId;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc as tokio_mpsc;

/// 连续超限多久后断连（PROTOCOL §4.2 的 `backpressure` 条件）。
#[derive(Debug, Clone, Copy)]
pub struct VoiceTimeouts {
    /// 连接后无有效帧即关闭。
    pub idle: Duration,
    /// 单次会话最长时长。
    pub session: Duration,
    /// `start` 到提供方 `warm`。
    pub warmup: Duration,
    /// `stopAudio` 到客户端 `playbackDrained` 的回执上限（PROTOCOL §5）。
    pub drained: Duration,
}

impl VoiceTimeouts {
    /// 合同值：30 s 空闲、120 s 会话、10 s 预热、10 s 停播回执（PROTOCOL §5）。
    pub const fn production() -> Self {
        Self {
            idle: Duration::from_secs(30),
            session: Duration::from_secs(120),
            warmup: Duration::from_secs(10),
            drained: Duration::from_secs(10),
        }
    }
}

impl Default for VoiceTimeouts {
    fn default() -> Self {
        Self::production()
    }
}

/// 连续超限多久后断连（PROTOCOL §4.2 的 `backpressure` 条件）。
const BACKPRESSURE_DISCONNECT_AFTER: Duration = Duration::from_secs(10);
/// 下行输出有界通道容量（约 64 块音频或控制帧）。
const VOICE_OUT_CAPACITY: usize = 64;
/// 回合事件订阅有界通道容量。
const TURN_SIGNAL_CAPACITY: usize = 128;

/// 超时判定：返回触发关闭的阶段；`idle` 为距上一帧的时长，`session` 为会话时长。
fn timeout_stage(
    idle: Duration,
    session: Option<Duration>,
    timeouts: &VoiceTimeouts,
) -> Option<&'static str> {
    if idle >= timeouts.idle {
        return Some("connect");
    }
    if session.is_some_and(|elapsed| elapsed >= timeouts.session) {
        return Some("listening");
    }
    None
}

/// WS 入口。
pub(super) async fn voice_ws(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    uri: Uri,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !state.context.authorize_request(
        bearer(&headers),
        query_token(
            uri.path_and_query()
                .map(|value| value.as_str())
                .unwrap_or("/"),
        ),
    ) {
        return unauthorized();
    }
    let timeouts = state.voice_timeouts;
    let metrics = Arc::clone(&state.voice_metrics);
    upgrade.on_upgrade(move |socket| session(socket, state, timeouts, metrics))
}

async fn session(
    socket: WebSocket,
    state: Arc<GatewayHttpState>,
    timeouts: VoiceTimeouts,
    metrics: Arc<VoiceMetrics>,
) {
    if serve_session(socket, &state, &timeouts, &metrics).await {
        metrics.session_finished();
    }
}

/// 会话主体；返回是否真的开始过会话（决定指标里的活跃数）。
async fn serve_session(
    mut socket: WebSocket,
    state: &Arc<GatewayHttpState>,
    timeouts: &VoiceTimeouts,
    metrics: &Arc<VoiceMetrics>,
) -> bool {
    let initial_runtime = state.voice_runtime.snapshot();
    send_json(&mut socket, ready_json(&initial_runtime)).await;
    let mut started = false;
    let mut request: Option<StartRequest> = None;
    let mut connection_session_id = String::new();
    let mut last_activity = Instant::now();
    // 120 s 上限只约束单轮连续收音阶段，多轮连续对话切回 listening 时清零重计。
    let mut listening_started: Option<Instant> = None;
    let mut worker: Option<Arc<VoiceWorker>> = None;
    let (out_tx, mut out_rx) = tokio_mpsc::channel::<VoiceOut>(VOICE_OUT_CAPACITY);
    let out_sender = VoiceOutSender::new(out_tx, Arc::clone(metrics));
    let (turn_tx, mut turn_rx) = tokio_mpsc::channel::<TurnSignal>(TURN_SIGNAL_CAPACITY);
    let mut downlink_buf = Vec::with_capacity(9 + 6_400);
    let mut voice = VoiceTurn::new(timeouts.drained);
    let mut dual = DualBrainSession::new();
    let mut _workspace_guard: Option<VoiceWorkspaceGuard> = None;
    // 当前轮的事件订阅；换轮或收线时置位停止标志。
    let mut subscription: Option<Arc<AtomicBool>> = None;

    loop {
        let now = Instant::now();
        let idle = now.saturating_duration_since(last_activity);
        let listening = listening_started.map(|s| now.saturating_duration_since(s));
        if let Some(stage) = timeout_stage(idle, listening, timeouts) {
            send_json(&mut socket, error_json("session_idle", stage)).await;
            close(&mut socket).await;
            break;
        }
        // 回执超时与慢工具/TTS 收尾必须在循环开头判定：持续有帧时不一定走到超时分支。
        if voice.on_drain_timeout(now) {
            force_drain_cleanup(&mut socket, metrics, &mut subscription).await;
            dual.clear_speaking();
            listening_started = Some(Instant::now());
            for frame in dual
                .maybe_announce_next(&mut socket, state, &mut voice, metrics, request.as_ref())
                .await
            {
                send_json(&mut socket, frame).await;
            }
            continue;
        }
        if let Some(stop) = voice.on_audio_end_timeout(now) {
            send_json(&mut socket, stop_audio_json(&stop)).await;
            continue;
        }
        if let Some(cue) = voice.take_due_cue(now)
            && let Some(handle) = worker.as_ref()
        {
            handle.cue_speak(cue.cue_id, 1, cue.kind, cue.text);
            continue;
        }
        // 空闲、单轮收音、停播回执、TTS 结束与慢工具 cue 取最小等待上限。
        let mut wait = timeouts.idle.saturating_sub(idle);
        if let Some(elapsed) = listening {
            wait = wait.min(timeouts.session.saturating_sub(elapsed));
        }
        if let Some(deadline) = voice.drain_deadline() {
            wait = wait.min(deadline.saturating_duration_since(now));
        }
        if let Some(deadline) = voice.audio_end_deadline() {
            wait = wait.min(deadline.saturating_duration_since(now));
        }
        if let Some(deadline) = voice.cue_deadline() {
            wait = wait.min(deadline.saturating_duration_since(now));
        }
        if let Some(handle) = worker.as_ref()
            && handle
                .overload_for()
                .is_some_and(|elapsed| elapsed >= BACKPRESSURE_DISCONNECT_AFTER)
        {
            let (frames, bytes) = handle.dropped_totals();
            send_json(&mut socket, backpressure_json(frames, bytes)).await;
            metrics.record_error("backpressure");
            handle.shutdown();
            close(&mut socket).await;
            break;
        }
        tokio::select! {
            message = tokio::time::timeout(wait, socket.recv()) => {
                let Ok(message) = message else {
                    let now = Instant::now();
                    if voice.on_drain_timeout(now) {
                        force_drain_cleanup(&mut socket, metrics, &mut subscription).await;
                        dual.clear_speaking();
                        listening_started = Some(Instant::now());
                        for frame in dual
                            .maybe_announce_next(
                                &mut socket,
                                state,
                                &mut voice,
                                metrics,
                                request.as_ref(),
                            )
                            .await
                        {
                            send_json(&mut socket, frame).await;
                        }
                        continue;
                    }
                    if let Some(stop) = voice.on_audio_end_timeout(now) {
                        send_json(&mut socket, stop_audio_json(&stop)).await;
                        continue;
                    }
                    if let Some(cue) = voice.take_due_cue(now)
                        && let Some(handle) = worker.as_ref()
                    {
                        handle.cue_speak(cue.cue_id, 1, cue.kind, cue.text);
                        continue;
                    }
                    let listening = listening_started.map(|s| now.saturating_duration_since(s));
                    if let Some(stage) = timeout_stage(
                        now.saturating_duration_since(last_activity),
                        listening,
                        timeouts,
                    ) {
                        send_json(&mut socket, error_json("session_idle", stage)).await;
                        close(&mut socket).await;
                        break;
                    }
                    continue;
                };
                let Some(Ok(message)) = message else { break };
                match message {
                    Message::Text(text) => {
                        last_activity = Instant::now();
                        match classify(started, &text) {
                            Ok(Classified::Start(request_wire)) => {
                                if dual.bind_session(&request_wire.session_id).is_err() {
                                    reject(&mut socket, "protocol_sequence").await;
                                    break;
                                }
                                let Some(guard) = VoiceWorkspaceGuard::try_acquire(
                                    &state.active_voice_workspaces,
                                    &request_wire.workspace_id,
                                ) else {
                                    metrics.record_error("voice_busy");
                                    reject(&mut socket, "voice_busy").await;
                                    break;
                                };
                                _workspace_guard = Some(guard);
                                started = true;
                                listening_started = Some(Instant::now());
                                metrics.session_started();
                                voice.set_read_aloud(request_wire.tts);
                                connection_session_id = new_session_id();
                                let session_id = connection_session_id.clone();
                                request = Some(request_wire);
                                spawn_front_brain_prewarm(state, metrics);
                                match state.spawn_voice_worker(
                                    &session_id,
                                    out_sender.clone(),
                                    timeouts.warmup,
                                    Arc::clone(metrics),
                                ) {
                                    Ok(handle) => worker = Some(handle),
                                    Err((error, ready)) => {
                                        send_json(&mut socket, error).await;
                                        if !ready {
                                            close(&mut socket).await;
                                            return true;
                                        }
                                    }
                                }
                            }
                            Ok(Classified::Stop(utterance_seq)) => {
                                if let Some(handle) = worker.as_ref() {
                                    handle.stop(utterance_seq);
                                }
                            }
                            Ok(Classified::Cancel(CancelReason::ClientClose)) => {
                                dual.cancel_front_only();
                                if let Some(stop) = voice.on_client_cancel(Instant::now()) {
                                    send_json(&mut socket, stop_audio_json(&stop)).await;
                                    if let Some(handle) = worker.as_ref() {
                                        handle.cancel(stop.reason);
                                    }
                                }
                                stop_subscription(&mut subscription);
                                if let Some(handle) = worker.as_ref() {
                                    handle.shutdown();
                                }
                                close(&mut socket).await;
                                break;
                            }
                            Ok(Classified::Cancel(CancelReason::UserCancel)) => {
                                // 打断仅作用于前脑响应与 TTS，绝不中止后台已委派 Agent Run。
                                dual.cancel_front_only();
                                if let Some(handle) = worker.as_ref() {
                                    handle.cancel("user_cancel");
                                }
                                if let Some(stop) = voice.on_client_cancel(Instant::now()) {
                                    send_json(&mut socket, stop_audio_json(&stop)).await;
                                    stop_subscription(&mut subscription);
                                }
                            }
                            Ok(Classified::PlaybackDrained(epoch)) => {
                                if voice.on_playback_drained(epoch) == DrainedOutcome::Accepted {
                                    metrics.record_audio_flushed();
                                    dual.clear_speaking();
                                    listening_started = Some(Instant::now());
                                    send_json(&mut socket, state_json(TurnPhase::Listening.as_str()))
                                        .await;
                                    for frame in dual
                                        .maybe_announce_next(
                                            &mut socket,
                                            state,
                                            &mut voice,
                                            metrics,
                                            request.as_ref(),
                                        )
                                        .await
                                    {
                                        send_json(&mut socket, frame).await;
                                    }
                                }
                            }
                            Ok(Classified::Ignored) => {}
                            Err(()) => {
                                reject(&mut socket, "protocol_sequence").await;
                                break;
                            }
                        }
                    }
                    Message::Binary(payload) => {
                        last_activity = Instant::now();
                        if !started || payload.first() != Some(&0x01) {
                            reject(&mut socket, "protocol_sequence").await;
                            break;
                        }
                        if payload.len() > MAX_AUDIO_FRAME_BYTES {
                            reject(&mut socket, "frame_oversize").await;
                            break;
                        }
                        if let Some(handle) = worker.as_ref()
                            && handle.push_audio(payload.slice(1..)) == PushOutcome::Queued
                        {
                            continue;
                        }
                        if let Some(handle) = worker.as_ref()
                            && handle.should_report_backpressure()
                        {
                            let (frames, bytes) = handle.dropped_totals();
                            send_json(&mut socket, backpressure_json(frames, bytes)).await;
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {}
                }
            }
            Some(out) = out_rx.recv() => {
                last_activity = Instant::now();
                match out {
                    VoiceOut::Text(text) => {
                        dual.observe_worker_text(&text);
                        send_json(&mut socket, text).await;
                    }
                    VoiceOut::Final {
                        utterance_seq,
                        text,
                        start_ms,
                        end_ms,
                        finalize_ms,
                    } => {
                        dual.clear_speaking();
                        send_json(
                            &mut socket,
                            final_json(utterance_seq, &text, start_ms, end_ms, finalize_ms),
                        )
                        .await;
                        if let Some(request) = request.as_ref() {
                            if !request.submit {
                                listening_started = Some(Instant::now());
                                send_json(&mut socket, state_json(TurnPhase::Listening.as_str()))
                                    .await;
                                continue;
                            }
                            let phase_events = if DualBrainSession::is_available(state) {
                                dual.start_user_turn(
                                    &mut socket,
                                    state,
                                    &mut voice,
                                    metrics,
                                    request,
                                    &text,
                                )
                                .await
                            } else if let Some(bound_sid) = dual.bound_session_id().cloned() {
                                dual.record_fallback_if_configured(state, metrics);
                                handle_final(
                                    &mut socket,
                                    state,
                                    &mut voice,
                                    &mut subscription,
                                    &turn_tx,
                                    metrics,
                                    request,
                                    &bound_sid,
                                    &connection_session_id,
                                    utterance_seq,
                                    &text,
                                )
                                .await
                            } else {
                                voice.rejected();
                                metrics.record_error("submit_rejected");
                                vec![submit_rejected_json("会话标识无效"), state_json(TurnPhase::Listening.as_str())]
                            };
                            listening_started = (voice.phase() == TurnPhase::Listening)
                                .then(Instant::now);
                            for event in phase_events {
                                send_json(&mut socket, event).await;
                            }
                        }
                    }
                    VoiceOut::Audio { epoch, seq, pcm } => {
                        if voice.accepts_audio(epoch) {
                            voice.record_audio_sent(epoch, pcm.len(), Instant::now());
                            encode_audio_frame_into(&mut downlink_buf, epoch, seq, &pcm);
                            let _ = socket
                                .send(Message::Binary(axum::body::Bytes::copy_from_slice(
                                    &downlink_buf,
                                )))
                                .await;
                        }
                    }
                    VoiceOut::CueAudio { cue_id, seq, pcm } => {
                        if voice.accepts_audio(cue_id) {
                            metrics.record_cue_emitted();
                            encode_audio_frame_into(
                                &mut downlink_buf,
                                cue_id,
                                seq | 0x8000_0000,
                                &pcm,
                            );
                            let _ = socket
                                .send(Message::Binary(axum::body::Bytes::copy_from_slice(
                                    &downlink_buf,
                                )))
                                .await;
                        }
                    }
                    VoiceOut::AudioEnd { epoch } => {
                        if let Some(stop) = voice.on_audio_end(Instant::now(), epoch) {
                            send_json(&mut socket, stop_audio_json(&stop)).await;
                        }
                    }
                }
            }
            Some(front_event) = dual.front_rx.recv() => {
                last_activity = Instant::now();
                let phase_before = voice.phase();
                let events = dual
                    .handle_front_event(
                        front_event,
                        state,
                        &mut voice,
                        worker.as_ref(),
                        metrics,
                        request.as_ref(),
                        &connection_session_id,
                    )
                    .await;
                for event in events {
                    send_json(&mut socket, event).await;
                }
                if phase_before != TurnPhase::Speaking && voice.phase() == TurnPhase::Speaking {
                    send_json(&mut socket, state_json(TurnPhase::Speaking.as_str())).await;
                }
            }
            Some(handoff_event) = dual.handoff_rx.recv() => {
                last_activity = Instant::now();
                dual.handle_handoff_event(handoff_event);
                for frame in dual
                    .maybe_announce_next(
                        &mut socket,
                        state,
                        &mut voice,
                        metrics,
                        request.as_ref(),
                    )
                    .await
                {
                    send_json(&mut socket, frame).await;
                }
            }
            Some(signal) = turn_rx.recv() => {
                last_activity = Instant::now();
                let phase_before = voice.phase();
                let events = handle_turn_signal(
                    &signal,
                    &mut voice,
                    &mut subscription,
                    worker.as_ref(),
                );
                for event in events {
                    send_json(&mut socket, event).await;
                }
                if phase_before != TurnPhase::Speaking && voice.phase() == TurnPhase::Speaking {
                    send_json(&mut socket, state_json(TurnPhase::Speaking.as_str())).await;
                }
            }
            else => break,
        }
    }
    stop_subscription(&mut subscription);
    if let Some(handle) = worker {
        handle.shutdown();
    }
    started
}

/// 提交定稿并为成功的一轮分配 epoch；返回还需要下发的状态帧。
#[allow(clippy::too_many_arguments)]
async fn handle_final(
    socket: &mut WebSocket,
    state: &Arc<GatewayHttpState>,
    voice: &mut VoiceTurn,
    subscription: &mut Option<Arc<AtomicBool>>,
    turn_tx: &tokio_mpsc::Sender<TurnSignal>,
    metrics: &Arc<VoiceMetrics>,
    request: &StartRequest,
    bound_sid: &DaemonSessionId,
    connection_session_id: &str,
    utterance_seq: u32,
    text: &str,
) -> Vec<String> {
    let content = text.trim();
    if content.is_empty() {
        voice.rejected();
        return vec![
            submit_rejected_json("转写文本为空"),
            state_json(TurnPhase::Listening.as_str()),
        ];
    }
    send_json(socket, state_json(TurnPhase::Thinking.as_str())).await;
    let envelope = voice_envelope(
        request,
        bound_sid,
        connection_session_id,
        utterance_seq,
        content,
    );
    let context = state.context.clone();
    let submitted =
        tokio::task::spawn_blocking(move || context.submit_external_event(envelope)).await;
    match submitted {
        Ok(Ok(receipt)) => {
            let interaction_id = receipt.interaction_id.as_str().to_owned();
            let assigned = voice.submitted(&interaction_id);
            let frame = turn_json(&interaction_id, &assigned, bound_sid.as_str());
            let stop = Arc::new(AtomicBool::new(false));
            if let Some(previous) = subscription.replace(Arc::clone(&stop)) {
                previous.store(true, Ordering::Relaxed);
            }
            spawn_turn_subscription(
                state.context.clone(),
                request.workspace_id.clone(),
                interaction_id,
                assigned.epoch,
                turn_tx.clone(),
                stop,
            );
            vec![frame]
        }
        Ok(Err(error)) => {
            voice.rejected();
            metrics.record_error("submit_rejected");
            vec![
                submit_rejected_json(reject_reason(&error)),
                state_json(TurnPhase::Listening.as_str()),
            ]
        }
        Err(_) => {
            voice.rejected();
            metrics.record_error("submit_rejected");
            vec![
                submit_rejected_json("提交任务未能完成"),
                state_json(TurnPhase::Listening.as_str()),
            ]
        }
    }
}

/// 处理订阅线程投递的助手增量、工具调用与终态；返回还需要下发的帧。
fn handle_turn_signal(
    signal: &TurnSignal,
    voice: &mut VoiceTurn,
    subscription: &mut Option<Arc<AtomicBool>>,
    worker: Option<&Arc<VoiceWorker>>,
) -> Vec<String> {
    match signal {
        TurnSignal::Delta { epoch, text } => {
            if *epoch != voice.epoch() {
                return Vec::new();
            }
            let speaks = voice.on_assistant_delta(text);
            send_speaks(worker, &speaks);
            Vec::new()
        }
        TurnSignal::ToolCall { epoch } => {
            if *epoch == voice.epoch() {
                voice.on_tool_call(Instant::now());
            }
            Vec::new()
        }
        TurnSignal::Question { .. } => Vec::new(),
        TurnSignal::Completed { epoch, response } => {
            if *epoch != voice.epoch() {
                return Vec::new();
            }
            let plan = voice.on_turn_completed(Instant::now(), response.as_deref());
            apply_turn_complete_plan(plan, worker, subscription)
        }
        TurnSignal::Closed { epoch } => {
            if *epoch != voice.epoch() {
                return Vec::new();
            }
            // 订阅断开后不会再有任何增量：按本轮结束收口，避免相位永久停在说话。
            let plan = voice.on_turn_completed(Instant::now(), None);
            apply_turn_complete_plan(plan, worker, subscription)
        }
    }
}

fn stop_subscription(slot: &mut Option<Arc<AtomicBool>>) {
    if let Some(stop) = slot.take() {
        stop.store(true, Ordering::Relaxed);
    }
}

fn encode_audio_frame_into(frame: &mut Vec<u8>, epoch: u32, seq: u32, pcm: &[u8]) {
    frame.clear();
    frame.reserve(9 + pcm.len());
    frame.push(0x02);
    frame.extend_from_slice(&epoch.to_be_bytes());
    frame.extend_from_slice(&seq.to_be_bytes());
    frame.extend_from_slice(pcm);
}

async fn reject(socket: &mut WebSocket, code: &str) {
    send_json(socket, error_json(code, "connect")).await;
    close(socket).await;
}

/// 停播回执超时：记 `internal` 并强制清理一侧的可见动作。
async fn force_drain_cleanup(
    socket: &mut WebSocket,
    metrics: &Arc<VoiceMetrics>,
    subscription: &mut Option<Arc<AtomicBool>>,
) {
    metrics.record_error("internal");
    metrics.record_drain_timeout();
    send_json(socket, drain_timeout_json()).await;
    send_json(socket, state_json(TurnPhase::Listening.as_str())).await;
    stop_subscription(subscription);
}

async fn send_json(socket: &mut WebSocket, payload: String) {
    let _ = socket.send(Message::Text(payload.into())).await;
}

async fn close(socket: &mut WebSocket) {
    let _ = socket.send(Message::Close(None)).await;
}

#[cfg(test)]
#[path = "gateway_voice_tests.rs"]
mod tests;

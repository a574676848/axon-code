//! 桌面端语音会话：麦克风上行与朗读音频下行。
//!
//! 麦克风上行由宿主建立一条独立的语音 WebSocket 连接：浏览器无法在握手头里
//! 携带网关凭据，音频也只有宿主能按协议加上 `0x01` 帧头。界面只负责采集、
//! 合帧与按 100 ms 推给宿主，连接生命周期与协议解析都在这里。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use tauri::Emitter;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::gateway;

/// 前端监听的语音事件名。
pub const VOICE_EVENT: &str = "axon://voice";
/// 建连超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// 等待服务端进入 `listening` 就绪态的超时。
const READY_TIMEOUT: Duration = Duration::from_secs(12);
/// 主动停话时留给 `client_close` 帧出港的宽限窗口，超时后再兜底中止任务。
const GRACEFUL_CLOSE_TIMEOUT: Duration = Duration::from_millis(250);
/// 上行音频帧头：与 PROTOCOL 的 `0x01` 一致。
const AUDIO_FRAME_KIND: u8 = 0x01;
/// 下行对话音频帧头：与 PROTOCOL 的 `0x02`（`[0x02][u32be epoch][u32be seq][s16le]`）一致。
const AUDIO_OUT_FRAME_KIND: u8 = 0x02;
/// 下行音频帧的最小头部长度（1 字节类型 + 4 字节 epoch + 4 字节 seq）。
const AUDIO_OUT_HEADER_LEN: usize = 9;
/// 宿主往网关 WS 的有界出站通道容量（含预留给控制帧的槽位）。
const OUTBOUND_QUEUE_CAPACITY: usize = 32;
/// 预留给控制命令（stop/cancel/playbackDrained）的槽位数，音频超载时优先保控制。
const CONTROL_RESERVED_SLOTS: usize = 4;

/// 单调递增的桌面语音会话代次，用于隔离迟到的旧任务事件与槽位清理。
static NEXT_SESSION_GEN: AtomicU64 = AtomicU64::new(1);

/// 一路语音会话：代次、出站命令通道、连接任务与当前句序号。
struct VoiceSession {
    generation: u64,
    tx: mpsc::Sender<Message>,
    task: tauri::async_runtime::JoinHandle<()>,
    utterance_seq: Arc<AtomicU32>,
}

/// 进程内唯一的语音会话槽；同一时刻只允许一路语音。
fn session_slot() -> &'static Mutex<Option<VoiceSession>> {
    static SLOT: OnceLock<Mutex<Option<VoiceSession>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn is_current_session(generation: u64) -> bool {
    session_slot().lock().ok().is_some_and(|slot| {
        slot.as_ref()
            .is_some_and(|session| session.generation == generation)
    })
}

fn clear_session_if_current(generation: u64) {
    let stale = session_slot().lock().ok().and_then(|mut slot| {
        if slot
            .as_ref()
            .is_some_and(|session| session.generation == generation)
        {
            slot.take()
        } else {
            None
        }
    });
    drop(stale);
}

/// 发送 `client_close` 后关闭出站发送端，让连接任务刷完收尾帧并自然退出，超时再兜底中止。
fn retire_session(session: VoiceSession) {
    let _ = session
        .tx
        .try_send(Message::Text(cancel_frame("client_close").into()));
    drop(session.tx);
    let task = session.task;
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(GRACEFUL_CLOSE_TIMEOUT).await;
        task.abort();
    });
}

/// 窗口隐藏或应用退出时主动收线，释放麦克风与后端工作区租约。
pub fn stop_active_session() {
    stop_current_session();
}

fn abort_session_if_current(generation: u64) {
    let stale = session_slot().lock().ok().and_then(|mut slot| {
        if slot
            .as_ref()
            .is_some_and(|session| session.generation == generation)
        {
            slot.take()
        } else {
            None
        }
    });
    if let Some(session) = stale {
        retire_session(session);
    }
}

/// 开始一轮语音会话：建连、发送 `start` 并等首个 `ready`。
///
/// 返回时连接已就绪，前端可以开始推送音频帧；重复调用会先结束上一路。
///
/// `session_id` 是这次语音要落进去的那条会话：语音入站与文本入口共用同一条会话，
/// 因此它必须由界面显式给出，宿主不派生、也不回落到「最近一条」。
///
/// # Errors
///
/// 缺少工作区、回复目的地或会话标识、网关不可达、鉴权失败或就绪超时。
#[tauri::command]
pub async fn voice_start(
    app: tauri::AppHandle,
    workspace_id: String,
    reply_destination: String,
    session_id: String,
    tts: Option<bool>,
    submit: Option<bool>,
    model: Option<String>,
    reasoning_effort: Option<String>,
) -> Result<(), String> {
    let workspace_id = workspace_id.trim();
    let reply_destination = reply_destination.trim();
    let session_id = session_id.trim();
    if workspace_id.is_empty() {
        return Err("当前会话缺少工作区，无法开始语音输入".to_owned());
    }
    if reply_destination.is_empty() {
        return Err("当前会话缺少回复目的地，无法开始语音输入".to_owned());
    }
    if session_id.is_empty() {
        return Err("当前会话缺少会话标识，无法开始语音输入".to_owned());
    }
    stop_current_session();
    let url = gateway::voice_websocket_url()?;
    let client_session_id = format!("desktop-{}", now_nanos());
    let start = start_frame(
        workspace_id,
        reply_destination,
        session_id,
        &client_session_id,
        tts.unwrap_or(false),
        submit.unwrap_or(false),
        model.as_deref(),
        reasoning_effort.as_deref(),
    );
    let generation = NEXT_SESSION_GEN.fetch_add(1, Ordering::Relaxed);
    let (tx, outbound) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
    let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
    let utterance_seq = Arc::new(AtomicU32::new(1));
    {
        // 持锁完成 spawn 与写槽，避免刚派生的任务先于写槽调用 `is_current_session` 而误判失配。
        let mut slot = session_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let task = tauri::async_runtime::spawn(run_session(
            app,
            url,
            start,
            outbound,
            ready_tx,
            Arc::clone(&utterance_seq),
            generation,
        ));
        *slot = Some(VoiceSession {
            generation,
            tx,
            task,
            utterance_seq,
        });
    }
    match tokio::time::timeout(READY_TIMEOUT, ready_rx).await {
        Ok(Ok(Ok(()))) => {
            if is_current_session(generation) {
                Ok(())
            } else {
                Err("语音会话已取消".to_owned())
            }
        }
        Ok(Ok(Err(message))) => {
            abort_session_if_current(generation);
            Err(message)
        }
        Ok(Err(_)) => {
            abort_session_if_current(generation);
            Err("语音会话在就绪前结束".to_owned())
        }
        Err(_) => {
            abort_session_if_current(generation);
            Err("语音会话就绪超时".to_owned())
        }
    }
}

/// 推入一帧 PCM：原始字节来自 Tauri 的 raw body，宿主在这里补协议帧头。
///
/// # Errors
///
/// 请求不是二进制、帧为空或当前没有语音会话。
#[tauri::command]
pub async fn voice_audio(request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("语音上行只接受二进制帧".to_owned());
    };
    if bytes.is_empty() {
        return Err("语音上行收到空帧".to_owned());
    }
    forward_audio(Message::Binary(audio_frame(bytes).into()))
}

/// 结束当前句：会话保持，服务端回 `final` 后前端把定稿写入正文。
///
/// # Errors
///
/// 语音连接已断开。
#[tauri::command]
pub fn voice_stop() -> Result<(), String> {
    let sequence = session_slot().lock().ok().and_then(|slot| {
        slot.as_ref()
            .map(|session| session.utterance_seq.load(Ordering::Relaxed))
    });
    let Some(sequence) = sequence else {
        return Ok(());
    };
    forward_control(Message::Text(stop_frame(sequence).into()))
}

/// 取消当前轮或主动收线（`reason` 只允许 `"user_cancel"` 或 `"client_close"`）。
///
/// # Errors
///
/// 原因取值非法。
#[tauri::command]
pub fn voice_cancel(reason: Option<String>) -> Result<(), String> {
    let normalized = match reason.as_deref().map(str::trim) {
        None | Some("") | Some("user_cancel") => "user_cancel",
        Some("client_close") => "client_close",
        Some(other) => return Err(format!("不支持的取消原因：{other}")),
    };
    if normalized == "client_close" {
        stop_current_session();
        return Ok(());
    }
    let _ = forward_control(Message::Text(cancel_frame(normalized).into()));
    Ok(())
}

/// 上报该轮下行音频已播放完毕或已清空队列（与服务端 `stopAudio` 闭环）。
///
/// # Errors
///
/// 会话已关闭时静默忽略并返回成功，避免收尾竞态报错。
#[tauri::command]
pub fn voice_playback_drained(epoch: u32) -> Result<(), String> {
    if epoch == 0 {
        return Ok(());
    }
    let _ = forward_control(Message::Text(playback_drained_frame(epoch).into()));
    Ok(())
}

/// 结束上一路会话；没有会话时是幂等的。
fn stop_current_session() {
    let previous = session_slot()
        .lock()
        .map(|mut slot| slot.take())
        .unwrap_or(None);
    if let Some(session) = previous {
        retire_session(session);
    }
}

/// 把一帧上行音频交给连接任务；队列接近上限时丢弃该帧并保住控制帧预留槽。
fn forward_audio(message: Message) -> Result<(), String> {
    let slot = session_slot()
        .lock()
        .map_err(|_| "语音会话状态不可用".to_owned())?;
    let Some(session) = slot.as_ref() else {
        return Err("语音会话尚未开始".to_owned());
    };
    if session.tx.capacity() <= CONTROL_RESERVED_SLOTS {
        return Ok(());
    }
    match session.tx.try_send(message) {
        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
        Err(mpsc::error::TrySendError::Closed(_)) => Err("语音连接已断开".to_owned()),
    }
}

/// 把一条控制消息交给连接任务（独占控制预留槽位，不受音频背压挤占）。
fn forward_control(message: Message) -> Result<(), String> {
    let slot = session_slot()
        .lock()
        .map_err(|_| "语音会话状态不可用".to_owned())?;
    let Some(session) = slot.as_ref() else {
        return Err("语音会话尚未开始".to_owned());
    };
    session.tx.try_send(message).map_err(|error| match error {
        mpsc::error::TrySendError::Full(_) => "语音控制通道繁忙".to_owned(),
        mpsc::error::TrySendError::Closed(_) => "语音连接已断开".to_owned(),
    })
}

/// 连接、发送首帧并持续转发事件，直到连接结束。
async fn run_session(
    app: tauri::AppHandle,
    url: String,
    start: String,
    mut outbound: mpsc::Receiver<Message>,
    ready: oneshot::Sender<Result<(), String>>,
    utterance_seq: Arc<AtomicU32>,
    generation: u64,
) {
    struct SessionSlotGuard(u64);
    impl Drop for SessionSlotGuard {
        fn drop(&mut self) {
            clear_session_if_current(self.0);
        }
    }

    let _slot_guard = SessionSlotGuard(generation);
    let mut ready = Some(ready);
    let request = match build_request(&url) {
        Ok(request) => request,
        Err(message) => {
            fail_ready(&mut ready, message);
            return;
        }
    };
    let connector = match tls_connector() {
        Ok(connector) => connector,
        Err(message) => {
            fail_ready(&mut ready, message);
            return;
        }
    };
    let connected = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector)),
    )
    .await;
    let (socket, _) = match connected {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => {
            fail_ready(&mut ready, describe_handshake(&error));
            return;
        }
        Err(_) => {
            fail_ready(&mut ready, "语音连接超时".to_owned());
            return;
        }
    };
    let (mut sink, mut stream) = socket.split();
    if let Err(error) = sink.send(Message::Text(start.into())).await {
        fail_ready(&mut ready, format!("发送语音会话首帧失败：{error}"));
        return;
    }
    let mut b64_buf = String::with_capacity(9_000);
    loop {
        tokio::select! {
            message = outbound.recv() => {
                let Some(message) = message else {
                    if ready.is_some() {
                        fail_ready(&mut ready, "语音控制通道已关闭".to_owned());
                    }
                    break;
                };
                if sink.send(message).await.is_err() {
                    if ready.is_some() {
                        fail_ready(&mut ready, "语音连接已断开".to_owned());
                    } else {
                        emit_if_current(&app, generation, &closed_frame("语音连接已断开"));
                    }
                    break;
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                            continue;
                        };
                        let kind = value
                            .get("type")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        if kind == "ready" {
                            emit_if_current(&app, generation, &value);
                            continue;
                        }
                        if kind == "error" && ready.is_some() {
                            let message = value
                                .get("message")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("语音会话启动失败")
                                .to_owned();
                            fail_ready(&mut ready, message);
                            break;
                        }
                        if kind == "state"
                            && value.get("state").and_then(serde_json::Value::as_str)
                                == Some("listening")
                            && let Some(sender) = ready.take()
                        {
                            let _ = sender.send(Ok(()));
                        }
                        if kind == "final"
                            && let Some(seq) = value
                                .get("utteranceSeq")
                                .and_then(serde_json::Value::as_u64)
                        {
                            update_utterance(&utterance_seq, seq);
                        }
                        if kind == "closed" {
                            if ready.is_some() {
                                let message = value
                                    .get("message")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("语音服务在就绪前关闭了连接")
                                    .to_owned();
                                fail_ready(&mut ready, message);
                            } else {
                                emit_if_current(&app, generation, &value);
                            }
                            break;
                        }
                        if matches!(
                            kind,
                            "state" | "partial" | "final" | "turn" | "stopAudio" | "error"
                        ) {
                            emit_if_current(&app, generation, &value);
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Some(frame) = decode_downlink_audio_into(&bytes, &mut b64_buf) {
                            emit_if_current(&app, generation, &frame);
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = sink.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        if ready.is_some() {
                            fail_ready(&mut ready, "语音服务在就绪前关闭了连接".to_owned());
                        } else {
                            emit_if_current(&app, generation, &closed_frame("语音服务已关闭连接"));
                        }
                        break;
                    }
                    Some(Err(error)) => {
                        if ready.is_some() {
                            fail_ready(&mut ready, format!("语音连接中断：{error}"));
                        } else {
                            emit_if_current(
                                &app,
                                generation,
                                &closed_frame(&format!("语音连接中断：{error}")),
                            );
                        }
                        break;
                    }
                }
            }
        }
    }
    let _ = sink.close().await;
}

/// 组装带 `Authorization: Bearer` 握手头的 WebSocket 请求（不再把凭据放进 URL 查询串）。
fn build_request(
    url: &str,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
    build_request_with_token(url, gateway::api_token().as_deref())
}

fn build_request_with_token(
    url: &str,
    token: Option<&str>,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, String> {
    let mut request = url
        .into_client_request()
        .map_err(|error| format!("构造语音连接请求失败：{error}"))?;
    if let Some(token) = token.map(str::trim).filter(|value| !value.is_empty()) {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "网关凭据含非法字符".to_owned())?;
        request.headers_mut().insert("authorization", value);
    }
    Ok(request)
}

/// 平台根证书的连接器：与会话事件流和 HTTP 客户端共用同一套系统信任来源。
fn tls_connector() -> Result<tokio_tungstenite::Connector, String> {
    let config = crate::connection::tls::platform_client_config()?;
    Ok(tokio_tungstenite::Connector::Rustls(config))
}

/// 把握手期错误翻译成可读结论；401/404 属于配置与版本问题，重试无益。
fn describe_handshake(error: &tokio_tungstenite::tungstenite::Error) -> String {
    if let tokio_tungstenite::tungstenite::Error::Http(response) = error {
        return match response.status().as_u16() {
            401 | 403 => "语音连接拒绝访问：网关凭据缺失或不匹配".to_owned(),
            404 => "语音连接地址不存在，后台服务版本可能过旧".to_owned(),
            status => format!("语音连接握手失败：HTTP {status}"),
        };
    }
    format!("语音连接失败：{error}")
}

/// 仅当该代次仍为当前活跃会话时，把一帧事件下发给桌面窗口。
fn emit_if_current(app: &tauri::AppHandle, generation: u64, payload: &serde_json::Value) {
    if is_current_session(generation) {
        let _ = app.emit(VOICE_EVENT, payload);
    }
}

/// 就绪前的失败交给等待方；已经就绪后不再重复通知。
fn fail_ready(ready: &mut Option<oneshot::Sender<Result<(), String>>>, message: String) {
    if let Some(sender) = ready.take() {
        let _ = sender.send(Err(message));
    }
}

/// 记录下一句序号：服务端 `final` 的序号决定下一次 `stop` 带什么。
fn update_utterance(current: &Arc<AtomicU32>, final_seq: u64) {
    let next = u32::try_from(final_seq)
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    current.store(next, Ordering::Relaxed);
}

/// `start` 首帧：字段与 PROTOCOL 2.1 一一对应。
#[allow(clippy::too_many_arguments)]
fn start_frame(
    workspace_id: &str,
    reply_destination: &str,
    session_id: &str,
    client_session_id: &str,
    tts: bool,
    submit: bool,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
) -> String {
    let mut payload = serde_json::json!({
        "type": "start",
        "protocolVersion": 1,
        "clientSessionId": client_session_id,
        "workspaceId": workspace_id,
        "replyDestination": reply_destination,
        /*
         * 目标会话标识：语音入站与文本入口写进同一条会话。
         * 网关按它落信封，缺省即拒，因此这里不省略、也不回落到「最近一条」。
         */
        "sessionId": session_id,
        "mode": if submit { "full_duplex" } else { "push_to_talk" },
        "lang": "zh",
        "tts": tts,
        /*
         * 定稿的去向由调用方声明：连续语音对话传 true（由网关提交成一轮并双工续话），
         * 听写传 false（只回文本）。
         */
        "submit": submit,
    });
    if let Some(model) = model.map(str::trim).filter(|value| !value.is_empty()) {
        payload["model"] = serde_json::Value::String(model.to_owned());
    }
    if let Some(effort) = reasoning_effort
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        payload["reasoningEffort"] = serde_json::Value::String(effort.to_owned());
    }
    payload.to_string()
}

/// `stop` 帧：只结束当前句，会话保持。
fn stop_frame(utterance_seq: u32) -> String {
    serde_json::json!({
        "type": "stop",
        "utteranceSeq": utterance_seq,
    })
    .to_string()
}

/// `cancel` 帧：用于打断当前说话轮次或通知服务端收线。
fn cancel_frame(reason: &str) -> String {
    serde_json::json!({
        "type": "cancel",
        "reason": reason,
    })
    .to_string()
}

/// `playbackDrained` 帧：通知服务端该轮音频已播完或清空。
fn playback_drained_frame(epoch: u32) -> String {
    serde_json::json!({
        "type": "playbackDrained",
        "epoch": epoch,
    })
    .to_string()
}

/// 解码服务端下行的 `0x02` 音频帧（`[0x02][u32be epoch][u32be seq][s16le]`），复用 base64 编码缓冲。
fn decode_downlink_audio_into(bytes: &[u8], b64_buf: &mut String) -> Option<serde_json::Value> {
    use base64::Engine as _;

    if bytes.len() <= AUDIO_OUT_HEADER_LEN || bytes.first().copied() != Some(AUDIO_OUT_FRAME_KIND) {
        return None;
    }
    let epoch = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let seq = u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
    let pcm = &bytes[AUDIO_OUT_HEADER_LEN..];
    if pcm.is_empty() || !pcm.len().is_multiple_of(2) {
        return None;
    }
    b64_buf.clear();
    base64::engine::general_purpose::STANDARD.encode_string(pcm, b64_buf);
    Some(serde_json::json!({
        "type": "audio",
        "epoch": epoch,
        "seq": seq,
        "pcmBase64": b64_buf.as_str(),
    }))
}

#[cfg(test)]
fn decode_downlink_audio(bytes: &[u8]) -> Option<serde_json::Value> {
    let mut b64_buf = String::with_capacity(bytes.len() * 2);
    decode_downlink_audio_into(bytes, &mut b64_buf)
}

/// 上行音频帧：协议要求首字节为 `0x01`，其后是 s16le PCM。
fn audio_frame(pcm: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(pcm.len() + 1);
    frame.push(AUDIO_FRAME_KIND);
    frame.extend_from_slice(pcm);
    frame
}

/// 连接主动收口时下发给前端的一帧，界面据此把入口复位。
fn closed_frame(reason: &str) -> serde_json::Value {
    serde_json::json!({ "type": "closed", "reason": reason })
}

/// 单调纳秒时间戳，用作客户端会话标识。
fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;

//! 阿里百炼（DashScope）双向流式语音识别：把 `run-task` / `finish-task` 协议翻译成 [`HostTransport`]。
//!
//! 上层 `VoiceBridge` 只认 `Control` / `Frame`，本模块负责三件事：
//! 1. `Warmup` 做就绪确认，`SessionStart` 建 WS 并发送 `run-task`（`streaming: "duplex"`），`UtteranceEnd` 发 `finish-task` 收尾；
//! 2. `send_bytes` 拆出管道帧中的裸 16 kHz PCM，以二进制帧实时上行；
//! 3. 下行 `result-generated` JSON 翻回 `Partial` / `Final`，`task-failed` 翻回 `Error`。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use axon_rustls_provider::ensure_rustls_crypto_provider;
use axon_voice_bridge::axon_voice_protocol::{
    Control, ErrorMsg, Final, Frame, Partial, Warm, decode_frame,
};
use axon_voice_bridge::{HostTransport, TransportError};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::protocol::Message;
use uuid::Uuid;

/// 默认识别端点：阿里百炼实时推理 WebSocket 双向流式通道。
pub(super) const DEFAULT_DASHSCOPE_ASR_ENDPOINT: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/inference";
/// 默认识别语言：缺省中文。
pub(super) const DEFAULT_DASHSCOPE_ASR_LANGUAGE: &str = "zh";
/// 建连与启动握手超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 句尾收口最长等待时长。
const FINISH_TIMEOUT: Duration = Duration::from_secs(5);
/// 音频输入采样率（Hz）。
const SAMPLE_RATE: u32 = 16_000;

/// 阿里百炼双向流式识别配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashscopeAsrConfig {
    /// 完整 WS 地址。
    pub endpoint: String,
    /// `Authorization: bearer` 凭据。
    pub api_key: String,
    /// 百炼语音识别模型 ID。
    pub model: String,
    /// 转写语言提示。
    pub language: String,
}

impl DashscopeAsrConfig {
    /// 补齐缺省端点与语言。
    #[must_use]
    pub fn new(
        endpoint: impl Into<String>,
        token: impl Into<String>,
        model: impl Into<String>,
        language: impl Into<String>,
    ) -> Self {
        let endpoint = endpoint.into();
        let endpoint = if endpoint.trim().is_empty() {
            DEFAULT_DASHSCOPE_ASR_ENDPOINT.to_owned()
        } else {
            endpoint.trim().to_owned()
        };
        let language = language.into();
        let language = if language.trim().is_empty() {
            DEFAULT_DASHSCOPE_ASR_LANGUAGE.to_owned()
        } else {
            language.trim().to_owned()
        };
        Self {
            endpoint,
            api_key: token.into(),
            model: model.into().trim().to_owned(),
            language,
        }
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 阿里百炼双向流式识别传输：单线程 runtime 驱动 WS 读写，不引入额外线程。
pub(super) struct DashscopeAsrTransport {
    runtime: tokio::runtime::Runtime,
    config: DashscopeAsrConfig,
    socket: Option<Socket>,
    task_id: Option<String>,
    pending: VecDeque<Frame>,
    utterance_seq: u32,
    language: String,
    last_partial: String,
    emitted_final_for_utterance: bool,
    request_open: bool,
    closed: bool,
}

impl DashscopeAsrTransport {
    /// 建立连接并初始化单线程运行时；缺少凭据或模型时立即失败。
    ///
    /// # Errors
    ///
    /// 缺少模型或密钥、端点非法、握手失败或超时。
    pub(super) fn open(config: &DashscopeAsrConfig) -> Result<Self, TransportError> {
        if config.api_key.trim().is_empty() || config.model.trim().is_empty() {
            return Err(TransportError::Write(
                "阿里百炼识别配置缺少密钥或模型标识".to_owned(),
            ));
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| TransportError::Write(format!("创建识别运行时失败：{error}")))?;
        Ok(Self {
            runtime,
            config: config.clone(),
            socket: None,
            task_id: None,
            pending: VecDeque::new(),
            utterance_seq: 0,
            language: config.language.clone(),
            last_partial: String::new(),
            emitted_final_for_utterance: false,
            request_open: false,
            closed: false,
        })
    }

    fn begin_task(&mut self) -> Result<(), TransportError> {
        if self.socket.is_some() && self.request_open {
            return Ok(());
        }
        self.drop_socket();
        let request = build_handshake_request(&self.config.endpoint, &self.config.api_key)?;
        let task_id = Uuid::new_v4().simple().to_string();
        let run_task = run_task_payload(&task_id, &self.config.model, &self.language);
        ensure_rustls_crypto_provider();
        let socket = self.runtime.block_on(async {
            let (mut socket, _) =
                tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request))
                    .await
                    .map_err(|_| TransportError::Timeout)?
                    .map_err(|error| TransportError::Write(format!("识别握手失败：{error}")))?;
            socket
                .send(Message::Text(run_task.into()))
                .await
                .map_err(|error| TransportError::Write(format!("识别首帧发送失败：{error}")))?;
            await_task_started(&mut socket, CONNECT_TIMEOUT).await?;
            Ok::<Socket, TransportError>(socket)
        })?;
        self.socket = Some(socket);
        self.task_id = Some(task_id);
        self.last_partial.clear();
        self.emitted_final_for_utterance = false;
        self.request_open = true;
        Ok(())
    }

    fn finish_utterance(&mut self) -> Result<(), TransportError> {
        let (Some(mut socket), Some(task_id)) = (self.socket.take(), self.task_id.take()) else {
            self.request_open = false;
            return Ok(());
        };
        let finish = finish_task_payload(&task_id);
        let events = self.runtime.block_on(async {
            let _ = socket.send(Message::Text(finish.into())).await;
            let mut collected = Vec::new();
            let deadline = Instant::now() + FINISH_TIMEOUT;
            while Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match tokio::time::timeout(remaining, socket.next()).await {
                    Ok(Some(Ok(Message::Text(text)))) => {
                        let parsed = parse_server_event(&text);
                        let done = matches!(
                            parsed,
                            ServerEvent::TaskFinished | ServerEvent::TaskFailed(_)
                        );
                        collected.push(parsed);
                        if done {
                            break;
                        }
                    }
                    Ok(Some(Ok(Message::Close(_))) | None) | Ok(Some(Err(_))) | Err(_) => break,
                    Ok(Some(Ok(_))) => {}
                }
            }
            let _ = socket.close(None).await;
            collected
        });
        self.request_open = false;
        for event in events {
            self.ingest_event(event);
        }
        if !self.emitted_final_for_utterance && !self.last_partial.trim().is_empty() {
            let text = std::mem::take(&mut self.last_partial);
            self.push_final(text, 0, 0);
        }
        self.last_partial.clear();
        self.emitted_final_for_utterance = false;
        Ok(())
    }

    fn drop_socket(&mut self) {
        if let Some(mut socket) = self.socket.take() {
            let _ = self.runtime.block_on(socket.close(None));
        }
        self.task_id = None;
        self.last_partial.clear();
        self.emitted_final_for_utterance = false;
        self.request_open = false;
    }

    fn next_message(&mut self, timeout: Duration) -> Result<Option<Message>, TransportError> {
        let Some(socket) = self.socket.as_mut() else {
            return Err(TransportError::Timeout);
        };
        let runtime = &self.runtime;
        let waited = runtime.block_on(async { tokio::time::timeout(timeout, socket.next()).await });
        match waited {
            Ok(Some(Ok(message))) => Ok(Some(message)),
            Ok(Some(Err(error))) => Err(TransportError::Read(format!("识别下行失败：{error}"))),
            Ok(None) => Ok(None),
            Err(_) => Err(TransportError::Timeout),
        }
    }

    fn ingest_event(&mut self, event: ServerEvent) {
        match event {
            ServerEvent::Sentence {
                text,
                is_final,
                begin_ms,
                end_ms,
            } => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return;
                }
                if is_final {
                    self.last_partial.clear();
                    self.push_final(trimmed.to_owned(), begin_ms, end_ms);
                } else if trimmed != self.last_partial {
                    self.last_partial = trimmed.to_owned();
                    self.pending
                        .push_back(Frame::Control(Control::Partial(Partial {
                            utterance_seq: self.utterance_seq,
                            text: trimmed.to_owned(),
                        })));
                }
            }
            ServerEvent::TaskFailed(code) => {
                self.pending
                    .push_back(Frame::Control(Control::Error(ErrorMsg {
                        code,
                        stage: "listening".to_owned(),
                        retryable: true,
                        detail: None,
                    })));
            }
            ServerEvent::TaskStarted | ServerEvent::TaskFinished | ServerEvent::Ignored => {}
        }
    }

    fn push_final(&mut self, text: String, start_ms: u64, end_ms: u64) {
        self.emitted_final_for_utterance = true;
        self.pending.push_back(Frame::Control(Control::Final(Final {
            utterance_seq: self.utterance_seq,
            text,
            start_ms,
            end_ms,
            finalize_ms: end_ms,
        })));
    }
}

impl HostTransport for DashscopeAsrTransport {
    fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        match control {
            Control::Warmup(warmup) => {
                self.pending.push_back(Frame::Control(Control::Warm(Warm {
                    family: warmup.family.clone(),
                    model: self.config.model.clone(),
                    rtf_p50: 0.0,
                    rss_kb: 0,
                })));
                Ok(())
            }
            Control::SessionStart(start) => {
                if !start.lang.trim().is_empty() {
                    self.language = start.lang.clone();
                }
                self.utterance_seq = 0;
                self.begin_task()
            }
            Control::UtteranceEnd(end) => {
                self.utterance_seq = end.utterance_seq;
                self.finish_utterance()
            }
            Control::Cancel(_) => {
                self.drop_socket();
                Ok(())
            }
            Control::Close => {
                self.drop_socket();
                self.closed = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        let frame = decode_frame(bytes)
            .map_err(|error| TransportError::Write(format!("管道帧非法：{error}")))?;
        let Frame::AudioIn(pcm) = frame else {
            return Err(TransportError::Write("识别只接受上行音频帧".to_owned()));
        };
        if pcm.is_empty() {
            return Ok(());
        }
        if !self.request_open {
            self.begin_task()?;
        }
        let Some(socket) = self.socket.as_mut() else {
            return Err(TransportError::Closed);
        };
        let runtime = &self.runtime;
        runtime
            .block_on(socket.send(Message::Binary(pcm.into())))
            .map_err(|error| {
                self.socket = None;
                self.task_id = None;
                self.request_open = false;
                TransportError::Write(format!("识别上行失败：{error}"))
            })
    }

    fn recv(&mut self, timeout: Duration) -> Result<Frame, TransportError> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        if self.closed {
            return Err(TransportError::Closed);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::Timeout);
            }
            let message = match self.next_message(remaining) {
                Ok(Some(message)) => message,
                Ok(None) => {
                    if self.request_open {
                        self.closed = true;
                        return Ok(Frame::Control(Control::Closed));
                    }
                    self.drop_socket();
                    return Err(TransportError::Timeout);
                }
                Err(TransportError::Timeout) => return Err(TransportError::Timeout),
                Err(error) => {
                    if !self.request_open {
                        self.drop_socket();
                        return Err(TransportError::Timeout);
                    }
                    self.closed = true;
                    return Err(error);
                }
            };
            match message {
                Message::Text(text) => {
                    let parsed = parse_server_event(&text);
                    if matches!(
                        parsed,
                        ServerEvent::TaskFinished | ServerEvent::TaskFailed(_)
                    ) {
                        self.drop_socket();
                    }
                    self.ingest_event(parsed);
                    if let Some(frame) = self.pending.pop_front() {
                        return Ok(frame);
                    }
                }
                Message::Close(_) => {
                    if self.request_open {
                        self.closed = true;
                        return Ok(Frame::Control(Control::Closed));
                    }
                    self.drop_socket();
                    return Err(TransportError::Timeout);
                }
                _ => {}
            }
        }
    }

    fn heartbeat_ok(&self, _now: Instant) -> bool {
        !self.closed
    }

    fn alive(&mut self) -> bool {
        !self.closed
    }

    fn terminate(&mut self) -> Option<i32> {
        None
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.drop_socket();
        self.closed = true;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ServerEvent {
    TaskStarted,
    Sentence {
        text: String,
        is_final: bool,
        begin_ms: u64,
        end_ms: u64,
    },
    TaskFinished,
    TaskFailed(String),
    Ignored,
}

fn build_handshake_request(
    endpoint: &str,
    api_key: &str,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, TransportError> {
    let mut request = endpoint
        .into_client_request()
        .map_err(|error| TransportError::Write(format!("识别端点非法：{error}")))?;
    let auth = HeaderValue::from_str(&format!("bearer {api_key}"))
        .map_err(|_| TransportError::Write("识别凭据含非法字符".to_owned()))?;
    request.headers_mut().insert(AUTHORIZATION, auth);
    Ok(request)
}

fn run_task_payload(task_id: &str, model: &str, language: &str) -> String {
    let mut parameters = serde_json::json!({
        "format": "pcm",
        "sample_rate": SAMPLE_RATE,
    });
    if !language.eq_ignore_ascii_case("auto") && !language.trim().is_empty() {
        parameters["language_hints"] = serde_json::json!([language]);
    }
    serde_json::json!({
        "header": {
            "action": "run-task",
            "task_id": task_id,
            "streaming": "duplex",
        },
        "payload": {
            "task_group": "audio",
            "task": "asr",
            "function": "recognition",
            "model": model,
            "parameters": parameters,
            "input": {},
        },
    })
    .to_string()
}

fn finish_task_payload(task_id: &str) -> String {
    serde_json::json!({
        "header": {
            "action": "finish-task",
            "task_id": task_id,
            "streaming": "duplex",
        },
        "payload": {
            "input": {},
        },
    })
    .to_string()
}

async fn await_task_started(socket: &mut Socket, timeout: Duration) -> Result<(), TransportError> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => match parse_server_event(&text) {
                ServerEvent::TaskStarted => return Ok(()),
                ServerEvent::TaskFailed(code) => {
                    return Err(TransportError::Read(format!("识别任务启动失败：{code}")));
                }
                _ => {}
            },
            Ok(Some(Ok(Message::Close(_))) | None) | Ok(Some(Err(_))) => {
                return Err(TransportError::Closed);
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => return Err(TransportError::Timeout),
        }
    }
    Err(TransportError::Timeout)
}

fn parse_server_event(raw: &str) -> ServerEvent {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return ServerEvent::Ignored;
    };
    let event = value
        .pointer("/header/event")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    match event {
        "task-started" => ServerEvent::TaskStarted,
        "task-finished" => ServerEvent::TaskFinished,
        "task-failed" => {
            let code = value
                .pointer("/header/error_code")
                .and_then(serde_json::Value::as_str)
                .map(|raw| format!("asr_{raw}"))
                .unwrap_or_else(|| "asr_task_failed".to_owned());
            ServerEvent::TaskFailed(code)
        }
        "result-generated" => {
            let Some(sentence) = value.pointer("/payload/output/sentence") else {
                return ServerEvent::Ignored;
            };
            let text = sentence
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let is_final = sentence
                .get("sentence_end")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let begin_ms = sentence
                .get("begin_time")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let end_ms = sentence
                .get("end_time")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(begin_ms);
            ServerEvent::Sentence {
                text,
                is_final,
                begin_ms,
                end_ms,
            }
        }
        _ => ServerEvent::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashscope_asr_run_task_and_finish_task_payloads_match_duplex_protocol() {
        let run: serde_json::Value =
            serde_json::from_str(&run_task_payload("t-1", "paraformer-realtime-v2", "zh"))
                .expect("合法 JSON");
        assert_eq!(run["header"]["action"], "run-task");
        assert_eq!(run["header"]["task_id"], "t-1");
        assert_eq!(run["header"]["streaming"], "duplex");
        assert_eq!(run["payload"]["model"], "paraformer-realtime-v2");
        assert_eq!(run["payload"]["parameters"]["sample_rate"], 16_000);
        assert_eq!(run["payload"]["parameters"]["language_hints"][0], "zh");

        let finish: serde_json::Value =
            serde_json::from_str(&finish_task_payload("t-1")).expect("合法 JSON");
        assert_eq!(finish["header"]["action"], "finish-task");
        assert_eq!(finish["header"]["task_id"], "t-1");
        assert_eq!(finish["header"]["streaming"], "duplex");
    }

    #[test]
    fn dashscope_asr_decodes_partial_final_and_failure_events() {
        assert_eq!(
            parse_server_event(r#"{"header":{"event":"task-started"}}"#),
            ServerEvent::TaskStarted
        );
        assert_eq!(
            parse_server_event(
                r#"{"header":{"event":"result-generated"},"payload":{"output":{"sentence":{"text":"你好","sentence_end":false,"begin_time":100,"end_time":300}}}}"#
            ),
            ServerEvent::Sentence {
                text: "你好".to_owned(),
                is_final: false,
                begin_ms: 100,
                end_ms: 300,
            }
        );
        assert_eq!(
            parse_server_event(
                r#"{"header":{"event":"result-generated"},"payload":{"output":{"sentence":{"text":"你好世界","sentence_end":true,"begin_time":100,"end_time":900}}}}"#
            ),
            ServerEvent::Sentence {
                text: "你好世界".to_owned(),
                is_final: true,
                begin_ms: 100,
                end_ms: 900,
            }
        );
        assert_eq!(
            parse_server_event(
                r#"{"header":{"event":"task-failed","error_code":"InvalidApiKey","error_message":"invalid key"}}"#
            ),
            ServerEvent::TaskFailed("asr_InvalidApiKey".to_owned())
        );
    }

    #[test]
    fn dashscope_asr_handshake_attaches_bearer_authorization() {
        let req = build_handshake_request(DEFAULT_DASHSCOPE_ASR_ENDPOINT, "secret-token")
            .expect("构造握手请求成功");
        assert_eq!(
            req.headers()
                .get(AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
            Some("bearer secret-token")
        );
    }
}

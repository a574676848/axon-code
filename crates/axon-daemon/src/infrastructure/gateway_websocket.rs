//! Gateway 通用 WebSocket 传输适配器。
//!
//! 全部连接共享同一个 current_thread runtime，因此接入线程只允许执行异步 IO：
//! durable 桥调用（提交、订阅）与连接收口都必须离开 runtime 线程，否则单条连接的
//! 一次同步阻塞或同步等待就会停掉整条接入面。
//!
//! **一条连接可以并存多条订阅**（会话流与车道流各占一路），每条订阅由自己的
//! `subscribeId` 标识，事件帧、订阅确认与订阅级错误一律回显该标识；每条订阅
//! 独立持有游标与投影线程，任一放慢或断开都不影响同一连接上的其它订阅。

#[cfg(test)]
use super::gateway_kernel::GatewayEventStream;
use super::gateway_kernel::{GatewayAdapter, GatewayContext, GatewayEvent, GatewayReplayReport};
#[cfg(test)]
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::{accept_hdr_async_with_config, tungstenite};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::Response as HttpResponse;
use tungstenite::protocol::WebSocketConfig;

#[path = "gateway_websocket_session.rs"]
mod gateway_websocket_session;
#[cfg(test)]
use gateway_websocket_session::WsClientRequest;
pub(crate) use gateway_websocket_session::{
    GatewayWsSocket, MAX_WS_FRAME_BYTES, MAX_WS_MESSAGE_BYTES, SubscriptionEntry, Subscriptions,
    forward_events, serve_ws_session,
};

const ADAPTER_ID: &str = "gateway-websocket";
const WS_PATH: &str = "/gateway/v1/ws";
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// 兜底帧：一条常量，不会挤掉正常事件帧。
const EVENT_PROJECTION_FAILED_FRAME: &str = r#"{"type":"error","error":"event_projection_failed"}"#;

/// 通用 WebSocket 适配器。
pub struct WebSocketGatewayAdapter {
    bind_addr: String,
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl WebSocketGatewayAdapter {
    /// 创建 WebSocket 适配器。
    #[must_use]
    pub fn new(bind_addr: impl Into<String>) -> Self {
        Self {
            bind_addr: bind_addr.into(),
            stop: Arc::new(AtomicBool::new(false)),
            handle: Mutex::new(None),
        }
    }
}

impl GatewayAdapter for WebSocketGatewayAdapter {
    fn adapter_id(&self) -> &str {
        ADAPTER_ID
    }

    fn start(&self, context: GatewayContext) -> Result<(), String> {
        let listener = TcpListener::bind(&self.bind_addr)
            .map_err(|error| format!("Gateway WebSocket 监听 {} 失败：{error}", self.bind_addr))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("Gateway WebSocket 设置非阻塞 listener 失败：{error}"))?;
        let stop = Arc::clone(&self.stop);
        stop.store(false, Ordering::Release);
        let handle = thread::spawn(move || run_server(listener, stop, context));
        *self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
        Ok(())
    }

    fn drain(&self) {
        self.stop.store(true, Ordering::Release);
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

/// 订阅确认帧：把 durable 回放的缺口如实交给客户端。
///
/// 三个可选字段只在真发生时出现，正常确认帧不塞零值噪声：
/// `skippedArchivedFrames` 是外置正文已被回收的帧数，`replayTruncated` 表示这次回放
/// 没追到 durable 尾，`resumeCursor` 是这次回放**真正覆盖到**的位置。截断时没有续读
/// 游标，客户端只能从头重来或当作完整回放渲染，因此两者必须同时出现。
#[must_use]
pub fn subscription_receipt(subscribe_id: &str, report: &GatewayReplayReport) -> serde_json::Value {
    let mut receipt = serde_json::json!({ "type": "subscribed", "subscribeId": subscribe_id });
    if report.skipped_archived_frames > 0 {
        receipt["skippedArchivedFrames"] = serde_json::Value::from(report.skipped_archived_frames);
    }
    if report.replay_truncated {
        receipt["replayTruncated"] = serde_json::Value::Bool(true);
        if let Some(cursor) = report.resume_cursor.as_deref() {
            receipt["resumeCursor"] = serde_json::Value::from(cursor);
        }
    }
    receipt
}

fn run_server(listener: TcpListener, stop: Arc<AtomicBool>, context: GatewayContext) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return,
    };
    runtime.block_on(async move {
        let listener = match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(_) => return,
        };
        while !stop.load(Ordering::Acquire) {
            let accepted = tokio::time::timeout(ACCEPT_POLL_INTERVAL, listener.accept()).await;
            let Ok(Ok((stream, peer))) = accepted else {
                continue;
            };
            let connection_context = context.clone();
            let connection_stop = Arc::clone(&stop);
            tokio::spawn(async move {
                match handle_connection(stream, connection_context, connection_stop).await {
                    Ok(()) => {}
                    Err(WsConnectionError::Handshake(error)) => {
                        let message = format!("[gateway-ws] 连接级失败 peer={peer} 原因={error}");
                        if is_peer_disconnect(&error) {
                            axon_logger::debug(&message);
                        } else {
                            axon_logger::error(&message);
                        }
                    }
                    Err(WsConnectionError::Session(error)) => {
                        axon_logger::debug(&format!(
                            "[gateway-ws] 会话结束 peer={peer} 原因={error}"
                        ));
                    }
                }
            });
        }
    });
}

enum WsConnectionError {
    Handshake(tungstenite::Error),
    Session(String),
}

async fn handle_connection(
    stream: TcpStream,
    context: GatewayContext,
    stop: Arc<AtomicBool>,
) -> Result<(), WsConnectionError> {
    let handshake_context = context.clone();
    let callback =
        move |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
            if request.uri().path() != WS_PATH {
                return Err(error_response(404, "not_found"));
            }
            let authorization = request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok());
            if !handshake_context.authorize_header(authorization) {
                return Err(error_response(401, "unauthorized"));
            }
            Ok(response)
        };
    let config = WebSocketConfig::default()
        .read_buffer_size(8 * 1024)
        .write_buffer_size(8 * 1024)
        .max_write_buffer_size(MAX_WS_FRAME_BYTES)
        .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WS_FRAME_BYTES));
    let socket = accept_hdr_async_with_config(stream, callback, Some(config))
        .await
        .map_err(WsConnectionError::Handshake)?;
    serve_ws_session(GatewayWsSocket::Tungstenite(socket), context, stop)
        .await
        .map_err(WsConnectionError::Session)
}

#[path = "gateway_websocket_event.rs"]
mod gateway_websocket_event;
#[path = "gateway_websocket_frames.rs"]
mod gateway_websocket_frames;
use gateway_websocket_frames::*;
pub(crate) use gateway_websocket_frames::{TaggedEvent, subscription_error_json};
#[path = "gateway_websocket_peer.rs"]
mod gateway_websocket_peer;
#[path = "gateway_websocket_submit.rs"]
mod gateway_websocket_submit;
use gateway_websocket_peer::*;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_wire_rejects_unknown_fields() {
        let result = serde_json::from_str::<WsClientRequest>(r#"{"type":"ping","unknown":true}"#);
        assert!(result.is_err());
    }

    #[test]
    fn websocket_submit_wire_rejects_external_workspace_and_session_fields() {
        // 外部事件不接受任何外部 Workspace 与会话标识：两个字段都属于未知字段。
        for payload in [
            r#"{"type":"submit","sourceChannel":"http","eventId":"event-1","workspaceId":"workspace-a","observedAtMs":100,"expiresAtMs":200,"content":"hello","replyChannel":"http","replyDestination":"client-1"}"#,
            r#"{"type":"submit","sourceChannel":"http","eventId":"event-1","sessionId":"01J8XQ7K3M4N5P6Q7R8S9T0V1W","observedAtMs":100,"expiresAtMs":200,"content":"hello","replyChannel":"http","replyDestination":"client-1"}"#,
        ] {
            assert!(
                serde_json::from_str::<WsClientRequest>(payload).is_err(),
                "外部事件不接受外部 Workspace 与会话标识：{payload}"
            );
        }
    }

    #[test]
    fn websocket_submit_wire_leaves_workspace_to_the_gateway() {
        let result = serde_json::from_str::<WsClientRequest>(
            r#"{"type":"submit","sourceChannel":"http","eventId":"event-1","observedAtMs":100,"expiresAtMs":200,"content":"hello","replyChannel":"http","replyDestination":"client-1"}"#,
        )
        .expect("外部事件报文应可解析");
        let WsClientRequest::Submit(request) = result else {
            panic!("应为 submit");
        };
        assert!(request.into_event().workspace_id.is_empty());
    }

    #[test]
    fn websocket_subscribe_wire_uses_camel_case_fields() {
        let result = serde_json::from_str::<WsClientRequest>(
            r#"{"type":"subscribe","subscribeId":"interaction:interaction-1","workspaceId":"workspace-a","interactionId":"interaction-1","resumeCursor":"cursor"}"#,
        )
        .expect("订阅帧字段应与 Submit 信封同为 camelCase");
        let WsClientRequest::Subscribe {
            subscribe_id,
            workspace_id,
            interaction_id,
            resume_cursor,
            ..
        } = result
        else {
            panic!("应为 subscribe");
        };
        assert_eq!(subscribe_id.as_deref(), Some("interaction:interaction-1"));
        assert_eq!(workspace_id, "workspace-a");
        assert_eq!(interaction_id.as_deref(), Some("interaction-1"));
        assert_eq!(resume_cursor.as_deref(), Some("cursor"));

        assert!(
            serde_json::from_str::<WsClientRequest>(
                r#"{"type":"subscribe","subscribeId":"interaction:interaction-1","workspace_id":"workspace-a","interaction_id":"interaction-1"}"#,
            )
            .is_err(),
            "旧 snake_case 字段必须被拒绝，同一协议不允许两套命名并存"
        );
    }

    #[test]
    fn websocket_subscribe_wire_rejects_bare_session_target() {
        // 轮次头目标只由 `subscribeId` 推导：订阅帧不再接受独立的会话字段，
        // 旧形态按未知字段被明确拒绝，不会静默忽略一个与标识不一致的目标。
        let result = serde_json::from_str::<WsClientRequest>(
            r#"{"type":"subscribe","subscribeId":"session-turns:parent--subagent--root","workspaceId":"workspace-a","sessionId":"parent--subagent--root"}"#,
        );
        assert!(result.is_err(), "订阅帧不得携带独立的会话目标");
    }

    #[test]
    fn websocket_subscribe_wire_keeps_missing_subscribe_id_visible() {
        // 缺标识不交给 serde 报错：解析成 None，由 handle_request 回可读的
        // `subscribe_missing_id`，错误码稳定且与文案解耦。
        let result = serde_json::from_str::<WsClientRequest>(
            r#"{"type":"subscribe","workspaceId":"workspace-a","interactionId":"interaction-1"}"#,
        )
        .expect("缺 subscribeId 的订阅帧必须仍可解析，才能回可读错误码");
        let WsClientRequest::Subscribe { subscribe_id, .. } = result else {
            panic!("应为 subscribe");
        };
        assert!(subscribe_id.is_none(), "缺字段必须解析为 None 而不是空串");
    }

    #[test]
    fn websocket_unsubscribe_wire_carries_subscribe_id() {
        let result = serde_json::from_str::<WsClientRequest>(
            r#"{"type":"unsubscribe","subscribeId":"session:parent--subagent--root"}"#,
        )
        .expect("取消订阅帧应可解析");
        let WsClientRequest::Unsubscribe { subscribe_id } = result else {
            panic!("应为 unsubscribe");
        };
        assert_eq!(subscribe_id, "session:parent--subagent--root");
    }

    #[test]
    fn websocket_event_projection_is_bounded_to_structured_fields() {
        let tagged = TaggedEvent {
            subscribe_id: "interaction:interaction-1".to_owned(),
            event: GatewayEvent {
                event_type: "turn_delta".to_owned(),
                payload_json: "{\"text\":\"ok\"}".to_owned(),
                cursor: Some("cursor".to_owned()),
                replay: true,
            },
        };
        let output = event_json(&tagged);
        assert!(output.contains("turn_delta"));
        // 载荷必须是内嵌对象而不是转义字符串：帧体量不该被二次转义放大。
        assert!(output.contains(r#""payload":{"text":"ok"}"#), "{output}");
        assert!(
            !output.contains(r#"\"text\""#),
            "载荷不得再转义一层：{output}"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&output).expect("事件帧")["replay"],
            true
        );
        assert!(
            output.contains("\"subscribeId\":\"interaction:interaction-1\""),
            "事件帧必须回显订阅标识，多路订阅才能各归其位"
        );
        assert!(!output.contains("Authorization"));
    }

    #[test]
    fn subscription_error_frames_echo_the_subscribe_id_when_known() {
        assert!(
            subscription_error_json("subscribe_duplicate_id", Some("session:a"))
                .contains("\"subscribeId\":\"session:a\""),
            "订阅级错误必须带标识，客户端才能定位被拒的那一路"
        );
        assert!(
            subscription_error_json("subscription_rejected", Some("interaction:b"))
                .contains("\"subscribeId\":\"interaction:b\""),
            "目标被拒同样要回显标识：一条连接上可能并存多路订阅"
        );
        assert!(
            !error_json("subscribe_missing_id").contains("subscribeId"),
            "连标识都没有的请求无法回显标识，只能给出可读错误码"
        );
    }
}

#[cfg(test)]
#[path = "gateway_websocket_tests.rs"]
mod gateway_websocket_tests;

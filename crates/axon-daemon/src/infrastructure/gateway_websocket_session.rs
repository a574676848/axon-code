//! WebSocket 连接会话与多路订阅转发（由独立 WS 端口与同口 HTTP 路由共用）。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use axum::extract::ws::{Message as AxumMessage, WebSocket as AxumSocket};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::Message as TungsteniteMessage;

use super::super::gateway_kernel::{
    GatewayContext, GatewayEventStream, GatewaySubscriptionRequest,
};
use super::super::gateway_websocket_notifications;
use super::super::gateway_websocket_turns;
use super::gateway_websocket_event::WsEventRequest;
use super::gateway_websocket_frames::{
    TaggedEvent, error_json, event_json, subscription_error_json,
};
use super::gateway_websocket_submit;
use super::subscription_receipt;

/// 上行单帧大小上限（16 MiB）。
pub(crate) const MAX_WS_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// 上行整条消息上限（64 MiB）。
pub(crate) const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// 连接级出站事件队列容量。
const EVENT_QUEUE_CAPACITY: usize = 64;
/// 单条 WebSocket 连接允许并存的最大订阅数量。
pub(crate) const MAX_SUBSCRIPTIONS_PER_CONNECTION: usize = 64;
/// WebSocket 出站单帧发送超时。
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(15);
/// WebSocket Close 握手超时。
const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// 两条接入路径（独立 WS 端口 / axum HTTP 升级）共用的 WebSocket 连接句柄。
pub(crate) enum GatewayWsSocket {
    /// 来自独立 `tokio-tungstenite` 监听。
    Tungstenite(WebSocketStream<TcpStream>),
    /// 来自同口 HTTP Router 的 `axum` 升级。
    Axum(AxumSocket),
}

enum IncomingWsFrame {
    Text(String),
    Binary,
    Ping(Vec<u8>),
    Pong,
    Close,
}

impl GatewayWsSocket {
    async fn recv_frame(&mut self) -> Result<Option<IncomingWsFrame>, String> {
        match self {
            Self::Tungstenite(socket) => match socket.next().await {
                None => Ok(None),
                Some(Err(error)) => Err(error.to_string()),
                Some(Ok(frame)) => Ok(Some(match frame {
                    TungsteniteMessage::Text(text) => IncomingWsFrame::Text(text.to_string()),
                    TungsteniteMessage::Binary(_) => IncomingWsFrame::Binary,
                    TungsteniteMessage::Ping(payload) => IncomingWsFrame::Ping(payload.to_vec()),
                    TungsteniteMessage::Pong(_) => IncomingWsFrame::Pong,
                    TungsteniteMessage::Close(_) => IncomingWsFrame::Close,
                    TungsteniteMessage::Frame(_) => IncomingWsFrame::Pong,
                })),
            },
            Self::Axum(socket) => match socket.recv().await {
                None => Ok(None),
                Some(Err(error)) => Err(error.to_string()),
                Some(Ok(frame)) => Ok(Some(match frame {
                    AxumMessage::Text(text) => IncomingWsFrame::Text(text.to_string()),
                    AxumMessage::Binary(_) => IncomingWsFrame::Binary,
                    AxumMessage::Ping(payload) => IncomingWsFrame::Ping(payload.to_vec()),
                    AxumMessage::Pong(_) => IncomingWsFrame::Pong,
                    AxumMessage::Close(_) => IncomingWsFrame::Close,
                })),
            },
        }
    }

    pub(crate) async fn send_text(&mut self, text: String) -> Result<(), String> {
        let send_fut = async {
            match self {
                Self::Tungstenite(socket) => socket
                    .send(TungsteniteMessage::Text(text.into()))
                    .await
                    .map_err(|error| error.to_string()),
                Self::Axum(socket) => socket
                    .send(AxumMessage::Text(text.into()))
                    .await
                    .map_err(|error| error.to_string()),
            }
        };
        tokio::time::timeout(WS_SEND_TIMEOUT, send_fut)
            .await
            .map_err(|_| "WebSocket 发送文本超时".to_owned())?
    }

    async fn send_pong(&mut self, payload: Vec<u8>) -> Result<(), String> {
        let pong_fut = async {
            match self {
                Self::Tungstenite(socket) => socket
                    .send(TungsteniteMessage::Pong(payload.into()))
                    .await
                    .map_err(|error| error.to_string()),
                Self::Axum(socket) => socket
                    .send(AxumMessage::Pong(payload.into()))
                    .await
                    .map_err(|error| error.to_string()),
            }
        };
        tokio::time::timeout(WS_SEND_TIMEOUT, pong_fut)
            .await
            .map_err(|_| "WebSocket 发送 Pong 超时".to_owned())?
    }

    async fn close(&mut self) {
        let close_fut = async {
            match self {
                Self::Tungstenite(socket) => {
                    let _ = socket.close(None).await;
                }
                Self::Axum(socket) => {
                    let _ = socket.send(AxumMessage::Close(None)).await;
                }
            }
        };
        let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, close_fut).await;
    }
}

/// 运行一条已完成握手鉴权的 WebSocket 会话。
pub(crate) async fn serve_ws_session(
    mut socket: GatewayWsSocket,
    context: GatewayContext,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let permit = match context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(_) => {
            socket.send_text(error_json("gateway_busy")).await?;
            socket.close().await;
            return Ok(());
        }
    };
    let (event_sender, mut event_receiver) = mpsc::channel::<TaggedEvent>(EVENT_QUEUE_CAPACITY);
    let mut subscriptions: Subscriptions = HashMap::new();
    let result = loop {
        if stop.load(Ordering::Acquire) {
            socket.close().await;
            break Ok(());
        }
        tokio::select! {
            incoming = socket.recv_frame() => {
                match incoming {
                    Ok(None) | Ok(Some(IncomingWsFrame::Close)) => break Ok(()),
                    Ok(Some(IncomingWsFrame::Text(text))) => {
                        if text.len() > MAX_WS_FRAME_BYTES {
                            if let Err(error) = socket.send_text(error_json("message_too_large")).await {
                                break Err(error);
                            }
                            continue;
                        }
                        match handle_request(&mut socket, &context, &event_sender, &mut subscriptions, &text).await {
                            Ok(true) => {}
                            Ok(false) => break Ok(()),
                            Err(error) => break Err(error),
                        }
                    }
                    Ok(Some(IncomingWsFrame::Binary)) => {
                        if let Err(error) = socket.send_text(error_json("text_message_required")).await {
                            break Err(error);
                        }
                    }
                    Ok(Some(IncomingWsFrame::Ping(payload))) => {
                        if let Err(error) = socket.send_pong(payload).await {
                            break Err(error);
                        }
                    }
                    Ok(Some(IncomingWsFrame::Pong)) => {}
                    Err(error) => break Err(error),
                }
            }
            event = event_receiver.recv() => {
                let Some(event) = event else { break Ok(()); };
                if let Err(error) = socket.send_text(event_json(&event)).await {
                    break Err(error);
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    };
    let threads = subscriptions
        .drain()
        .filter_map(|(_, mut entry)| entry.take_thread())
        .collect::<Vec<_>>();
    drop(event_sender);
    drop(event_receiver);
    drop(permit);
    if !threads.is_empty() {
        let _ = tokio::task::spawn_blocking(move || {
            for thread in threads {
                let _ = thread.join();
            }
        })
        .await;
    }
    result
}

async fn handle_request(
    socket: &mut GatewayWsSocket,
    context: &GatewayContext,
    event_sender: &mpsc::Sender<TaggedEvent>,
    subscriptions: &mut Subscriptions,
    text: &str,
) -> Result<bool, String> {
    let request = match serde_json::from_str::<WsClientRequest>(text) {
        Ok(request) => request,
        Err(_) => {
            socket.send_text(error_json("invalid_json")).await?;
            return Ok(true);
        }
    };
    match request {
        WsClientRequest::Submit(event) => {
            let response = gateway_websocket_submit::submit_response(context, event).await;
            socket.send_text(response).await?;
        }
        WsClientRequest::Subscribe {
            subscribe_id,
            workspace_id,
            interaction_id,
            resume_cursor,
            ..
        } => {
            let subscribe_id = subscribe_id.unwrap_or_default().trim().to_owned();
            if subscribe_id.is_empty() {
                socket.send_text(error_json("subscribe_missing_id")).await?;
                return Ok(true);
            }
            if subscriptions.contains_key(&subscribe_id) {
                socket
                    .send_text(subscription_error_json(
                        "subscribe_duplicate_id",
                        Some(&subscribe_id),
                    ))
                    .await?;
                return Ok(true);
            }
            if subscriptions.len() >= MAX_SUBSCRIPTIONS_PER_CONNECTION {
                socket
                    .send_text(subscription_error_json(
                        "subscription_limit_reached",
                        Some(&subscribe_id),
                    ))
                    .await?;
                return Ok(true);
            }
            if let Some(turns_session_id) = gateway_websocket_turns::turns_target(&subscribe_id) {
                return gateway_websocket_turns::handle_subscribe(
                    context,
                    &subscribe_id,
                    &workspace_id,
                    turns_session_id,
                    event_sender,
                    subscriptions,
                    socket,
                )
                .await;
            }
            if let Some(notifications_session_id) =
                gateway_websocket_notifications::notifications_target(&subscribe_id)
            {
                return gateway_websocket_notifications::handle_subscribe(
                    context,
                    &subscribe_id,
                    &workspace_id,
                    notifications_session_id,
                    event_sender,
                    subscriptions,
                    socket,
                )
                .await;
            }
            let interaction_id = interaction_id.unwrap_or_default();
            if interaction_id.trim().is_empty() {
                socket
                    .send_text(subscription_error_json(
                        "subscribe_missing_interaction",
                        Some(&subscribe_id),
                    ))
                    .await?;
                return Ok(true);
            }
            let subscription = GatewaySubscriptionRequest {
                workspace_id,
                interaction_id,
                resume_cursor,
            };
            let subscribe_context = context.clone();
            let stream = match tokio::task::spawn_blocking(move || {
                subscribe_context.subscribe(subscription)
            })
            .await
            {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    axon_logger::warning(&format!(
                        "[gateway-ws] 订阅被拒 id={subscribe_id} 原因={error:?}"
                    ));
                    socket
                        .send_text(subscription_error_json(
                            "subscription_rejected",
                            Some(&subscribe_id),
                        ))
                        .await?;
                    return Ok(true);
                }
                Err(_) => {
                    socket
                        .send_text(subscription_error_json(
                            "subscription_rejected",
                            Some(&subscribe_id),
                        ))
                        .await?;
                    return Ok(true);
                }
            };
            let replay_report = stream.replay_report();
            let thread_sender = event_sender.clone();
            let shutdown = Arc::new(AtomicBool::new(false));
            let thread_shutdown = Arc::clone(&shutdown);
            let tag = subscribe_id.clone();
            let thread = match thread::Builder::new()
                .name(format!(
                    "axon-ws-sub-{}",
                    subscribe_id.chars().take(24).collect::<String>()
                ))
                .spawn(move || forward_events(&tag, stream, thread_sender, thread_shutdown))
            {
                Ok(thread) => thread,
                Err(error) => {
                    axon_logger::warning(&format!(
                        "[gateway-ws] 启动订阅转发线程失败 id={subscribe_id} 原因={error}"
                    ));
                    socket
                        .send_text(subscription_error_json(
                            "subscription_rejected",
                            Some(&subscribe_id),
                        ))
                        .await?;
                    return Ok(true);
                }
            };
            subscriptions.insert(
                subscribe_id.clone(),
                SubscriptionEntry {
                    thread: Some(thread),
                    shutdown,
                },
            );
            let receipt = subscription_receipt(&subscribe_id, &replay_report);
            socket.send_text(receipt.to_string()).await?;
        }
        WsClientRequest::Unsubscribe { subscribe_id } => {
            subscriptions.remove(subscribe_id.trim());
            socket
                .send_text(
                    serde_json::json!({ "type": "unsubscribed", "subscribeId": subscribe_id })
                        .to_string(),
                )
                .await?;
        }
        WsClientRequest::Ping {} => {
            socket
                .send_text(serde_json::json!({ "type": "pong" }).to_string())
                .await?;
        }
    }
    Ok(true)
}

/// 一条订阅在连接内的资源。
pub(crate) struct SubscriptionEntry {
    pub(crate) thread: Option<JoinHandle<()>>,
    pub(crate) shutdown: Arc<AtomicBool>,
}

impl SubscriptionEntry {
    fn take_thread(&mut self) -> Option<JoinHandle<()>> {
        self.thread.take()
    }
}

impl Drop for SubscriptionEntry {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
    }
}

/// 一条连接上并存的全部订阅，按 `subscribeId` 索引。
pub(crate) type Subscriptions = HashMap<String, SubscriptionEntry>;

/// 把阻塞式事件流转发到连接的异步事件发送通道。
pub(crate) fn forward_events(
    subscribe_id: &str,
    mut stream: Box<dyn GatewayEventStream>,
    sender: mpsc::Sender<TaggedEvent>,
    shutdown: Arc<AtomicBool>,
) {
    let subscribe_id = subscribe_id.to_owned();
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        match stream.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(event)) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                let mut item = TaggedEvent {
                    subscribe_id: subscribe_id.clone(),
                    event,
                };
                loop {
                    if shutdown.load(Ordering::Acquire) {
                        return;
                    }
                    match sender.try_send(item) {
                        Ok(()) => break,
                        Err(mpsc::error::TrySendError::Full(returned)) => {
                            item = returned;
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => return,
                    }
                }
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum WsClientRequest {
    Submit(WsEventRequest),
    #[serde(rename_all = "camelCase")]
    Subscribe {
        #[serde(default)]
        subscribe_id: Option<String>,
        workspace_id: String,
        #[serde(default)]
        interaction_id: Option<String>,
        resume_cursor: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Unsubscribe {
        subscribe_id: String,
    },
    Ping {},
}

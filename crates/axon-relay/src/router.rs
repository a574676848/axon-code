//! `axon-relay` 无状态内存信令路由与盲转发状态机。
//!
//! 中继只维护内存中的活跃宿主节点索引与双端会话通道，**绝不持久化任何聊天记录、
//! 文件或公钥私钥**，亦无法解密端到端 Noise 密文载荷。

#[path = "router_ops.rs"]
mod ops;

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use axon_tunnel_protocol::{
    MAX_RELAY_PACKET_LEN, RelayControlMessage, UdpCandidate, constant_time_equal,
    decode_relay_data_frame,
};
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::rate_limit::RelayLimiter;

const OUTBOUND_QUEUE_CAP: usize = 128;
const MAX_SESSIONS_PER_CLIENT: usize = 8;
const MAX_ICE_CANDIDATES_PER_MSG: usize = 8;
const MAX_ICE_MESSAGES_PER_SESSION: usize = 4;

/// 中继服务端配置项。
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// HTTP / WebSocket 监听地址（默认 `0.0.0.0:8443`）。
    pub bind_addr: String,
    /// 可选 UDP 反射器监听地址（为空则不启动）。
    pub udp_reflect_bind: Option<String>,
    /// 单来源 IP 最大并发连接数。
    pub max_conns_per_ip: usize,
    /// 单宿主最大同时在线会话数。
    pub max_sessions_per_host: usize,
    /// 单会话每秒最大允许转发字节数。
    pub max_bytes_per_sec: usize,
    /// 可选接入访问口令（配置后要求 `Authorization: Bearer <token>`）。
    pub auth_token: Option<String>,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:8443".to_owned(),
            udp_reflect_bind: None,
            max_conns_per_ip: 64,
            max_sessions_per_host: 32,
            max_bytes_per_sec: 8 * 1024 * 1024,
            auth_token: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct RegisteredHost {
    pub(crate) conn_id: u64,
    pub(crate) public_key: String,
    pub(crate) reconnect_secret: String,
    pub(crate) tx: mpsc::Sender<Message>,
    pub(crate) sessions: HashSet<String>,
}

#[derive(Clone)]
pub(crate) struct RelaySession {
    pub(crate) host_node_id: String,
    pub(crate) host_conn_id: u64,
    pub(crate) client_conn_id: u64,
    pub(crate) host_tx: mpsc::Sender<Message>,
    pub(crate) client_tx: mpsc::Sender<Message>,
}

pub(crate) struct RelayState {
    pub(crate) config: RelayConfig,
    pub(crate) limiter: Arc<RelayLimiter>,
    pub(crate) next_conn_id: AtomicU64,
    pub(crate) hosts: RwLock<HashMap<String, RegisteredHost>>,
    pub(crate) sessions: RwLock<HashMap<String, RelaySession>>,
    pub(crate) shutdown_rx: watch::Receiver<bool>,
}

impl RelayState {
    pub(crate) fn new(config: RelayConfig, shutdown_rx: watch::Receiver<bool>) -> Self {
        let limiter = Arc::new(RelayLimiter::new(
            config.max_conns_per_ip,
            config.max_bytes_per_sec,
        ));
        Self {
            config,
            limiter,
            next_conn_id: AtomicU64::new(1),
            hosts: RwLock::new(HashMap::new()),
            sessions: RwLock::new(HashMap::new()),
            shutdown_rx,
        }
    }
}

pub(crate) fn router(state: Arc<RelayState>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/relay/v1/ws", get(ws_upgrade_handler))
        .with_state(state)
}

fn json_response(status: StatusCode, value: &serde_json::Value) -> Response {
    let body = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned());
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

async fn health_handler(State(state): State<Arc<RelayState>>) -> Response {
    let host_count = state
        .hosts
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    let session_count = state
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "hosts": host_count,
            "sessions": session_count,
        }),
    )
}

async fn ws_upgrade_handler(
    State(state): State<Arc<RelayState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Some(expected) = state.config.auth_token.as_deref() {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|raw| raw.strip_prefix("Bearer "))
            .map(str::trim);
        let authorized = bearer
            .is_some_and(|provided| constant_time_equal(provided.as_bytes(), expected.as_bytes()));
        if !authorized {
            return json_response(
                StatusCode::UNAUTHORIZED,
                &json!({ "error": "unauthorized" }),
            );
        }
    }
    let Some(ip_guard) = state.limiter.try_acquire_ip(peer.ip()) else {
        return json_response(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({ "error": "too_many_connections" }),
        );
    };
    ws.max_message_size(MAX_RELAY_PACKET_LEN)
        .max_frame_size(MAX_RELAY_PACKET_LEN)
        .on_upgrade(move |socket| serve_ws(state, socket, ip_guard))
}

async fn serve_ws(
    state: Arc<RelayState>,
    socket: WebSocket,
    _ip_guard: crate::rate_limit::IpConnGuard,
) {
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Message>(OUTBOUND_QUEUE_CAP);

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let mut hosted_node_id: Option<String> = None;
    let mut pending_registration: Option<ops::PendingHostRegistration> = None;
    let mut joined_sessions: HashSet<String> = HashSet::new();
    let mut ice_counts: HashMap<String, usize> = HashMap::new();
    let mut shutdown_rx = state.shutdown_rx.clone();

    loop {
        let frame = tokio::select! {
            changed = shutdown_rx.changed() => {
                let _ = changed;
                break;
            }
            next_frame = ws_rx.next() => next_frame,
        };
        let Some(Ok(frame)) = frame else {
            break;
        };
        match frame {
            Message::Text(text) => {
                let Ok(control) = serde_json::from_str::<RelayControlMessage>(&text) else {
                    send_control(
                        &tx,
                        &RelayControlMessage::RelayError {
                            code: "invalid_control".to_owned(),
                            message: "无法解析 Relay 控制信令".to_owned(),
                        },
                    )
                    .await;
                    continue;
                };
                match control {
                    RelayControlMessage::RegisterHost {
                        node_id,
                        public_key,
                        reconnect_secret,
                    } => {
                        ops::handle_register_host(
                            conn_id,
                            &tx,
                            &mut pending_registration,
                            node_id,
                            public_key,
                            reconnect_secret,
                        )
                        .await;
                    }
                    RelayControlMessage::RegisterProof { node_id, proof } => {
                        ops::handle_register_proof(
                            &state,
                            conn_id,
                            &tx,
                            &mut hosted_node_id,
                            &mut pending_registration,
                            node_id,
                            proof,
                        )
                        .await;
                    }
                    RelayControlMessage::Connect { target_node_id } => {
                        prune_closed_joined_sessions(&state, &mut joined_sessions, &mut ice_counts);
                        if joined_sessions.len() >= MAX_SESSIONS_PER_CLIENT {
                            send_control(
                                &tx,
                                &RelayControlMessage::RelayError {
                                    code: "too_many_sessions".to_owned(),
                                    message: "单连接并发隧道会话数量已达上限".to_owned(),
                                },
                            )
                            .await;
                            continue;
                        }
                        if let Some(session_id) =
                            ops::handle_connect(&state, conn_id, &tx, &target_node_id).await
                        {
                            joined_sessions.insert(session_id);
                        }
                    }
                    RelayControlMessage::IceCandidate {
                        session_id,
                        candidates,
                    } => {
                        let count = ice_counts.get(&session_id).copied().unwrap_or(0);
                        if count >= MAX_ICE_MESSAGES_PER_SESSION {
                            continue;
                        }
                        let sanitized = sanitize_ice_candidates(candidates);
                        if !sanitized.is_empty() {
                            ice_counts.insert(session_id.clone(), count + 1);
                            ops::forward_ice_candidate(&state, conn_id, &session_id, sanitized)
                                .await;
                        }
                    }
                    _ => {}
                }
            }
            Message::Binary(bytes) => {
                if bytes.len() > MAX_RELAY_PACKET_LEN {
                    continue;
                }
                let Ok((session_id, _)) = decode_relay_data_frame(&bytes) else {
                    continue;
                };
                // 先确认 conn_id 属于已授权会话再计入限流器，避免伪造 session_id 污染限流表并引发 OOM。
                let Some(peer_tx) = lookup_peer_tx(&state, conn_id, &session_id) else {
                    continue;
                };
                if !state.limiter.allow_session_bytes(&session_id, bytes.len())
                    || peer_tx.try_send(Message::Binary(bytes)).is_err()
                {
                    // 绝不静默丢弃单条 Noise 密文以免 AEAD Nonce 失步：触发限流或拥塞即明确终止该会话。
                    ops::terminate_session(
                        &state,
                        &session_id,
                        "会话流量超限或转发通道拥塞，连接已重置",
                    )
                    .await;
                    joined_sessions.remove(&session_id);
                    ice_counts.remove(&session_id);
                }
            }
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => {}
        }
    }

    ops::cleanup_connection(&state, conn_id, hosted_node_id.as_deref(), &joined_sessions).await;
    drop(tx);
    let _ = writer.await;
}

fn prune_closed_joined_sessions(
    state: &RelayState,
    joined_sessions: &mut HashSet<String>,
    ice_counts: &mut HashMap<String, usize>,
) {
    let sessions = state
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    joined_sessions.retain(|sid| sessions.contains_key(sid));
    ice_counts.retain(|sid, _| sessions.contains_key(sid));
}

fn sanitize_ice_candidates(candidates: Vec<UdpCandidate>) -> Vec<UdpCandidate> {
    candidates
        .into_iter()
        .take(MAX_ICE_CANDIDATES_PER_MSG)
        .filter(|candidate| {
            let Ok(addr) = candidate.addr.parse::<SocketAddr>() else {
                return false;
            };
            !addr.ip().is_unspecified() && !addr.ip().is_multicast()
        })
        .collect()
}

pub(super) fn lookup_peer_tx(
    state: &RelayState,
    sender_conn_id: u64,
    session_id: &str,
) -> Option<mpsc::Sender<Message>> {
    let sessions = state
        .sessions
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let session = sessions.get(session_id)?;
    if sender_conn_id == session.host_conn_id {
        Some(session.client_tx.clone())
    } else if sender_conn_id == session.client_conn_id {
        Some(session.host_tx.clone())
    } else {
        None
    }
}

pub(super) async fn send_control(tx: &mpsc::Sender<Message>, control: &RelayControlMessage) {
    if let Ok(text) = serde_json::to_string(control) {
        let _ = tx.send(Message::Text(text.into())).await;
    }
}

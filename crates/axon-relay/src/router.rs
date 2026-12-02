//! `axon-relay` 无状态内存信令路由与盲转发状态机。
//!
//! 中继只维护内存中的活跃宿主节点索引与双端会话通道，**绝不持久化任何聊天记录、
//! 文件或公钥私钥**，亦无法解密端到端 Noise 密文载荷。

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use axon_tunnel_protocol::{
    MAX_RELAY_PACKET_LEN, RelayControlMessage, decode_public_key_b64, decode_relay_data_frame,
    node_id_of_public_key,
};
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::rate_limit::RelayLimiter;

const OUTBOUND_QUEUE_CAP: usize = 128;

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
struct RegisteredHost {
    conn_id: u64,
    public_key: String,
    reconnect_secret: String,
    tx: mpsc::Sender<Message>,
    sessions: HashSet<String>,
}

#[derive(Clone)]
struct RelaySession {
    host_node_id: String,
    host_conn_id: u64,
    client_conn_id: u64,
    host_tx: mpsc::Sender<Message>,
    client_tx: mpsc::Sender<Message>,
}

pub(crate) struct RelayState {
    config: RelayConfig,
    limiter: Arc<RelayLimiter>,
    next_conn_id: AtomicU64,
    hosts: RwLock<HashMap<String, RegisteredHost>>,
    sessions: RwLock<HashMap<String, RelaySession>>,
}

impl RelayState {
    pub(crate) fn new(config: RelayConfig) -> Self {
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
        if bearer != Some(expected) {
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
    let mut joined_sessions: HashSet<String> = HashSet::new();

    while let Some(Ok(frame)) = ws_rx.next().await {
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
                        handle_register_host(
                            &state,
                            conn_id,
                            &tx,
                            &mut hosted_node_id,
                            node_id,
                            public_key,
                            reconnect_secret,
                        )
                        .await;
                    }
                    RelayControlMessage::Connect { target_node_id } => {
                        if let Some(session_id) =
                            handle_connect(&state, conn_id, &tx, &target_node_id).await
                        {
                            joined_sessions.insert(session_id);
                        }
                    }
                    RelayControlMessage::IceCandidate {
                        session_id,
                        candidates,
                    } => {
                        forward_ice_candidate(&state, conn_id, &session_id, candidates).await;
                    }
                    _ => {}
                }
            }
            Message::Binary(bytes) => {
                if bytes.len() > MAX_RELAY_PACKET_LEN {
                    continue;
                }
                if let Ok((session_id, _)) = decode_relay_data_frame(&bytes)
                    && state.limiter.allow_session_bytes(&session_id, bytes.len())
                {
                    let target = lookup_peer_tx(&state, conn_id, &session_id);
                    if let Some(peer_tx) = target {
                        let _ = peer_tx.try_send(Message::Binary(bytes));
                    }
                }
            }
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) => {}
        }
    }

    cleanup_connection(&state, conn_id, hosted_node_id.as_deref(), &joined_sessions).await;
    drop(tx);
    let _ = writer.await;
}

async fn handle_register_host(
    state: &RelayState,
    conn_id: u64,
    tx: &mpsc::Sender<Message>,
    hosted_node_id: &mut Option<String>,
    node_id: String,
    public_key: String,
    reconnect_secret: Option<String>,
) {
    let Ok(pub_bytes) = decode_public_key_b64(&public_key) else {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "invalid_public_key".to_owned(),
                message: "注册宿主提供的 X25519 公钥非法".to_owned(),
            },
        )
        .await;
        return;
    };
    let derived_node_id = node_id_of_public_key(&pub_bytes);
    if derived_node_id != node_id.trim() {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "node_id_mismatch".to_owned(),
                message: "节点 ID 与公钥摘要不一致".to_owned(),
            },
        )
        .await;
        return;
    }

    let new_secret = Uuid::new_v4().simple().to_string();
    if try_register_host_slot(
        state,
        conn_id,
        tx,
        &derived_node_id,
        public_key,
        &new_secret,
        reconnect_secret.as_deref(),
    )
    .is_err()
    {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "node_occupied".to_owned(),
                message: "该节点 ID 当前已有活跃宿主机连接".to_owned(),
            },
        )
        .await;
        return;
    }

    *hosted_node_id = Some(derived_node_id.clone());
    send_control(
        tx,
        &RelayControlMessage::HostRegistered {
            node_id: derived_node_id,
            reconnect_secret: new_secret,
        },
    )
    .await;
}

fn try_register_host_slot(
    state: &RelayState,
    conn_id: u64,
    tx: &mpsc::Sender<Message>,
    derived_node_id: &str,
    public_key: String,
    new_secret: &str,
    reconnect_secret: Option<&str>,
) -> Result<(), ()> {
    let mut hosts = state
        .hosts
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = hosts.get(derived_node_id)
        && !existing.tx.is_closed()
        && reconnect_secret != Some(existing.reconnect_secret.as_str())
    {
        return Err(());
    }
    hosts.insert(
        derived_node_id.to_owned(),
        RegisteredHost {
            conn_id,
            public_key,
            reconnect_secret: new_secret.to_owned(),
            tx: tx.clone(),
            sessions: HashSet::new(),
        },
    );
    Ok(())
}

async fn handle_connect(
    state: &RelayState,
    client_conn_id: u64,
    client_tx: &mpsc::Sender<Message>,
    target_node_id: &str,
) -> Option<String> {
    let session_id = Uuid::new_v4().simple().to_string();
    let (host_public_key, host_tx) = match try_allocate_session(
        state,
        client_conn_id,
        client_tx,
        target_node_id,
        &session_id,
    ) {
        Ok(info) => info,
        Err((code, message)) => {
            send_control(
                client_tx,
                &RelayControlMessage::RelayError {
                    code: code.to_owned(),
                    message: message.to_owned(),
                },
            )
            .await;
            return None;
        }
    };

    send_control(
        &host_tx,
        &RelayControlMessage::IncomingClient {
            session_id: session_id.clone(),
        },
    )
    .await;
    send_control(
        client_tx,
        &RelayControlMessage::Connected {
            session_id: session_id.clone(),
            host_public_key,
        },
    )
    .await;
    Some(session_id)
}

fn try_allocate_session(
    state: &RelayState,
    client_conn_id: u64,
    client_tx: &mpsc::Sender<Message>,
    target_node_id: &str,
    session_id: &str,
) -> Result<(String, mpsc::Sender<Message>), (&'static str, &'static str)> {
    let target = target_node_id.trim();
    let host_info = {
        let mut hosts = state
            .hosts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(host) = hosts.get_mut(target) else {
            return Err((
                "host_offline",
                "目标 Axon 主机当前未在线（Relay 未发现活跃隧道）",
            ));
        };
        if host.sessions.len() >= state.config.max_sessions_per_host {
            return Err(("host_busy", "目标主机当前并发隧道会话已达上限"));
        }
        host.sessions.insert(session_id.to_owned());
        (host.conn_id, host.public_key.clone(), host.tx.clone())
    };

    let mut sessions = state
        .sessions
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sessions.insert(
        session_id.to_owned(),
        RelaySession {
            host_node_id: target.to_owned(),
            host_conn_id: host_info.0,
            client_conn_id,
            host_tx: host_info.2.clone(),
            client_tx: client_tx.clone(),
        },
    );
    Ok((host_info.1, host_info.2))
}

async fn forward_ice_candidate(
    state: &RelayState,
    sender_conn_id: u64,
    session_id: &str,
    candidates: Vec<axon_tunnel_protocol::UdpCandidate>,
) {
    let target = lookup_peer_tx(state, sender_conn_id, session_id);
    if let Some(peer_tx) = target {
        send_control(
            &peer_tx,
            &RelayControlMessage::IceCandidate {
                session_id: session_id.to_owned(),
                candidates,
            },
        )
        .await;
    }
}

fn lookup_peer_tx(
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

async fn cleanup_connection(
    state: &RelayState,
    conn_id: u64,
    hosted_node_id: Option<&str>,
    joined_sessions: &HashSet<String>,
) {
    if let Some(node_id) = hosted_node_id {
        let orphan_sessions = {
            let mut hosts = state
                .hosts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if hosts.get(node_id).is_some_and(|h| h.conn_id == conn_id) {
                hosts
                    .remove(node_id)
                    .map(|h| h.sessions.into_iter().collect::<Vec<_>>())
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        };
        let mut removed = Vec::new();
        {
            let mut sessions = state
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for sid in orphan_sessions {
                if let Some(entry) = sessions.remove(&sid) {
                    removed.push((sid, entry.client_tx));
                }
            }
        }
        for (sid, client_tx) in removed {
            state.limiter.remove_session(&sid);
            send_control(
                &client_tx,
                &RelayControlMessage::PeerDisconnect {
                    session_id: sid,
                    reason: "宿主机与中继断开连接".to_owned(),
                },
            )
            .await;
        }
    }

    if !joined_sessions.is_empty() {
        let mut notify_hosts = Vec::new();
        {
            let mut sessions = state
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for sid in joined_sessions {
                if let Some(entry) = sessions.get(sid)
                    && entry.client_conn_id == conn_id
                    && let Some(removed) = sessions.remove(sid)
                {
                    notify_hosts.push((sid.clone(), removed.host_node_id, removed.host_tx));
                }
            }
        }
        if !notify_hosts.is_empty() {
            let mut hosts = state
                .hosts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (sid, node_id, _) in &notify_hosts {
                if let Some(host) = hosts.get_mut(node_id) {
                    host.sessions.remove(sid);
                }
            }
        }
        for (sid, _, host_tx) in notify_hosts {
            state.limiter.remove_session(&sid);
            send_control(
                &host_tx,
                &RelayControlMessage::PeerDisconnect {
                    session_id: sid,
                    reason: "客户端已断开".to_owned(),
                },
            )
            .await;
        }
    }
}

async fn send_control(tx: &mpsc::Sender<Message>, control: &RelayControlMessage) {
    if let Ok(text) = serde_json::to_string(control) {
        let _ = tx.send(Message::Text(text.into())).await;
    }
}

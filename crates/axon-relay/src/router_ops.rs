use std::collections::HashSet;

use axon_tunnel_protocol::{
    RelayControlMessage, StaticKeypair, UdpCandidate, compute_register_host_proof,
    constant_time_equal, decode_public_key_b64, node_id_of_public_key,
};
use axum::extract::ws::Message;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{RegisteredHost, RelaySession, RelayState, lookup_peer_tx, send_control};

pub(super) struct PendingHostRegistration {
    pub derived_node_id: String,
    pub public_key: String,
    pub pub_bytes: [u8; 32],
    pub reconnect_secret: Option<String>,
    pub relay_ephemeral: StaticKeypair,
    pub nonce: String,
}

pub(super) async fn handle_register_host(
    conn_id: u64,
    tx: &mpsc::Sender<Message>,
    pending: &mut Option<PendingHostRegistration>,
    node_id: String,
    public_key: String,
    reconnect_secret: Option<String>,
) {
    let _ = conn_id;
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

    let Ok(relay_ephemeral) = StaticKeypair::generate() else {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "internal_error".to_owned(),
                message: "中继生成注册挑战失败".to_owned(),
            },
        )
        .await;
        return;
    };
    let nonce = Uuid::new_v4().simple().to_string();
    let relay_public_key = relay_ephemeral.public_key_b64();
    *pending = Some(PendingHostRegistration {
        derived_node_id: derived_node_id.clone(),
        public_key,
        pub_bytes,
        reconnect_secret,
        relay_ephemeral,
        nonce: nonce.clone(),
    });
    send_control(
        tx,
        &RelayControlMessage::RegisterChallenge {
            node_id: derived_node_id,
            relay_public_key,
            nonce,
        },
    )
    .await;
}

pub(super) async fn handle_register_proof(
    state: &RelayState,
    conn_id: u64,
    tx: &mpsc::Sender<Message>,
    hosted_node_id: &mut Option<String>,
    pending: &mut Option<PendingHostRegistration>,
    node_id: String,
    proof: String,
) {
    let Some(challenge) = pending.take() else {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "proof_invalid".to_owned(),
                message: "缺少待验证的宿主机注册挑战".to_owned(),
            },
        )
        .await;
        return;
    };
    if challenge.derived_node_id != node_id.trim() {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "proof_invalid".to_owned(),
                message: "节点 ID 与挑战记录不匹配".to_owned(),
            },
        )
        .await;
        return;
    }

    let Ok(expected) = compute_register_host_proof(
        challenge.relay_ephemeral.private_bytes(),
        &challenge.pub_bytes,
        &challenge.derived_node_id,
        &challenge.nonce,
    ) else {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "proof_invalid".to_owned(),
                message: "宿主机身份挑战计算失败".to_owned(),
            },
        )
        .await;
        return;
    };
    if !constant_time_equal(proof.trim().as_bytes(), expected.as_bytes()) {
        send_control(
            tx,
            &RelayControlMessage::RelayError {
                code: "proof_invalid".to_owned(),
                message: "宿主机私钥持有证明校验失败".to_owned(),
            },
        )
        .await;
        return;
    }

    if let Some(prev_node_id) = hosted_node_id.as_deref()
        && prev_node_id != challenge.derived_node_id
    {
        cleanup_hosted_node(state, conn_id, prev_node_id, "宿主机切换注册节点").await;
        *hosted_node_id = None;
    }

    let new_secret = Uuid::new_v4().simple().to_string();
    let orphan_sessions = match try_register_host_slot(
        state,
        conn_id,
        tx,
        &challenge.derived_node_id,
        challenge.public_key,
        &new_secret,
        challenge.reconnect_secret.as_deref(),
    ) {
        Ok(orphans) => orphans,
        Err(()) => {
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
    };

    if !orphan_sessions.is_empty() {
        close_orphan_sessions(state, orphan_sessions, "宿主机已使用重连秘钥接管连接").await;
    }

    *hosted_node_id = Some(challenge.derived_node_id.clone());
    send_control(
        tx,
        &RelayControlMessage::HostRegistered {
            node_id: challenge.derived_node_id,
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
) -> Result<Vec<String>, ()> {
    let mut hosts = state
        .hosts
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = hosts.get(derived_node_id)
        && !existing.tx.is_closed()
    {
        let secret_matches = reconnect_secret.map(str::trim).is_some_and(|candidate| {
            constant_time_equal(candidate.as_bytes(), existing.reconnect_secret.as_bytes())
        });
        if !secret_matches {
            return Err(());
        }
    }
    let issued = new_secret.to_owned();
    let old_sessions = hosts
        .insert(
            derived_node_id.to_owned(),
            RegisteredHost {
                conn_id,
                public_key,
                reconnect_secret: issued,
                tx: tx.clone(),
                sessions: HashSet::new(),
            },
        )
        .map(|old| old.sessions.into_iter().collect::<Vec<_>>())
        .unwrap_or_default();
    Ok(old_sessions)
}

async fn close_orphan_sessions(state: &RelayState, orphan_sessions: Vec<String>, reason: &str) {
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
                reason: reason.to_owned(),
            },
        )
        .await;
    }
}

pub(super) async fn terminate_session(state: &RelayState, session_id: &str, reason: &str) {
    let removed = {
        let mut sessions = state
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.remove(session_id)
    };
    let Some(entry) = removed else {
        return;
    };
    {
        let mut hosts = state
            .hosts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(host) = hosts.get_mut(&entry.host_node_id) {
            host.sessions.remove(session_id);
        }
    }
    state.limiter.remove_session(session_id);
    let notice = RelayControlMessage::PeerDisconnect {
        session_id: session_id.to_owned(),
        reason: reason.to_owned(),
    };
    send_control(&entry.host_tx, &notice).await;
    send_control(&entry.client_tx, &notice).await;
}

pub(super) async fn handle_connect(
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

pub(super) async fn forward_ice_candidate(
    state: &RelayState,
    sender_conn_id: u64,
    session_id: &str,
    candidates: Vec<UdpCandidate>,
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

async fn cleanup_hosted_node(state: &RelayState, conn_id: u64, node_id: &str, reason: &str) {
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
    close_orphan_sessions(state, orphan_sessions, reason).await;
}

pub(super) async fn cleanup_connection(
    state: &RelayState,
    conn_id: u64,
    hosted_node_id: Option<&str>,
    joined_sessions: &HashSet<String>,
) {
    if let Some(node_id) = hosted_node_id {
        cleanup_hosted_node(state, conn_id, node_id, "宿主机与中继断开连接").await;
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

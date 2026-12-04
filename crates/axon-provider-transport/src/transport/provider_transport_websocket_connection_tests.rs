//! Provider WebSocket 连接寿命与会话缓存淘汰用例。

use super::*;

#[test]
fn websocket_connection_reconnects_before_upstream_connection_limit() {
    let now = Instant::now();
    let state = WebSocketSessionState {
        socket: None,
        chain: None,
        connected_at: Some(
            now.checked_sub(Duration::from_millis(
                PROVIDER_WEBSOCKET_CONNECTION_MAX_AGE_MS,
            ))
            .unwrap_or(now),
        ),
    };

    assert!(websocket_connection_expired(&state, now));
}

#[test]
fn websocket_session_cache_evicts_oldest_inactive_session_at_capacity() {
    let now = Instant::now();
    let oldest_key = WebSocketSessionKey {
        logical_session: Some("oldest".to_owned()),
        url: "wss://provider.example/v1/responses".to_owned(),
        headers: Vec::new(),
    };
    let recent = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
    let oldest = now.checked_sub(Duration::from_secs(2)).unwrap_or(now);
    let mut sessions = HashMap::new();
    sessions.insert(oldest_key.clone(), cached_session(oldest));
    for index in 1..PROVIDER_WEBSOCKET_MAX_CACHED_SESSIONS {
        sessions.insert(
            WebSocketSessionKey {
                logical_session: Some(format!("session-{index}")),
                url: "wss://provider.example/v1/responses".to_owned(),
                headers: Vec::new(),
            },
            cached_session(recent),
        );
    }

    prune_websocket_sessions(&mut sessions, now);

    assert_eq!(sessions.len(), PROVIDER_WEBSOCKET_MAX_CACHED_SESSIONS - 1);
    assert!(!sessions.contains_key(&oldest_key));
}

fn cached_session(last_used_at: Instant) -> Arc<WebSocketSession> {
    Arc::new(WebSocketSession {
        state: Mutex::new(WebSocketSessionState::default()),
        last_used_at: StdMutex::new(last_used_at),
    })
}

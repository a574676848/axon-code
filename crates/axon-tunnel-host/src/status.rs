//! Daemon 侧穿透宿主机运行态快照与线程安全句柄。

use std::sync::{Arc, RwLock};

use axon_tunnel_protocol::StaticKeypair;
use serde::{Deserialize, Serialize};

/// 宿主机穿透连接阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TunnelConnectionState {
    /// 配置未启用穿透或缺少可用中继地址。
    Disabled,
    /// 正在连接中继节点或重试退避中。
    Connecting,
    /// 已在中继节点上线就绪，等待或服务移动端接入。
    Connected,
    /// 曾建连但当前发生错误正在降级恢复。
    Degraded,
}

/// 面向 `/api/v1/tunnel/status`、CLI 与桌面端设置卡的只读运行态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelHostStatusSnapshot {
    /// 是否开启 `remote.tunnel.enabled`。
    pub enabled: bool,
    /// 当前运行态阶段。
    pub state: TunnelConnectionState,
    /// 本机节点 ID。
    pub node_id: Option<String>,
    /// 本机静态 X25519 公钥（标准 Base64）。
    pub public_key: Option<String>,
    /// 本机静态公钥完整指纹（`sha256:...`）。
    pub fingerprint: Option<String>,
    /// 短指纹（前 16 位十六进制），便于界面对比核对。
    pub short_fingerprint: Option<String>,
    /// 已配置的中继 WebSocket 地址列表。
    pub relay_urls: Vec<String>,
    /// 当前活跃连接的 Relay 地址。
    pub active_relay_url: Option<String>,
    /// 是否启用了并行 P2P UDP 打洞。
    pub p2p_enabled: bool,
    /// 当前在线的加密客户端隧道会话数。
    pub active_sessions: usize,
    /// 当前已升级为 UDP P2P 直连的会话数。
    pub p2p_sessions: usize,
    /// 最近一次连接或配置错误说明（正常时为 `None`）。
    pub last_error: Option<String>,
}

impl Default for TunnelHostStatusSnapshot {
    fn default() -> Self {
        Self {
            enabled: false,
            state: TunnelConnectionState::Disabled,
            node_id: None,
            public_key: None,
            fingerprint: None,
            short_fingerprint: None,
            relay_urls: Vec::new(),
            active_relay_url: None,
            p2p_enabled: true,
            active_sessions: 0,
            p2p_sessions: 0,
            last_error: None,
        }
    }
}

/// 进程内共享的隧道宿主机状态句柄。
#[derive(Debug, Clone, Default)]
pub struct TunnelHostStatusHandle {
    inner: Arc<RwLock<TunnelHostStatusSnapshot>>,
}

impl TunnelHostStatusHandle {
    /// 创建初始状态句柄。
    #[must_use]
    pub fn new(initial: TunnelHostStatusSnapshot) -> Self {
        Self {
            inner: Arc::new(RwLock::new(initial)),
        }
    }

    /// 写入身份信息。
    pub fn set_identity(&self, keypair: &StaticKeypair) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.node_id = Some(keypair.node_id());
        guard.public_key = Some(keypair.public_key_b64());
        guard.fingerprint = Some(keypair.fingerprint());
        guard.short_fingerprint = Some(keypair.short_fingerprint());
    }

    /// 更新开关与中继配置；禁用或清空列表时立即回归 `Disabled` 并清零会话读数。
    pub fn set_config(&self, enabled: bool, relay_urls: Vec<String>) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.enabled = enabled;
        guard.relay_urls = relay_urls.clone();
        if !enabled || relay_urls.is_empty() {
            guard.state = TunnelConnectionState::Disabled;
            guard.active_relay_url = None;
            guard.last_error = None;
            guard.active_sessions = 0;
            guard.p2p_sessions = 0;
        } else if matches!(guard.state, TunnelConnectionState::Disabled) {
            guard.state = TunnelConnectionState::Connecting;
            guard.last_error = None;
        }
    }

    /// 更新连接阶段与错误说明。
    pub fn set_connection(
        &self,
        state: TunnelConnectionState,
        active_relay_url: Option<String>,
        last_error: Option<String>,
    ) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.state = state;
        guard.active_relay_url = active_relay_url;
        guard.last_error = last_error;
    }

    /// 调整活跃会话计数。
    pub fn adjust_sessions(&self, delta: isize) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if delta >= 0 {
            guard.active_sessions = guard.active_sessions.saturating_add(delta.cast_unsigned());
        } else {
            guard.active_sessions = guard.active_sessions.saturating_sub(delta.unsigned_abs());
        }
    }

    /// 调整已升级为 P2P 的会话计数。
    pub fn adjust_p2p_sessions(&self, delta: isize) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if delta >= 0 {
            guard.p2p_sessions = guard.p2p_sessions.saturating_add(delta.cast_unsigned());
        } else {
            guard.p2p_sessions = guard.p2p_sessions.saturating_sub(delta.unsigned_abs());
        }
    }

    /// 导出当前只读快照。
    #[must_use]
    pub fn snapshot(&self) -> TunnelHostStatusSnapshot {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

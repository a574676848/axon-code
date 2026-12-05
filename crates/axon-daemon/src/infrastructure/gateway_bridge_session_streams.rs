//! 会话级订阅（轮次头与通知）的生产装配。
//!
//! 从 `gateway_bridge.rs` 拆出，守住单文件 700 行硬限；校验与建流口径与正文订阅一致：
//! 先按 workspace 校验会话可读，再交给各自的流实现。

use super::super::gateway_kernel::{
    GatewayEventStream, GatewayKernelError, GatewaySessionNotificationsRequest,
    GatewaySessionTurnsRequest,
};
use super::super::gateway_session_notifications_stream::SessionNotificationsStream;
use super::super::gateway_session_turns_stream::SessionTurnsStream;
use super::{DaemonGatewayBridge, non_empty};
use axon_domain::DaemonSessionId;
use axon_session::{NotificationStore, RuntimeStore};
use axon_session_runtime::RuntimeClock;

/// 轮次头订阅：只校验会话可读，不建立任何事件流回放。
pub(super) fn subscribe_session_turns<S, C>(
    bridge: &DaemonGatewayBridge<S, C>,
    request: GatewaySessionTurnsRequest,
) -> Result<Box<dyn GatewayEventStream>, GatewayKernelError>
where
    S: RuntimeStore + Clone + 'static,
    C: RuntimeClock + Clone + 'static,
{
    let workspace_id = non_empty(request.workspace_id, "workspace_id")?;
    let session_id = DaemonSessionId::new(request.session_id)
        .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
    let admission = bridge.admission_of(&session_id, bridge.dependencies.clock.now_ms())?;
    bridge.authorize_session(&workspace_id, &admission)?;
    let stream = SessionTurnsStream::new(bridge.dependencies.store.clone(), session_id)?;
    Ok(Box::new(stream))
}

/// 会话通知订阅：只校验会话可读；流本身按节拍差分读通知行，不走 durable 回放。
pub(super) fn subscribe_session_notifications<S, C>(
    bridge: &DaemonGatewayBridge<S, C>,
    request: GatewaySessionNotificationsRequest,
) -> Result<Box<dyn GatewayEventStream>, GatewayKernelError>
where
    S: RuntimeStore + NotificationStore + Clone + 'static,
    C: RuntimeClock + Clone + 'static,
{
    let workspace_id = non_empty(request.workspace_id, "workspace_id")?;
    let session_id = DaemonSessionId::new(request.session_id)
        .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
    let admission = bridge.admission_of(&session_id, bridge.dependencies.clock.now_ms())?;
    bridge.authorize_session(&workspace_id, &admission)?;
    let stream = SessionNotificationsStream::new(bridge.dependencies.store.clone(), session_id)?;
    Ok(Box::new(stream))
}

//! 会话级订阅请求（轮次头与通知）。
//!
//! 从 `gateway_kernel.rs` 拆出，守住单文件 700 行硬限；字段语义与正文订阅请求一致：
//! Workspace 由调用方解析，Kernel 只做传输无关的校验。

/// 轮次头订阅请求：只跟一条会话的轮次清单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewaySessionTurnsRequest {
    /// 会话所属 Workspace。
    pub workspace_id: String,
    /// 目标会话。
    pub session_id: String,
}

/// 会话通知订阅请求：只跟一条会话的通知集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewaySessionNotificationsRequest {
    /// 会话所属 Workspace。
    pub workspace_id: String,
    /// 目标会话。
    pub session_id: String,
}

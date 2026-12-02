//! `axon-push-relay` 请求/响应模型与配置结构。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 推送中继配置。
#[derive(Debug, Clone)]
pub struct PushRelayConfig {
    /// HTTP 监听地址，例如 `0.0.0.0:8444` 或 `127.0.0.1:0`。
    pub bind_addr: String,
    /// 必填客户端调用鉴权 Bearer 令牌；仅当 `allow_unauthenticated = true` 时允许为空。
    pub auth_token: Option<String>,
    /// 显式允许在无鉴权模式下启动（仅限本地测试或隔离内网；默认 `false`）。
    pub allow_unauthenticated: bool,
    /// 单源 IP 每分钟最大推送请求数。
    pub max_requests_per_minute: usize,
    /// APNs 上游基础地址（默认 `https://api.push.apple.com`）。
    pub apns_endpoint: String,
    /// APNs 主题（通常为 iOS App Bundle ID）。
    pub apns_topic: String,
    /// APNs 上游 Bearer 令牌（Provider Authentication Token）。
    pub apns_bearer_token: Option<String>,
    /// FCM HTTP v1 上游基础地址（默认 `https://fcm.googleapis.com`）。
    pub fcm_endpoint: String,
    /// Firebase 项目 ID。
    pub fcm_project_id: String,
    /// FCM OAuth2 Bearer 访问令牌。
    pub fcm_bearer_token: Option<String>,
}

impl Default for PushRelayConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:8444".to_owned(),
            auth_token: None,
            allow_unauthenticated: false,
            max_requests_per_minute: 120,
            apns_endpoint: "https://api.push.apple.com".to_owned(),
            apns_topic: "com.axoncraft.mobile".to_owned(),
            apns_bearer_token: None,
            fcm_endpoint: "https://fcm.googleapis.com".to_owned(),
            fcm_project_id: String::new(),
            fcm_bearer_token: None,
        }
    }
}

/// 来自 `axon-daemon` 的推送中继发送请求。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RelayPushRequest {
    /// 用于去重与折叠的唯一通知 ID。
    pub notice_id: String,
    /// 目标上游平台：`apns` 或 `fcm`。
    pub provider: String,
    /// 设备推送令牌。
    pub token: String,
    /// 通知标题。
    pub title: String,
    /// 通知正文。
    pub body: String,
    /// 客户端直达链接，例如 `axon://session/<id>`。
    #[serde(default)]
    pub deep_link: String,
    /// 文案隐私模式：`redacted` 或 `summary`。
    #[serde(default)]
    pub privacy_mode: String,
    /// 事件元数据，仅透传关键标识与状态。
    #[serde(default)]
    pub event: Option<RelayPushEventMeta>,
}

/// 推送事件精简元数据。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RelayPushEventMeta {
    /// 事件类型，例如 `turn_completed`、`question_pending`。
    #[serde(default)]
    pub kind: String,
    /// 会话标识。
    #[serde(default)]
    pub session_id: String,
    /// 回合标识。
    #[serde(default)]
    pub turn_id: String,
    /// 交互标识。
    #[serde(default)]
    pub interaction_id: String,
}

/// `GET /health` 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayHealthResponse {
    /// 服务是否健康。
    pub ok: bool,
    /// 服务名。
    pub service: &'static str,
    /// APNs 凭据与主题是否就绪。
    pub apns_configured: bool,
    /// FCM 项目与凭据是否就绪。
    pub fcm_configured: bool,
}

/// `POST /push/v1/send` 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelaySendResponse {
    /// 是否投递成功。
    pub ok: bool,
    /// 目标平台。
    pub provider: String,
    /// 通知唯一 ID。
    pub notice_id: String,
    /// 上游返回的 HTTP 状态码。
    pub upstream_status: u16,
    /// 可选附加字段（仅错误态使用）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// 错误或状态说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// APNs 推送负载辅助结构，供测试与发送共用。
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ApnsPayload<'a> {
    pub(crate) aps: ApnsAps<'a>,
    pub(crate) axon: Value,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ApnsAps<'a> {
    pub(crate) alert: ApnsAlert<'a>,
    pub(crate) sound: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ApnsAlert<'a> {
    pub(crate) title: &'a str,
    pub(crate) body: &'a str,
}

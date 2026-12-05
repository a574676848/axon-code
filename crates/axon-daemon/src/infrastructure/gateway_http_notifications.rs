//! `/gateway/v1/notifications` 通知 HTTP 入口。
//!
//! 本模块只负责协议校验、稳定错误码、限流与后端接口；通知的 durable 写入、
//! 聚合与 wire 发布由应用层实现。这样传输层不直接依赖会话存储，写集边界仍然
//! 保持在 `infrastructure` 之内。

use std::collections::HashMap;
use std::sync::Mutex;

use axon_protocol::wire::{
    WIRE_NOTIFICATION_KIND_NOTIFICATION, WireNotificationEvent, WireNotificationLink,
    WireNotificationProgress, wire_notification_icon_is_valid, wire_notification_status_is_valid,
};
use serde::{Deserialize, Serialize};

/// 通知提交入口。
pub const NOTIFICATIONS_PATH: &str = "/gateway/v1/notifications";
/// 单条通知入口（查询/撤回）。
pub const NOTIFICATIONS_ITEM_PATH: &str = "/gateway/v1/notifications/{notification_id}";

/// 默认通知状态。
pub const DEFAULT_NOTIFICATION_STATUS: &str = "info";
/// 默认通知图标。
pub const DEFAULT_NOTIFICATION_ICON: &str = "info";
/// 标题长度上限，与契约一致。
pub const MAX_NOTIFICATION_TITLE_CHARS: usize = 200;
/// 摘要长度上限，复用 Interaction 内容上限。
pub const MAX_NOTIFICATION_SUMMARY_CHARS: usize = 100_000;
/// 通知标识长度上限。
pub const MAX_NOTIFICATION_ID_CHARS: usize = 128;
/// 聚合键长度上限。
pub const MAX_NOTIFICATION_CORRELATION_KEY_CHARS: usize = 256;
/// 单条通知最多携带的链接数。
pub const MAX_NOTIFICATION_LINKS: usize = 16;
/// 单条链接文案上限。
pub const MAX_NOTIFICATION_LINK_LABEL_CHARS: usize = 200;
/// 单条链接地址上限。
pub const MAX_NOTIFICATION_LINK_HREF_CHARS: usize = 2048;
/// 通知来源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationSource {
    /// 来源渠道，例如 `cli-delegation`。
    pub channel: String,
    /// 来源工具，例如 `codex`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// 来源任务标识。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// 已通过传输层校验的通知提交。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationSubmission {
    /// 目标会话。
    pub session_id: String,
    /// 目标 Workspace；调用方未知时为空串，由应用层按会话归属补齐。
    pub workspace_id: String,
    /// 来源。
    pub source: NotificationSource,
    /// 通知事件载荷。
    pub event: WireNotificationEvent,
    /// 过期时间，Unix 毫秒；`None` 表示不设置传输层过期时间。
    pub expires_at_ms: Option<u64>,
}

/// 通知列表项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationListItem {
    /// 目标会话。
    pub session_id: String,
    /// 所属 Workspace。
    pub workspace_id: String,
    /// 来源。
    pub source: NotificationSource,
    /// 过期时间，Unix 毫秒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// 通知事件字段平铺到列表项顶层。
    #[serde(flatten)]
    pub event: WireNotificationEvent,
}

/// 通知后端错误。HTTP 层只翻译稳定错误码，不猜测内部失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationBackendError {
    /// 目标会话不存在。
    SessionMissing,
    /// 会话与 Workspace 归属不匹配。
    WorkspaceMismatch,
    /// 事件已过期。
    EventExpired,
    /// 触发限流。
    RateLimited,
    /// 请求内容不合规。
    InvalidEvent(String),
    /// 后端暂不可用。
    Unavailable(String),
}

/// 通知应用后端。
///
/// 实现方负责 durable 落库、聚合与 wire 发布；本接口是同步的，调用方会在网关
/// 阻塞池中执行，因此实现方可以安全使用同步存储。
pub trait GatewayNotificationBackend: Send + Sync {
    /// 提交一条通知。
    fn submit_notification(
        &self,
        submission: NotificationSubmission,
    ) -> Result<(), NotificationBackendError>;

    /// 按会话列出最近通知。
    fn list_notifications(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<Vec<NotificationListItem>, NotificationBackendError>;

    /// 撤回一条通知。
    fn dismiss_notification(
        &self,
        session_id: &str,
        notification_id: &str,
    ) -> Result<(), NotificationBackendError>;
}

/// HTTP 请求体。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotificationSubmitBody {
    notification_id: String,
    session_id: String,
    #[serde(default)]
    workspace_id: Option<String>,
    source: NotificationSource,
    title: String,
    summary: String,
    #[serde(default = "default_status")]
    status: String,
    #[serde(default = "default_icon")]
    icon: String,
    #[serde(default)]
    wake: bool,
    observed_at_ms: u64,
    #[serde(default)]
    expires_at_ms: Option<u64>,
    #[serde(default)]
    correlation_key: Option<String>,
    #[serde(default)]
    progress: Option<NotificationProgressBody>,
    #[serde(default)]
    links: Vec<NotificationLinkBody>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NotificationProgressBody {
    current: u64,
    #[serde(default)]
    total: Option<u64>,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NotificationLinkBody {
    label: String,
    href: String,
}

fn default_status() -> String {
    DEFAULT_NOTIFICATION_STATUS.to_owned()
}

fn default_icon() -> String {
    DEFAULT_NOTIFICATION_ICON.to_owned()
}

/// 解析并校验 HTTP 请求体。
///
/// `invalid_json` 只表示 JSON 语法或字段形状错误；所有语义问题统一归入
/// `invalid_event`，调用方不需要在两层错误之间做猜测。
pub fn parse_submission(body: &[u8], now_ms: u64) -> Result<NotificationSubmission, &'static str> {
    let parsed: NotificationSubmitBody =
        serde_json::from_slice(body).map_err(|_| "invalid_json")?;
    let notification_id = required_trimmed(&parsed.notification_id, MAX_NOTIFICATION_ID_CHARS)?;
    let session_id = required_trimmed(&parsed.session_id, MAX_NOTIFICATION_ID_CHARS)?;
    let workspace_id = parsed
        .workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| required_trimmed(value, MAX_NOTIFICATION_ID_CHARS))
        .transpose()?
        .unwrap_or_default();
    let title = required_multiline(&parsed.title, MAX_NOTIFICATION_TITLE_CHARS)?;
    let summary = required_multiline(&parsed.summary, MAX_NOTIFICATION_SUMMARY_CHARS)?;
    let status = parsed.status.trim();
    if !wire_notification_status_is_valid(status) {
        return Err("invalid_event");
    }
    let icon = parsed.icon.trim();
    if !wire_notification_icon_is_valid(icon) {
        return Err("invalid_event");
    }
    if parsed.observed_at_ms == 0 {
        return Err("invalid_event");
    }
    let at_ms = i64::try_from(parsed.observed_at_ms).map_err(|_| "invalid_event")?;
    let correlation_key = parsed
        .correlation_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| required_trimmed(value, MAX_NOTIFICATION_CORRELATION_KEY_CHARS))
        .transpose()?;
    let progress = parsed
        .progress
        .map(|progress| {
            if progress.total.is_some_and(|total| total < progress.current) {
                return Err("invalid_event");
            }
            let label = progress
                .label
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| required_trimmed(value, MAX_NOTIFICATION_TITLE_CHARS))
                .transpose()?;
            Ok(WireNotificationProgress {
                current: progress.current,
                total: progress.total,
                label,
            })
        })
        .transpose()?;
    if parsed.links.len() > MAX_NOTIFICATION_LINKS {
        return Err("invalid_event");
    }
    let links = parsed
        .links
        .into_iter()
        .map(|link| {
            let label = required_trimmed(&link.label, MAX_NOTIFICATION_LINK_LABEL_CHARS)?;
            let href = required_trimmed(&link.href, MAX_NOTIFICATION_LINK_HREF_CHARS)?;
            if !safe_notification_href(&href) {
                return Err("invalid_event");
            }
            Ok(WireNotificationLink { label, href })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if parsed
        .expires_at_ms
        .is_some_and(|expires| expires <= now_ms)
    {
        return Err("event_expired");
    }
    let source = NotificationSource {
        channel: required_trimmed(&parsed.source.channel, 64)?,
        tool: parsed
            .source
            .tool
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| required_trimmed(value, 64))
            .transpose()?,
        task_id: parsed
            .source
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| required_trimmed(value, 256))
            .transpose()?,
    };
    Ok(NotificationSubmission {
        session_id,
        workspace_id,
        source,
        event: WireNotificationEvent {
            notification_id,
            kind: WIRE_NOTIFICATION_KIND_NOTIFICATION.to_owned(),
            title,
            summary,
            status: status.to_owned(),
            icon: icon.to_owned(),
            wake: parsed.wake,
            at_ms,
            correlation_key,
            progress,
            links,
        },
        expires_at_ms: parsed.expires_at_ms,
    })
}

fn required_trimmed(value: &str, max_chars: usize) -> Result<String, &'static str> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max_chars || has_control(trimmed) {
        return Err("invalid_event");
    }
    Ok(trimmed.to_owned())
}

/// 允许换行与制表符的多行文本：标题与摘要可以直接带构建日志这类内容。
fn required_multiline(value: &str, max_chars: usize) -> Result<String, &'static str> {
    let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max_chars || has_multiline_control(trimmed) {
        return Err("invalid_event");
    }
    Ok(trimmed.to_owned())
}

fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

/// 多行文本只放行 `\n` 与 `\t`，其余 C0/DEL 仍然拒绝。
fn has_multiline_control(value: &str) -> bool {
    value
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
}

/// 端侧只会用系统浏览器打开链接，因此只放行 http/https：
///
/// `file://` 与自定义 scheme 在桌面与移动端都打不开，放进来只会给出一张点了没反应的
/// 卡片；拒绝在入口，比在端侧做半吊子兜底更诚实。
fn safe_notification_href(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    ["http://", "https://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

/// 以会话为粒度的滑动窗口限流器。
pub struct NotificationRateLimiter {
    windows: Mutex<HashMap<String, RateWindow>>,
    limit: u32,
    window_ms: u64,
}

impl Default for NotificationRateLimiter {
    fn default() -> Self {
        Self::new(60, 60_000)
    }
}

impl NotificationRateLimiter {
    /// 创建限流器；`limit` 为窗口内最大请求数。
    #[must_use]
    pub fn new(limit: u32, window_ms: u64) -> Self {
        Self {
            windows: Mutex::new(HashMap::new()),
            limit: limit.max(1),
            window_ms: window_ms.max(1),
        }
    }

    /// 判断本次请求是否放行。
    pub fn admit(&self, key: &str, now_ms: u64) -> bool {
        let mut windows = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if windows.len() > 4096 {
            windows
                .retain(|_, window| now_ms.saturating_sub(window.started_at_ms) < self.window_ms);
        }
        let window = windows.entry(key.to_owned()).or_insert_with(|| RateWindow {
            started_at_ms: now_ms,
            count: 0,
        });
        if now_ms.saturating_sub(window.started_at_ms) >= self.window_ms {
            *window = RateWindow {
                started_at_ms: now_ms,
                count: 0,
            };
        }
        if window.count >= self.limit {
            return false;
        }
        window.count += 1;
        true
    }
}

struct RateWindow {
    started_at_ms: u64,
    count: u32,
}

/// 后端错误到 HTTP 的稳定映射。
#[must_use]
pub fn backend_error_response(error: NotificationBackendError) -> (u16, &'static str, String) {
    match error {
        NotificationBackendError::SessionMissing => {
            (404, "session_missing", "目标会话不存在".to_owned())
        }
        NotificationBackendError::WorkspaceMismatch => (
            409,
            "workspace_mismatch",
            "会话与 Workspace 归属不匹配".to_owned(),
        ),
        NotificationBackendError::EventExpired => (410, "event_expired", "通知已过期".to_owned()),
        NotificationBackendError::RateLimited => {
            (429, "rate_limited", "通知提交过于频繁".to_owned())
        }
        NotificationBackendError::InvalidEvent(message) => (400, "invalid_event", message),
        NotificationBackendError::Unavailable(message) => (503, "gateway_unavailable", message),
    }
}

/// 通知提交回执。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationSubmitReceipt {
    /// 通知标识。
    pub notification_id: String,
    /// 是否已被接受。
    pub accepted: bool,
}

/// 通知列表回执。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationListReceipt {
    /// 通知列表。
    pub notifications: Vec<NotificationListItem>,
}

/// 撤回回执。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDismissReceipt {
    /// 通知标识。
    pub notification_id: String,
    /// 是否已撤回。
    pub dismissed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn valid_body() -> serde_json::Value {
        serde_json::json!({
            "notificationId": "codex-task-1",
            "sessionId": "session-1",
            "workspaceId": "workspace-1",
            "source": { "channel": "cli-delegation", "tool": "codex", "taskId": "task-1" },
            "title": "Codex 进度",
            "summary": "Rust release 编译完成",
            "status": "running",
            "icon": "tool/codex",
            "wake": false,
            "observedAtMs": NOW,
            "expiresAtMs": NOW + 60_000,
            "correlationKey": "task:1",
            "progress": { "current": 3, "total": 6, "label": "替换版本目录" },
            "links": [{ "label": "安装日志", "href": "https://example.test/build.log" }]
        })
    }

    #[test]
    fn parses_contract_example_into_wire_event() {
        let body = serde_json::to_vec(&valid_body()).expect("测试请求可序列化");
        let submission = parse_submission(&body, NOW).expect("契约样例应通过校验");
        assert_eq!(submission.session_id, "session-1");
        assert_eq!(submission.event.notification_id, "codex-task-1");
        assert_eq!(submission.event.kind, "notification");
        assert_eq!(submission.event.status, "running");
        assert_eq!(submission.event.progress.expect("进度").current, 3);
        assert_eq!(
            submission.event.links[0].href,
            "https://example.test/build.log"
        );
    }

    #[test]
    fn rejects_link_schemes_the_client_cannot_open() {
        for href in ["file:///tmp/build.log", "axon://session/s-1"] {
            let mut value = valid_body();
            value["links"][0]["href"] = serde_json::json!(href);
            let body = serde_json::to_vec(&value).expect("测试请求可序列化");
            assert_eq!(
                parse_submission(&body, NOW),
                Err("invalid_event"),
                "{href} 应被拒绝"
            );
        }
    }

    #[test]
    fn rejects_unknown_fields_and_invalid_enums() {
        let mut value = valid_body();
        value["extra"] = serde_json::json!(true);
        let body = serde_json::to_vec(&value).expect("测试请求可序列化");
        assert_eq!(parse_submission(&body, NOW), Err("invalid_json"));

        let mut value = valid_body();
        value["status"] = serde_json::json!("failed");
        let body = serde_json::to_vec(&value).expect("测试请求可序列化");
        assert_eq!(parse_submission(&body, NOW), Err("invalid_event"));
    }

    #[test]
    fn rejects_expired_and_unsafe_links() {
        let mut value = valid_body();
        value["expiresAtMs"] = serde_json::json!(NOW);
        let body = serde_json::to_vec(&value).expect("测试请求可序列化");
        assert_eq!(parse_submission(&body, NOW), Err("event_expired"));

        let mut value = valid_body();
        value["links"][0]["href"] = serde_json::json!("javascript:alert(1)");
        let body = serde_json::to_vec(&value).expect("测试请求可序列化");
        assert_eq!(parse_submission(&body, NOW), Err("invalid_event"));
    }

    #[test]
    fn rejects_control_chars_in_optional_workspace_id() {
        let mut value = valid_body();
        value["workspaceId"] = serde_json::json!("workspace\u{0007}");
        let body = serde_json::to_vec(&value).expect("测试请求可序列化");
        assert_eq!(parse_submission(&body, NOW), Err("invalid_event"));
    }

    #[test]
    fn rate_limiter_is_per_key_and_windowed() {
        let limiter = NotificationRateLimiter::new(2, 1_000);
        assert!(limiter.admit("s-1", NOW));
        assert!(limiter.admit("s-1", NOW));
        assert!(!limiter.admit("s-1", NOW));
        assert!(limiter.admit("s-2", NOW));
        assert!(limiter.admit("s-1", NOW + 1_000));
    }
}

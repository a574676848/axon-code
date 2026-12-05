//! 通知领域类型。
//!
//! 通知不单独建记录体系：它与用户输入共用 [`crate::InteractionRecord`]，
//! 用 [`InteractionKind`] 分型，存储侧按 kind 过滤领取队列。

use serde::{Deserialize, Serialize};

/// Interaction 分型。
///
/// `UserInput` 是现有入站轮；`SystemNotice` 与 `Notification` 只做展示，
/// 不进入模型上下文，除非通知显式声明 `wake = true`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    /// 用户真实输入。
    #[default]
    UserInput,
    /// 系统提示：只展示，不唤醒。
    SystemNotice,
    /// 通知：按 `wake` 决定是否派生唤醒回合。
    Notification,
}

impl InteractionKind {
    /// 该分型是否允许被主轮领取队列消费。
    #[must_use]
    pub const fn is_claimable(self) -> bool {
        matches!(self, Self::UserInput)
    }

    /// 稳定字符串表示，用于 SQL 列与 wire 载荷。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserInput => "user_input",
            Self::SystemNotice => "system_notice",
            Self::Notification => "notification",
        }
    }

    /// 解析落库取值；未知取值返回 `None`。
    #[must_use]
    pub fn from_token(value: &str) -> Option<Self> {
        match value {
            "user_input" => Some(Self::UserInput),
            "system_notice" => Some(Self::SystemNotice),
            "notification" => Some(Self::Notification),
            _ => None,
        }
    }
}

/// 通知状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationStatus {
    /// 普通信息。
    Info,
    /// 进行中。
    Running,
    /// 成功终态。
    Success,
    /// 警告。
    Warning,
    /// 失败终态。
    Error,
}

impl NotificationStatus {
    /// 稳定字符串表示，用于 SQL 列与 wire 载荷。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Running => "running",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// 解析落库取值；未知取值返回 `None`。
    #[must_use]
    pub fn from_token(value: &str) -> Option<Self> {
        match value {
            "info" => Some(Self::Info),
            "running" => Some(Self::Running),
            "success" => Some(Self::Success),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// 通知标题字符上限。
pub const MAX_NOTIFICATION_TITLE_CHARS: usize = 200;
/// 聚合键字符上限。
pub const MAX_NOTIFICATION_CORRELATION_KEY_CHARS: usize = 256;
/// 通知唤醒回合的来源前缀。
pub const NOTIFICATION_WAKE_SOURCE_PREFIX: &str = "notification-wake:";

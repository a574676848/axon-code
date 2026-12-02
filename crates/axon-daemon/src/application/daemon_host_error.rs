//! Daemon Host 错误契约。
//!
//! 这里最重要的是把两类失败分开，它们的处置完全不同：
//!
//! - **库忙**（`database is locked` / `database is busy`）：瞬时、可重试，tick 记录后
//!   继续跑，**绝不能停掉 Supervisor**；
//! - **代际失效**（`fenced`）：另一个 Host 已经接管，不可重试，必须立刻 fail-closed
//!   并以非零码退出，把重启交给服务管理器。
//!
//! 上一版把子服务的失败统一折成 [`DaemonHostError::Worker`] 的字符串文案，代际失效
//! 一旦藏在文案里，`is_fenced()` 就永远为假，真被接管时进程会一直重试。因此这里
//! 为各子服务的错误提供 `From` 转换，**只要底层是 store 错误就保留 store 变体**。

use crate::application::{PrimaryTurnServiceError, SchedulerError};
use axon_session::{InteractionStoreError, RuntimeStoreError};
use thiserror::Error;

/// SQLite 「库正忙」的三种文案。
///
/// 与 `axon-session` 的 `busy_retry` 用同一组判据：只认 SQLite 自己的三种字符串，
/// 不用宽泛的 `busy` 子串，网关侧的 `gateway_busy` 也含这个词，把它当存储忙来重试
/// 只会把真实故障拖成静默。
const SQLITE_BUSY_MESSAGES: [&str; 3] = [
    "database is locked",
    "database table is locked",
    "database is busy",
];

/// Host 应用服务失败。
#[derive(Debug, Error)]
pub enum DaemonHostError {
    /// Runtime Store 失败。
    #[error(transparent)]
    Store(#[from] RuntimeStoreError),
    /// Host 尚未启动。
    #[error("Daemon Host 尚未启动")]
    NotStarted,
    /// Host 已进入排空。
    #[error("Daemon Host 正在排空，不再接收新 Action")]
    Draining,
    /// Session Worker 失败。
    #[error("Session Worker 失败：{0}")]
    Worker(String),
}

impl From<SchedulerError> for DaemonHostError {
    fn from(error: SchedulerError) -> Self {
        match error {
            // 保留 store 变体：代际失效必须能被 `is_fenced()` 认出来。
            SchedulerError::Store(error) => Self::Store(error),
            SchedulerError::Interaction(error) => Self::from_interaction(error),
        }
    }
}

impl From<PrimaryTurnServiceError> for DaemonHostError {
    fn from(error: PrimaryTurnServiceError) -> Self {
        match error {
            PrimaryTurnServiceError::Store(error) => Self::from_interaction(error),
            PrimaryTurnServiceError::Runner(detail) => Self::Worker(detail),
        }
    }
}

impl DaemonHostError {
    /// Interaction 端口错误转成 Host 错误。
    ///
    /// `InteractionStoreError` 不携带 `RuntimeStoreError`，因此仓储层的「库忙」会在端口
    /// 边界退化成一段文案。这里把 `Storage` 还原成 store 变体，让 [`Self::is_storage_busy`]
    /// 仍然能识别为可重试的瞬时故障，否则一次写锁抖动会被当成普通 Worker 失败，日志里
    /// 看不出它与「真的坏了」的区别。
    fn from_interaction(error: InteractionStoreError) -> Self {
        match error {
            InteractionStoreError::Storage(detail) => {
                Self::Store(RuntimeStoreError::Storage(detail))
            }
            other => Self::Worker(other.to_string()),
        }
    }

    /// 判断错误是否表示当前 Host generation 已失效。
    #[must_use]
    pub fn is_fenced(&self) -> bool {
        matches!(self, Self::Store(RuntimeStoreError::Fenced))
    }

    /// 判断错误是否为「库正忙」这类可重试的瞬时故障。
    ///
    /// 这一支**不是**停机信号：存储抖动期间 tick 会连续落到这里，进程必须原地重试。
    #[must_use]
    pub fn is_storage_busy(&self) -> bool {
        let Self::Store(RuntimeStoreError::Storage(detail)) = self else {
            return false;
        };
        let lowered = detail.to_ascii_lowercase();
        SQLITE_BUSY_MESSAGES
            .iter()
            .any(|message| lowered.contains(message))
    }

    /// 判断失败是否可以在下一个 tick 重试。
    ///
    /// 只有代际失效是终态：其余全部可重试。这条判据是 tick 循环的唯一取数口径，
    /// 避免各处各自判断 `Worker` 与 `Store` 的文案。
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        !self.is_fenced()
    }

    /// 机器可读的错误码。
    ///
    /// 客户端不能靠中文文案分类：`fenced`（代际失效，应重连或等重启）、`draining`
    /// （排空期，等排空结束）、`not_started`（宿主未就绪）与普通存储/Worker 失败的处置
    /// 完全不同，文案一改判定就失效。
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Store(RuntimeStoreError::Fenced) => "fenced",
            Self::Store(RuntimeStoreError::Conflict(_)) => "conflict",
            Self::Store(_) => "store",
            Self::NotStarted => "not_started",
            Self::Draining => "draining",
            Self::Worker(_) => "worker",
        }
    }
}

#[cfg(test)]
mod classification_tests {
    use super::*;

    fn busy() -> DaemonHostError {
        DaemonHostError::Store(RuntimeStoreError::Storage("database is locked".to_owned()))
    }

    /// `database is locked` 必须被判成可重试：它是存储抖动，不是停机信号。
    #[test]
    fn a_busy_database_is_retryable_and_never_fenced() {
        let error = busy();
        assert!(error.is_storage_busy());
        assert!(error.is_retryable());
        assert!(!error.is_fenced());
        assert_eq!(error.code(), "store");
    }

    /// 代际失效是唯一终态：它必须既不是「库忙」，也不可重试。
    #[test]
    fn a_fenced_error_is_the_only_terminal_state() {
        let error = DaemonHostError::Store(RuntimeStoreError::Fenced);
        assert!(error.is_fenced());
        assert!(!error.is_retryable());
        assert!(!error.is_storage_busy());
        assert_eq!(error.code(), "fenced");
    }

    /// 网关侧的 `gateway_busy` 也含 busy 字样，不得被当成存储忙去重试。
    #[test]
    fn a_gateway_busy_message_is_not_a_storage_busy() {
        let error = DaemonHostError::Worker("gateway_busy".to_owned());
        assert!(!error.is_storage_busy());
        assert!(error.is_retryable());
    }

    /// 子服务把代际失效折成字符串是上一版停不下来的根因；`From` 必须保留 store 变体。
    #[test]
    fn converting_a_sub_service_error_keeps_the_fenced_variant() {
        let converted = DaemonHostError::from(SchedulerError::Store(RuntimeStoreError::Fenced));
        assert!(
            converted.is_fenced(),
            "调度器的代际失效必须原样保留，否则 tick 循环会无限重试"
        );
    }

    /// 仓储层的「库忙」在 Interaction 端口上是裸文案，转换后必须仍被识别为可重试。
    #[test]
    fn an_interaction_storage_error_stays_classified_as_storage() {
        let converted = DaemonHostError::from(PrimaryTurnServiceError::Store(
            InteractionStoreError::Storage("database is locked".to_owned()),
        ));
        assert!(converted.is_storage_busy());
        assert!(converted.is_retryable());
        assert!(!converted.is_fenced());
    }
}

//! Provider 调用的阶段化 deadline 看门狗。
//!
//! 一次 provider 调用被拆成 `connect` / `upload` / `ttft` / `stream` 四个显式阶段，
//! 每个阶段有自己的 deadline；所有网络等待都经 [`ProviderCallWatchdog::guard`] 挂到看门狗上。
//!
//! 语义对齐 DSH 的 `IdleWatchdog`：deadline 到点必须结束那个 pending demand，
//! 而不是等被等待方观察到取消信号。`tokio::select!` 在到点后立刻丢弃被等待的 future，
//! 因此即使底层连接不响应 abort，调用方也能拿到带阶段名的超时结论。

use std::{future::Future, time::Duration};

use axon_agent_runtime::RunCancelToken;
use tokio::time::{Instant, sleep_until};

use crate::{
    ProviderStreamingTransportError, ProviderStreamingTransportOutcome,
    runtime_limits::{
        PROVIDER_CALL_PROGRESS_TICK_MS, PROVIDER_CALL_TTFT_TIMEOUT_MS,
        PROVIDER_CALL_UPLOAD_TIMEOUT_MS, PROVIDER_HTTP_CONNECT_TIMEOUT_MS,
    },
};

/// Provider 调用的阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderCallPhase {
    /// 建连：DNS/TCP/TLS 与 WebSocket 握手。
    Connect,
    /// 上传：把请求体交给传输层。
    Upload,
    /// 首字节：请求已发出，等待响应头或首个响应帧。
    Ttft,
    /// 流式读取：事件之间的空闲间隔。
    Stream,
}

impl ProviderCallPhase {
    /// 阶段名，进超时文案与证据。
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Upload => "upload",
            Self::Ttft => "ttft",
            Self::Stream => "stream",
        }
    }
}

/// 各阶段的 deadline 预算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProviderCallBudgets {
    /// 建连预算。
    pub(super) connect: Duration,
    /// 上传预算。
    pub(super) upload: Duration,
    /// 首字节预算。
    pub(super) ttft: Duration,
    /// 流空闲预算。
    pub(super) stream_idle: Duration,
}

impl ProviderCallBudgets {
    /// 用调用方传入的流空闲超时构造预算；其余阶段取集中常量。
    pub(super) fn for_call(stream_idle_ms: u64) -> Self {
        Self {
            connect: Duration::from_millis(PROVIDER_HTTP_CONNECT_TIMEOUT_MS),
            upload: Duration::from_millis(PROVIDER_CALL_UPLOAD_TIMEOUT_MS),
            ttft: Duration::from_millis(PROVIDER_CALL_TTFT_TIMEOUT_MS),
            stream_idle: Duration::from_millis(stream_idle_ms.max(1)),
        }
    }

    /// 取指定阶段的预算。
    pub(super) const fn budget_of(self, phase: ProviderCallPhase) -> Duration {
        match phase {
            ProviderCallPhase::Connect => self.connect,
            ProviderCallPhase::Upload => self.upload,
            ProviderCallPhase::Ttft => self.ttft,
            ProviderCallPhase::Stream => self.stream_idle,
        }
    }
}

/// 被看门狗守住的等待结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderWait<T> {
    /// 被等待方在 deadline 内给出了结果。
    Ready(T),
    /// deadline 到点，等待已被结束。
    Deadline {
        /// 到期时所在的阶段。
        phase: ProviderCallPhase,
        /// 该阶段的预算。
        budget: Duration,
    },
    /// 上层取消。
    Cancelled,
}

/// 阶段化 deadline 看门狗。
#[derive(Debug, Clone, Copy)]
pub(super) struct ProviderCallWatchdog {
    budgets: ProviderCallBudgets,
    phase: ProviderCallPhase,
    deadline: Instant,
}

impl ProviderCallWatchdog {
    /// 以 `connect` 阶段起算。
    pub(super) fn start(budgets: ProviderCallBudgets) -> Self {
        let phase = ProviderCallPhase::Connect;
        Self {
            budgets,
            phase,
            deadline: Instant::now() + budgets.budget_of(phase),
        }
    }

    /// 进入指定阶段，并从此刻重新计时。
    ///
    /// 阶段切换是唯一的重新计时入口：一个阶段用掉的时间不会挤占下一阶段的预算，
    /// 否则「建连慢但上传正常」的调用会被错误地提前收口。
    pub(super) fn enter(&mut self, phase: ProviderCallPhase) {
        self.phase = phase;
        self.deadline = Instant::now() + self.budgets.budget_of(phase);
    }

    /// 在当前阶段内部重新计时（流事件之间的空闲窗口）。
    pub(super) fn keep_alive(&mut self) {
        self.deadline = Instant::now() + self.budgets.budget_of(self.phase);
    }

    /// 当前阶段的预算，用于给阶段内的底层错误归因。
    pub(super) const fn current_budget(&self) -> Duration {
        self.budgets.budget_of(self.phase)
    }

    /// 守住一次等待：deadline 到点即结束等待，不等被等待方响应取消。
    pub(super) async fn guard<T, F>(
        &mut self,
        future: F,
        cancel_token: &RunCancelToken,
    ) -> ProviderWait<T>
    where
        F: Future<Output = T>,
    {
        let phase = self.phase;
        let budget = self.budgets.budget_of(phase);
        let deadline = self.deadline;
        let mut sleep = Box::pin(sleep_until(deadline));
        tokio::pin!(future);
        tokio::select! {
            value = &mut future => ProviderWait::Ready(value),
            () = &mut sleep => ProviderWait::Deadline { phase, budget },
            () = cancel_token.cancelled() => ProviderWait::Cancelled,
        }
    }

    /// 在守候期间按固定节拍回调进度，避免长请求被外层误判为静默。
    pub(super) async fn guard_with_progress<T, F>(
        &mut self,
        future: F,
        cancel_token: &RunCancelToken,
        on_progress: &mut dyn FnMut(),
    ) -> ProviderWait<T>
    where
        F: Future<Output = T>,
    {
        let phase = self.phase;
        let budget = self.budgets.budget_of(phase);
        let deadline = self.deadline;
        let tick = Duration::from_millis(PROVIDER_CALL_PROGRESS_TICK_MS);
        let mut sleep = Box::pin(sleep_until(deadline));
        let mut progress = Box::pin(tokio::time::sleep(tick));
        tokio::pin!(future);
        loop {
            tokio::select! {
                value = &mut future => return ProviderWait::Ready(value),
                () = &mut sleep => return ProviderWait::Deadline { phase, budget },
                () = cancel_token.cancelled() => return ProviderWait::Cancelled,
                () = &mut progress => {
                    on_progress();
                    progress.as_mut().reset(Instant::now() + tick);
                }
            }
        }
    }

    /// 把 deadline 到期转成带阶段名的 `Timeout` 错误。
    pub(super) fn timeout_error(
        phase: ProviderCallPhase,
        budget: Duration,
        http_status: Option<u16>,
    ) -> ProviderStreamingTransportError {
        ProviderStreamingTransportError::phase_timeout(
            phase.label(),
            u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
            http_status,
        )
    }

    /// 把 deadline 到期转成带阶段名的 `Timeout` outcome。
    pub(super) fn timeout_outcome(
        phase: ProviderCallPhase,
        budget: Duration,
        http_status: Option<u16>,
    ) -> ProviderStreamingTransportOutcome {
        ProviderStreamingTransportOutcome::Error(Self::timeout_error(phase, budget, http_status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budgets(connect_ms: u64, ttft_ms: u64) -> ProviderCallBudgets {
        ProviderCallBudgets {
            connect: Duration::from_millis(connect_ms),
            upload: Duration::from_millis(connect_ms),
            ttft: Duration::from_millis(ttft_ms),
            stream_idle: Duration::from_millis(ttft_ms),
        }
    }

    #[tokio::test]
    async fn deadline_settles_a_demand_that_never_resolves() {
        let mut watchdog = ProviderCallWatchdog::start(budgets(5_000, 40));
        watchdog.enter(ProviderCallPhase::Ttft);
        let started = Instant::now();

        let outcome = watchdog
            .guard(std::future::pending::<()>(), &RunCancelToken::default())
            .await;

        let ProviderWait::Deadline { phase, budget } = outcome else {
            panic!("永不返回的等待必须被 deadline 结束");
        };
        assert_eq!(phase, ProviderCallPhase::Ttft);
        assert_eq!(budget, Duration::from_millis(40));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn enter_rearms_the_deadline_and_reports_the_new_phase() {
        let mut watchdog = ProviderCallWatchdog::start(budgets(20, 500));
        // 把建连预算睡穿；切入 ttft 之后必须重新计时，不继承建连阶段已经过期的 deadline。
        tokio::time::sleep(Duration::from_millis(40)).await;
        watchdog.enter(ProviderCallPhase::Ttft);

        let ready = watchdog
            .guard(
                tokio::time::sleep(Duration::from_millis(10)),
                &RunCancelToken::default(),
            )
            .await;
        assert_eq!(ready, ProviderWait::Ready(()));
    }

    #[tokio::test]
    async fn cancelled_guard_returns_before_deadline() {
        let mut watchdog = ProviderCallWatchdog::start(budgets(5_000, 5_000));
        let cancel_token = RunCancelToken::default();
        cancel_token.cancel();

        let outcome = watchdog
            .guard(std::future::pending::<()>(), &cancel_token)
            .await;

        assert_eq!(outcome, ProviderWait::Cancelled);
    }
}

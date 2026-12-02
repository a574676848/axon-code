//! 事件日志的落盘同步策略：按时间窗与积压帧数合并，收口帧与语义屏障例外。
//!
//! 为什么不是每帧 `sync_data`：一次 `sync_data` 是一次磁盘屏障。多会话同时跑时，这些
//! 屏障在磁盘队列里串成一条长队，读请求排在后面，历史上因此把单条会话的首屏放大到秒级。
//! 现场日志里出现过单次 `fsync=4602ms`，而裸盘 25MB fsync 实测只要 5ms：逐帧屏障把每帧
//! 延迟的下界钉死在磁盘队列上。
//!
//! 为什么合并是安全的：`write_all` 之后紧跟的 `flush` 已经把字节交给内核，**进程**崩溃
//! （含 `abort`）不会丢；这一档只为「整机掉电」兜底。掉电最多丢一个窗口内的帧，而恢复
//! 本来就按「以日志为准、回退投影水位」重建，丢掉的尾帧只会被当成「还没发生」，不会让
//! 派生投影超前于日志。
//!
//! 这是耐久与延迟的显式取舍，因此档位由配置表达（[`SyncPolicy`]），不硬编码在每帧路径上。

use std::fs::File;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::append::AppendSegments;
use crate::error::EventLogError;

/// 默认同步窗口：50 毫秒。
///
/// 50 毫秒是「掉电丢失窗口」与「屏障次数」的折中：一次屏障最多覆盖一个窗口的量，
/// 而一个 50 毫秒窗口内的写入在并发场景下本来就会被磁盘队列合并。
pub(crate) const SYNC_WINDOW: Duration = Duration::from_millis(50);

/// 默认的积压帧上限：64 帧。
///
/// 时间窗只保证「掉电最多丢 50 毫秒」，但突发写入下 50 毫秒可能塞进几百帧。再按帧数封顶
/// 一次，掉电丢失量就同时有「时间上界」与「帧数上界」，恢复时回退的水位也因此有上界。
/// 64 约为单会话正常流式帧速（实测 20 至 40 帧/秒）在 50 毫秒内帧量的 1.5 倍，不与时间窗抢跑。
pub(crate) const SYNC_MAX_PENDING_FRAMES: u32 = 64;

/// 落盘同步档位：窗口长度与积压帧数上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyncPolicy {
    /// 两次屏障之间的最长间隔；`Duration::ZERO` 表示每批都落屏障。
    window: Duration,
    /// 积压多少帧后不等窗口过期就落屏障。
    max_pending: u32,
}

impl SyncPolicy {
    /// 默认档位：50 毫秒 / 64 帧。整机掉电最多丢 50 毫秒或 64 帧以内的事件。
    pub(crate) const fn default_policy() -> Self {
        Self {
            window: SYNC_WINDOW,
            max_pending: SYNC_MAX_PENDING_FRAMES,
        }
    }
}

/// 进程级档位：固定为默认档，不读取任何环境变量。
fn process_policy() -> SyncPolicy {
    static POLICY: OnceLock<SyncPolicy> = OnceLock::new();
    *POLICY.get_or_init(SyncPolicy::default_policy)
}

/// 一个写句柄的同步窗口状态。
#[derive(Debug, Clone, Copy)]
pub(crate) struct SyncWindow {
    /// 上一次成功同步的时刻；`None` 表示还没有待同步的帧。
    last: Option<Instant>,
    /// 自上次同步以来积压的帧数，只在同步时清零。
    pending_frames: u32,
    /// 真正执行过多少次同步；单测据此断言窗口是否生效。
    syncs: u32,
    /// 档位：窗口长度与积压上限。
    policy: SyncPolicy,
}

impl SyncWindow {
    /// 默认档位：每次打开日志时都从「没有待同步帧」开始。
    ///
    /// 生产写句柄走 [`SyncWindow::configured`]（读配置），这里只为用例给一个确定的起点。
    #[cfg(test)]
    pub(crate) const fn fresh() -> Self {
        Self::with_policy(SyncPolicy::default_policy())
    }

    /// 按进程配置打开：生产写句柄走这个入口，档位由环境变量表达。
    pub(crate) fn configured() -> Self {
        Self::with_policy(process_policy())
    }

    /// 按指定档位打开。
    pub(crate) const fn with_policy(policy: SyncPolicy) -> Self {
        Self {
            last: None,
            pending_frames: 0,
            syncs: 0,
            policy,
        }
    }

    /// 还有没有没落盘的帧。
    pub(crate) const fn has_pending(&self) -> bool {
        self.pending_frames > 0
    }

    /// 单测用：把同步窗口改成本用例需要的长度。
    #[cfg(test)]
    pub(crate) fn set_window(&mut self, window: Duration) {
        self.policy.window = window;
    }

    /// 单测用：把积压帧上限改成本用例需要的值。
    #[cfg(test)]
    pub(crate) fn set_max_pending(&mut self, max_pending: u32) {
        self.policy.max_pending = max_pending.max(1);
    }

    /// 单测用：本句柄累计执行过多少次真正落盘的同步。
    #[cfg(test)]
    pub(crate) const fn sync_count(&self) -> u32 {
        self.syncs
    }
}

/// 在窗口内合并 `sync_data`；`force` 为真时立刻同步。
///
/// 判据有两条，任一成立即落屏障：距离上次同步已过窗口，或积压帧数到达上限。窗口内的帧
/// 只记数不落屏障，窗口外的第一帧把此前积压的帧一起带下去，因此一次屏障最多覆盖一个
/// 窗口的量。
pub(crate) fn sync_within_window(
    file: &File,
    force: bool,
    sync: &mut SyncWindow,
    segments: &mut AppendSegments,
) -> Result<(), EventLogError> {
    let now = Instant::now();
    let window_expired = match sync.last {
        None => true,
        Some(last) => now.duration_since(last) >= sync.policy.window,
    };
    let backlog_full = sync.pending_frames >= sync.policy.max_pending;
    if !(force || window_expired || backlog_full) {
        sync.pending_frames = sync.pending_frames.saturating_add(1);
        return Ok(());
    }
    let started = Instant::now();
    file.sync_data()?;
    segments.fsync_us += started.elapsed().as_micros();
    sync.last = Some(now);
    sync.pending_frames = 0;
    sync.syncs = sync.syncs.saturating_add(1);
    Ok(())
}

#[cfg(test)]
#[path = "sync_window_tests.rs"]
mod tests;

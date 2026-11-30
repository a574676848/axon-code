//! 事件日志的落盘同步策略：按时间窗合并，收口帧与语义屏障例外。
//!
//! 为什么不是每帧 `sync_data`：一次 `sync_data` 是一次磁盘屏障。多会话同时跑时，这些
//! 屏障在磁盘队列里串成一条长队，读请求排在后面，历史上因此把单条会话的首屏放大到秒级。
//!
//! 为什么合并是安全的：`write_all` 之后紧跟的 `flush` 已经把字节交给内核，**进程**崩溃
//! （含 `abort`）不会丢；这一档只为「整机掉电」兜底。掉电最多丢一个窗口内的帧，而恢复
//! 本来就按「以日志为准、回退投影水位」重建，丢掉的尾帧只会被当成「还没发生」，不会让
//! 派生投影超前于日志。

use std::fs::File;
use std::time::{Duration, Instant};

use crate::append::AppendSegments;
use crate::error::EventLogError;

/// 帧落盘同步的时间窗。
///
/// 50 毫秒是「掉电丢失窗口」与「屏障次数」的折中：一次屏障最多覆盖一个窗口的量，
/// 而一个 50 毫秒窗口内的写入在并发场景下本来就会被磁盘队列合并。
pub(crate) const SYNC_WINDOW: Duration = Duration::from_millis(50);

/// 一个写句柄的同步窗口状态。
#[derive(Debug, Clone, Copy)]
pub(crate) struct SyncWindow {
    /// 上一次成功同步的时刻；`None` 表示还没有待同步的帧。
    last: Option<Instant>,
    /// 自上次同步以来积压的帧数，只在同步时清零。
    pending_frames: u32,
    /// 真正执行过多少次同步；单测据此断言窗口是否生效。
    syncs: u32,
    /// 窗口长度；单测可把它压到 0 或放到极大。
    window: Duration,
}

impl SyncWindow {
    /// 默认窗口：每次打开日志时都从「没有待同步帧」开始。
    pub(crate) const fn fresh() -> Self {
        Self {
            last: None,
            pending_frames: 0,
            syncs: 0,
            window: SYNC_WINDOW,
        }
    }

    /// 还有没有没落盘的帧。
    pub(crate) const fn has_pending(&self) -> bool {
        self.pending_frames > 0
    }

    /// 单测用：把同步窗口改成本用例需要的长度。
    #[cfg(test)]
    pub(crate) fn set_window(&mut self, window: Duration) {
        self.window = window;
    }

    /// 单测用：本句柄累计执行过多少次真正落盘的同步。
    #[cfg(test)]
    pub(crate) const fn sync_count(&self) -> u32 {
        self.syncs
    }
}

/// 在窗口内合并 `sync_data`；`force` 为真时立刻同步。
///
/// 判据只有一条：距离上次同步是否已经过了窗口。窗口内的帧只记数不落屏障，窗口外的第一帧
/// 把此前积压的帧一起带下去，因此一次屏障最多覆盖一个窗口的量。
pub(crate) fn sync_within_window(
    file: &File,
    force: bool,
    sync: &mut SyncWindow,
    segments: &mut AppendSegments,
) -> Result<(), EventLogError> {
    let now = Instant::now();
    let due = force
        || match sync.last {
            None => true,
            Some(last) => now.duration_since(last) >= sync.window,
        };
    if !due {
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

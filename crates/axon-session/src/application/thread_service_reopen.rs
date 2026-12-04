//! 已收口轮次的重开入口（崩溃续跑专用）。
//!
//! 单列一个文件是为了守住单文件行数上限：`ThreadService` 的本体已经接近 700 行，
//! 重开轮次是一条独立语义，放在这里既能保持职责单一，也不挤占主文件的预算。

use std::path::Path;

use crate::domain::{ThreadEvent, ThreadId, TurnStatus};

use super::thread_service::ThreadService;
use crate::ports::ThreadEventStore;

impl<S: ThreadEventStore> ThreadService<S> {
    /// 重新打开一个已收口轮次：把 `Interrupted` / `Failed` 改回 `Active`。
    ///
    /// 崩溃续跑在同一个 turn 上继续执行，完成时必须能覆盖旧终态，
    /// 否则界面上永远显示「已中断」，与实际执行结果不符。
    pub fn reopen_turn(
        &self,
        root: &Path,
        thread_id: &ThreadId,
        turn_id: &str,
        recorded_at_ms: u64,
    ) -> Result<(), String> {
        let mut detail = self.read_thread(root, thread_id)?;
        let Some(turn) = detail.turns.iter_mut().find(|turn| turn.turn_id == turn_id) else {
            return Err(format!("轮次不存在：{turn_id}"));
        };
        if turn.status == TurnStatus::Active {
            return Ok(());
        }
        turn.status = TurnStatus::Active;
        turn.interrupted_at_ms = None;
        turn.completed_at_ms = None;
        let turn = turn.clone();
        self.append_simple(
            root,
            thread_id,
            recorded_at_ms,
            ThreadEvent::TurnStarted { turn },
        )
    }
}

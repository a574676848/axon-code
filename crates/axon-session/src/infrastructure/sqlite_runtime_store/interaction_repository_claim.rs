//! 主 turn 领取候选 SQL。
//!
//! 从 `interaction_repository.rs` 拆出，避免单文件越过 700 行硬限；领取口径与
//! `sessions.kind` 的既有事实保持一致。

/// 主 turn 领取候选：只有「由主 turn 调度器驱动」的会话类型可领。
///
/// `sessions.kind` 已经是「谁负责驱动这类会话」的既有事实：`primary`、`cron` 与 `goal`
/// 的轮次都由主 turn 调度器驱动，因此它们的入站事实可领；`subagent` 由父 turn 的执行段
/// 驱动，它的入站事实只作记录，一旦被这里领走就会在别人的会话里再跑一轮。
/// 会话行缺失的历史车道按 `primary` 兜底，避免迁移期丢领取资格。
///
/// 展示类通知不进入这张表：`kind='user_input'` 是唤醒回合的唯一入口，
/// 通知永远不参与领取。
pub(super) const SELECT_CLAIMABLE_INTERACTIONS: &str = "SELECT queued.interaction_id,queued.received_at_ms \
     FROM inbox AS queued \
     LEFT JOIN sessions AS owner ON owner.session_id=queued.session_id \
     LEFT JOIN work_items AS current ON current.inbox_id=queued.interaction_id \
     WHERE COALESCE(owner.kind,'primary') IN ('primary','cron','goal') \
       AND queued.terminal_kind IS NULL \
       AND queued.kind='user_input' \
       AND queued.source_message_id NOT LIKE 'voice-front:%' \
       AND (current.execution_id IS NULL OR current.status=?1) \
       AND NOT EXISTS(SELECT 1 FROM work_item_history AS done \
                      WHERE done.inbox_id=queued.interaction_id) \
       AND NOT EXISTS(SELECT 1 FROM work_items AS active \
                      JOIN inbox AS session ON session.interaction_id=active.inbox_id \
                      WHERE session.session_id=queued.session_id AND active.status=?2 \
                        AND active.lease_expires_at_ms>?3) \
     ORDER BY queued.received_at_ms ASC, queued.interaction_id ASC LIMIT ?4";

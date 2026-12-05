//! 通知能力的 `inbox` 迁移与索引。
//!
//! 从 `schema.rs` 拆出，避免单文件越过 700 行硬限。`NOTIFICATION_INBOX_MIGRATION`
//! 由 `schema.rs` 的 `migrations()` 在 18 升 19 时执行；其中的索引语句必须与新库
//! `CONTROL_DDL` 里的同名单保持一致。

/// 18 升 19：`inbox` 增通知分型与展示字段。
///
/// `ALTER TABLE ... ADD COLUMN` 没有 `IF NOT EXISTS`，幂等性由迁移事务保证：整段语句
/// 与版本号写入共用同一个 IMMEDIATE 事务，任何一步失败都整体回滚，库头停在 18；重入
/// 时从空列状态重新执行。存量行按「用户输入」补齐，`wake` 默认 1 与升级前
/// `InteractionRecord::new` 的缺省语义一致。
pub(super) const NOTIFICATION_INBOX_MIGRATION: &[&str] = &[
    "ALTER TABLE inbox ADD COLUMN kind TEXT NOT NULL DEFAULT 'user_input'",
    "ALTER TABLE inbox ADD COLUMN title TEXT",
    "ALTER TABLE inbox ADD COLUMN notify_status TEXT",
    "ALTER TABLE inbox ADD COLUMN icon TEXT",
    "ALTER TABLE inbox ADD COLUMN wake INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE inbox ADD COLUMN correlation_key TEXT",
    "ALTER TABLE inbox ADD COLUMN expires_at_ms INTEGER",
    "ALTER TABLE inbox ADD COLUMN payload_json TEXT",
    "ALTER TABLE inbox ADD COLUMN dismissed_at_ms INTEGER",
    "CREATE INDEX IF NOT EXISTS inbox_session_kind_recent \
     ON inbox(session_id, kind, received_at_ms DESC, interaction_id DESC)",
    // 领取队列只扫可领取行：通知风暴时不让 kind 过滤退化成对全部新事件的顺序扫描。
    "CREATE INDEX IF NOT EXISTS inbox_claimable_recent \
     ON inbox(received_at_ms, interaction_id) \
     WHERE kind='user_input' AND terminal_kind IS NULL",
];

//! `inbox` 的通知读写实现。
//!
//! 通知仍是一行 `inbox` 记录：分型为 `notification`，不进入主 turn 领取队列。
//! 这里的写入是**幂等覆盖**：同一个 `notification_id` 再次提交时只更新可编辑的展示
//! 字段，保留元素身份与来源，因此外部任务持续上报进度不会长出多条记录。

use super::SqliteRuntimeStore;
use super::helpers::i64_value;
use super::interaction_query_repository::select_inbox;
use super::interaction_repository::insert_interaction;
use super::interaction_repository_row::{read_record, runtime_error, storage_error};
use crate::ports::{
    InteractionAppendReceipt, InteractionStoreError, NotificationStore, RuntimeStore,
};
use axon_domain::{DaemonSessionId, InteractionId, InteractionRecord};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

/// 列表查询只暴露通知类分型。
const NOTIFICATION_KINDS_SQL: &str = "('notification','system_notice')";

impl NotificationStore for SqliteRuntimeStore {
    fn save_notification(
        &self,
        notification: &InteractionRecord,
    ) -> Result<InteractionAppendReceipt, InteractionStoreError> {
        if notification.kind.is_claimable() {
            return Err(InteractionStoreError::InvalidState(
                "通知分型不得进入用户输入领取队列".to_owned(),
            ));
        }
        if notification.title.is_none() || notification.notify_status.is_none() {
            return Err(InteractionStoreError::InvalidState(
                "通知必须携带标题与状态".to_owned(),
            ));
        }
        self.initialize().map_err(runtime_error)?;
        let mut connection = self.connection().map_err(runtime_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let existing = transaction
            .query_row(
                "SELECT kind,session_id FROM inbox WHERE interaction_id=?1",
                params![notification.interaction_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let inserted = match existing {
            Some((kind, session_id)) => {
                if kind != notification.kind.as_str() {
                    return Err(InteractionStoreError::Conflict(
                        "notification_id 已绑定其他分型的记录".to_owned(),
                    ));
                }
                if session_id != notification.session_id.as_str() {
                    return Err(InteractionStoreError::Conflict(
                        "notification_id 已绑定其他会话的记录".to_owned(),
                    ));
                }
                update_notification(&transaction, notification)?;
                false
            }
            None => {
                insert_interaction(&transaction, notification)?;
                true
            }
        };
        transaction.commit().map_err(storage_error)?;
        Ok(InteractionAppendReceipt {
            interaction_id: notification.interaction_id.clone(),
            inserted,
        })
    }

    fn list_notifications(
        &self,
        session_id: &DaemonSessionId,
        limit: u32,
        now_ms: u64,
    ) -> Result<Vec<InteractionRecord>, InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        let limit = limit.clamp(1, 200);
        let connection = self.connection().map_err(runtime_error)?;
        let sql = select_inbox(&format!(
            "WHERE i.session_id=?1 AND i.kind IN {NOTIFICATION_KINDS_SQL} \
               AND i.dismissed_at_ms IS NULL \
               AND (i.expires_at_ms IS NULL OR i.expires_at_ms>?2) \
             ORDER BY i.received_at_ms DESC, i.interaction_id DESC LIMIT ?3"
        ));
        let mut statement = connection.prepare(&sql).map_err(storage_error)?;
        let rows = statement
            .query_map(
                params![
                    session_id.as_str(),
                    i64_value(now_ms).map_err(runtime_error)?,
                    i64::from(limit)
                ],
                read_record,
            )
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage_error)
    }

    fn dismiss_notification(
        &self,
        session_id: &DaemonSessionId,
        notification_id: &InteractionId,
        now_ms: u64,
    ) -> Result<(), InteractionStoreError> {
        self.initialize().map_err(runtime_error)?;
        let now = i64_value(now_ms).map_err(runtime_error)?;
        self.connection()
            .map_err(runtime_error)?
            .execute(
                "UPDATE inbox SET dismissed_at_ms=?3,updated_at_ms=?3 \
                 WHERE interaction_id=?1 AND session_id=?2 \
                   AND kind IN ('notification','system_notice')",
                params![notification_id.as_str(), session_id.as_str(), now],
            )
            .map_err(storage_error)?;
        Ok(())
    }
}

/// 覆盖通知的可编辑字段。
///
/// 来源、作用域与元素身份不随进度更新而变：外部任务重新上报同一个
/// `notification_id` 时仍属于同一条通知。`dismissed_at_ms` 一并清空，表示
/// 「这条通知又有了新状态，应重新出现在列表里」。
fn update_notification(
    transaction: &rusqlite::Transaction<'_>,
    notification: &InteractionRecord,
) -> Result<(), InteractionStoreError> {
    transaction
        .execute(
            "UPDATE inbox SET content=?2,received_at_ms=?3,title=?4,notify_status=?5,icon=?6,\
             wake=?7,correlation_key=?8,expires_at_ms=?9,payload_json=?10,updated_at_ms=?11,\
             dismissed_at_ms=NULL WHERE interaction_id=?1 AND session_id=?12",
            params![
                notification.interaction_id.as_str(),
                notification.content,
                i64_value(notification.received_at_ms).map_err(runtime_error)?,
                notification.title.as_deref(),
                notification
                    .notify_status
                    .map(axon_domain::NotificationStatus::as_str),
                notification.icon.as_deref(),
                i64::from(notification.wake),
                notification.correlation_key.as_deref(),
                notification
                    .expires_at_ms
                    .map(i64_value)
                    .transpose()
                    .map_err(runtime_error)?,
                notification.payload.as_deref(),
                i64_value(notification.received_at_ms).map_err(runtime_error)?,
                notification.session_id.as_str(),
            ],
        )
        .map(|_| ())
        .map_err(storage_error)
}

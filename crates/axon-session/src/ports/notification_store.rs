//! 通知持久化端口。
//!
//! 通知与用户输入共用 `inbox` 行，但读写语义不同：用户输入由领取队列消费，
//! 通知只做展示与历史查询，按 `notification_id` 幂等覆盖最新状态，并支持撤回。
//! 因此单独成端口，避免把「覆盖与撤回」混进主 turn 的状态机。

use axon_domain::{DaemonSessionId, InteractionId, InteractionRecord};

use crate::ports::{InteractionAppendReceipt, InteractionStoreError};

/// 通知持久化端口。
pub trait NotificationStore: Send + Sync {
    /// 幂等保存一条通知。
    ///
    /// 同一个 `notification_id` 重复提交时覆盖可编辑字段（摘要、状态、进度、链接等），
    /// 保留初次写入的元素身份；返回是否首次写入。已撤回的通知再次提交会重新出现在
    /// 列表中，因为提交方表达的是「这条通知现在又有了新状态」。
    fn save_notification(
        &self,
        notification: &InteractionRecord,
    ) -> Result<InteractionAppendReceipt, InteractionStoreError>;

    /// 按会话列出未撤回、未过期的通知，按到达时间倒序。
    ///
    /// `limit` 由调用方夹在 `1..=200`；`now_ms` 用于过滤已过期的通知。
    fn list_notifications(
        &self,
        session_id: &DaemonSessionId,
        limit: u32,
        now_ms: u64,
    ) -> Result<Vec<InteractionRecord>, InteractionStoreError>;

    /// 撤回一条通知；幂等，已撤回或不存在的标识都不报错。
    fn dismiss_notification(
        &self,
        session_id: &DaemonSessionId,
        notification_id: &InteractionId,
        now_ms: u64,
    ) -> Result<(), InteractionStoreError>;
}

//! 通知持久化：幂等覆盖、列表过滤、撤回与领取隔离。

use super::SqliteRuntimeStore;
use super::sqlite_runtime_store_interaction_fixtures::test_session;
use crate::ports::{
    InteractionQueryStore, InteractionStore, InteractionStoreError, NotificationStore,
};
use axon_domain::{
    AudienceContext, AudienceKind, DisclosurePolicy, InteractionId, InteractionKind,
    InteractionRecord, InteractionSource, NotificationStatus, ReplyRoute, ScopeRef,
};

const NOW_MS: u64 = 1_800_000_000_000;

fn notification(
    session_id: &axon_domain::DaemonSessionId,
    notification_id: &str,
    summary: &str,
    status: NotificationStatus,
    wake: bool,
    received_at_ms: u64,
    expires_at_ms: Option<u64>,
) -> InteractionRecord {
    let mut record = InteractionRecord::new(
        session_id.clone(),
        InteractionId::new(notification_id).expect("通知 ID"),
        InteractionSource::new("cli-delegation", format!("notification:{notification_id}"))
            .expect("来源"),
        ScopeRef::workspace("workspace-test").expect("作用域"),
        AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
        ReplyRoute::new("cli-delegation", session_id.as_str()).expect("路由"),
        summary,
        received_at_ms,
    )
    .expect("通知记录");
    record.kind = InteractionKind::Notification;
    record.title = Some("Codex 进度".to_owned());
    record.notify_status = Some(status);
    record.icon = Some("tool/codex".to_owned());
    record.wake = wake;
    record.correlation_key = Some("task:1".to_owned());
    record.expires_at_ms = expires_at_ms;
    record
}

fn store() -> (SqliteRuntimeStore, axon_test_support::TestTempDir) {
    let directory = axon_test_support::test_temp_dir();
    let store = SqliteRuntimeStore::new(directory.path().join("runtime.sqlite3"));
    (store, directory)
}

#[test]
fn save_lists_notification_and_excludes_it_from_claim_queue() {
    let (store, _directory) = store();
    let session = test_session("session-notification");
    let record = notification(
        &session,
        "notification-1",
        "编译完成",
        NotificationStatus::Success,
        false,
        NOW_MS,
        None,
    );
    let receipt = store.save_notification(&record).expect("保存通知");
    assert!(receipt.inserted);

    let listed = store
        .list_notifications(&session, 50, NOW_MS)
        .expect("读取通知");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].kind, InteractionKind::Notification);
    assert_eq!(listed[0].notify_status, Some(NotificationStatus::Success));

    // 通知只做展示：主 turn 领取队列只消费 user_input。
    assert!(
        store
            .claim_processing(10, NOW_MS, 60_000)
            .expect("领取队列")
            .is_empty(),
        "通知不得进入主 turn 领取队列"
    );
}

#[test]
fn repeated_notification_id_updates_in_place() {
    let (store, _directory) = store();
    let session = test_session("session-notification-update");
    store
        .save_notification(&notification(
            &session,
            "notification-2",
            "开始编译",
            NotificationStatus::Running,
            false,
            NOW_MS,
            None,
        ))
        .expect("首次保存");
    let receipt = store
        .save_notification(&notification(
            &session,
            "notification-2",
            "编译完成",
            NotificationStatus::Success,
            false,
            NOW_MS + 10,
            None,
        ))
        .expect("覆盖保存");
    assert!(!receipt.inserted, "重复 notification_id 应覆盖而不是新写");

    let listed = store
        .list_notifications(&session, 50, NOW_MS + 20)
        .expect("读取通知");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].content, "编译完成");
    assert_eq!(listed[0].notify_status, Some(NotificationStatus::Success));
}

#[test]
fn dismissed_and_expired_notifications_are_hidden() {
    let (store, _directory) = store();
    let session = test_session("session-notification-dismiss");
    store
        .save_notification(&notification(
            &session,
            "notification-expired",
            "旧进度",
            NotificationStatus::Running,
            false,
            NOW_MS - 100,
            Some(NOW_MS - 1),
        ))
        .expect("过期通知");
    store
        .save_notification(&notification(
            &session,
            "notification-live",
            "当前进度",
            NotificationStatus::Running,
            false,
            NOW_MS,
            None,
        ))
        .expect("有效通知");
    assert_eq!(
        store
            .list_notifications(&session, 50, NOW_MS)
            .expect("列表")
            .len(),
        1,
        "过期通知不得出现在列表里"
    );

    store
        .dismiss_notification(
            &session,
            &InteractionId::new("notification-live").expect("通知 ID"),
            NOW_MS,
        )
        .expect("撤回");
    assert!(
        store
            .list_notifications(&session, 50, NOW_MS)
            .expect("列表")
            .is_empty(),
        "撤回后列表应为空"
    );
    // 撤回幂等：再次撤回不报错。
    store
        .dismiss_notification(
            &session,
            &InteractionId::new("notification-live").expect("通知 ID"),
            NOW_MS,
        )
        .expect("重复撤回应幂等");
}

#[test]
fn saved_notification_survives_round_trip_with_new_columns() {
    let (store, _directory) = store();
    let session = test_session("session-notification-round-trip");
    let mut record = notification(
        &session,
        "notification-round-trip",
        "磁盘已替换",
        NotificationStatus::Warning,
        true,
        NOW_MS,
        Some(NOW_MS + 60_000),
    );
    record.payload = Some(r#"{"progress":{"current":3,"total":6}}"#.to_owned());
    store.save_notification(&record).expect("保存通知");

    let stored = store
        .get_interaction(&InteractionId::new("notification-round-trip").expect("通知 ID"))
        .expect("读取")
        .expect("存在");
    assert_eq!(stored.kind, InteractionKind::Notification);
    assert_eq!(stored.title.as_deref(), Some("Codex 进度"));
    assert_eq!(stored.icon.as_deref(), Some("tool/codex"));
    assert_eq!(stored.correlation_key.as_deref(), Some("task:1"));
    assert!(stored.wake);
    assert_eq!(stored.expires_at_ms, Some(NOW_MS + 60_000));
    assert_eq!(
        stored.payload.as_deref(),
        Some(r#"{"progress":{"current":3,"total":6}}"#)
    );
}

#[test]
fn same_notification_id_in_another_session_conflicts_instead_of_overwriting() {
    let (store, _directory) = store();
    let first = test_session("session-notification-a");
    let second = test_session("session-notification-b");
    store
        .save_notification(&notification(
            &first,
            "shared-id",
            "会话 A 的通知",
            NotificationStatus::Info,
            false,
            NOW_MS,
            None,
        ))
        .expect("首会话保存");

    let error = store
        .save_notification(&notification(
            &second,
            "shared-id",
            "会话 B 的通知",
            NotificationStatus::Info,
            false,
            NOW_MS,
            None,
        ))
        .expect_err("跨会话同 id 必须报冲突");
    assert!(matches!(error, InteractionStoreError::Conflict(_)));

    // 冲突不能留下半个覆盖：原会话内容与归属保持不变。
    let stored = store
        .get_interaction(&InteractionId::new("shared-id").expect("通知 ID"))
        .expect("读取")
        .expect("存在");
    assert_eq!(stored.session_id, first);
    assert_eq!(stored.content, "会话 A 的通知");
}

//! 通知差分流的载荷投影：字段名与端侧契约一致，进度与链接原样透传。

use axon_domain::{
    AudienceContext, AudienceKind, DaemonSessionId, DisclosurePolicy, InteractionId,
    InteractionKind, InteractionRecord, InteractionSource, NotificationStatus, ReplyRoute,
    ScopeRef,
};

use std::sync::{Arc, Mutex};

use super::notification_payload;
use super::{NOTIFICATION_EVENT, SessionNotificationsStream};
use axon_session::NotificationStore;

use super::super::gateway_kernel::GatewayEventStream;

fn notification(
    session_id: &DaemonSessionId,
    notification_id: &str,
    correlation_key: Option<&str>,
    payload: Option<String>,
) -> InteractionRecord {
    let mut record = InteractionRecord::new(
        session_id.clone(),
        InteractionId::new(notification_id).expect("通知 ID"),
        InteractionSource::new("cli-delegation", format!("notification:{notification_id}"))
            .expect("来源"),
        ScopeRef::workspace("workspace-test").expect("作用域"),
        AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
        ReplyRoute::new("cli-delegation", session_id.as_str()).expect("路由"),
        "编译完成",
        1_800_000_000_000,
    )
    .expect("通知记录");
    record.kind = InteractionKind::Notification;
    record.title = Some("Codex 进度".to_owned());
    record.notify_status = Some(NotificationStatus::Success);
    record.icon = Some("tool/codex".to_owned());
    record.wake = false;
    record.correlation_key = correlation_key.map(str::to_owned);
    record.payload = payload;
    record
}

#[test]
fn payload_matches_client_contract_with_progress_and_links() {
    let session = DaemonSessionId::new("session-notification").expect("会话");
    let record = notification(
        &session,
        "notify-1",
        Some("task:1"),
        Some(
            serde_json::json!({
                "progress": { "current": 3, "total": 10, "label": "编译" },
                "links": [{ "label": "日志", "href": "https://example.test/log" }],
            })
            .to_string(),
        ),
    );
    let value: serde_json::Value =
        serde_json::from_str(&notification_payload(&record)).expect("载荷 JSON");
    assert_eq!(value["notificationId"], "notify-1");
    assert_eq!(value["kind"], "notification");
    assert_eq!(value["title"], "Codex 进度");
    assert_eq!(value["summary"], "编译完成");
    assert_eq!(value["status"], "success");
    assert_eq!(value["icon"], "tool/codex");
    assert_eq!(value["wake"], false);
    assert_eq!(value["correlationKey"], "task:1");
    assert_eq!(value["progress"]["current"], 3);
    assert_eq!(value["links"][0]["label"], "日志");
}

#[test]
fn payload_without_payload_keeps_empty_links_and_no_progress() {
    let session = DaemonSessionId::new("session-notification").expect("会话");
    let record = notification(&session, "notify-2", None, None);
    let value: serde_json::Value =
        serde_json::from_str(&notification_payload(&record)).expect("载荷 JSON");
    assert_eq!(value["links"], serde_json::json!([]));
    assert!(value.get("progress").is_none());
    assert!(value.get("correlationKey").is_none());
}

/// 只读替身：`list_notifications` 按存储的倒序返回，与真实仓库口径一致。
#[derive(Clone, Default)]
struct FakeNotifications {
    rows: Arc<Mutex<Vec<InteractionRecord>>>,
}

impl NotificationStore for FakeNotifications {
    fn save_notification(
        &self,
        _notification: &InteractionRecord,
    ) -> Result<axon_session::InteractionAppendReceipt, axon_session::InteractionStoreError> {
        unimplemented!("只读替身不写入")
    }

    fn list_notifications(
        &self,
        _session_id: &DaemonSessionId,
        _limit: u32,
        _now_ms: u64,
    ) -> Result<Vec<InteractionRecord>, axon_session::InteractionStoreError> {
        Ok(self.rows.lock().expect("替身锁").clone())
    }

    fn dismiss_notification(
        &self,
        _session_id: &DaemonSessionId,
        _notification_id: &InteractionId,
        _now_ms: u64,
    ) -> Result<(), axon_session::InteractionStoreError> {
        unimplemented!("只读替身不撤回")
    }
}

#[test]
fn pushes_notifications_in_ascending_arrival_order() {
    let session = DaemonSessionId::new("session-notification").expect("会话");
    // 仓库按到达时间倒序返回；流必须反着推，端侧才不会被旧载荷覆盖。
    let mut pushed = vec![
        notification(&session, "notify-a", None, None),
        notification(&session, "notify-b", None, None),
        notification(&session, "notify-c", None, None),
    ];
    for (index, row) in pushed.iter_mut().enumerate() {
        row.received_at_ms = 1_800_000_000_000 + (index as u64) * 1_000;
    }
    // 倒序：最新在前。
    pushed.reverse();
    let store = FakeNotifications {
        rows: Arc::new(Mutex::new(pushed)),
    };
    let mut stream = SessionNotificationsStream::new(store, session).expect("建流");
    let mut seen: Vec<String> = Vec::new();
    while seen.len() < 3 {
        let event = stream
            .recv_timeout(std::time::Duration::from_millis(50))
            .expect("读事件")
            .expect("应有三条通知");
        assert_eq!(event.event_type, NOTIFICATION_EVENT);
        let value: serde_json::Value = serde_json::from_str(&event.payload_json).expect("载荷");
        seen.push(value["notificationId"].as_str().expect("标识").to_owned());
    }
    assert_eq!(seen, ["notify-a", "notify-b", "notify-c"]);
}

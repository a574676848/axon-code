//! 通知应用服务：落库、wire 发布、唤醒回合与网关错误映射。

use super::*;
use axon_domain::{ConsumerCursor, RuntimeHostId};
use axon_session::{
    NewSessionRequest, SessionEventRecord, SessionKind, SessionTrustScope, SqliteRuntimeStore,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const NOW_MS: u64 = 1_800_000_000_000;
const SESSION_ID: &str = "session-notify-service";
const WORKSPACE_ID: &str = "workspace-notify-service";

#[derive(Clone, Copy)]
struct FixedClock(u64);

impl RuntimeClock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Default)]
struct RecordingPublisher(Arc<AtomicUsize>);

impl EventPublisher for RecordingPublisher {
    fn publish(&self, _event: &SessionEventRecord, _cursor: &ConsumerCursor) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct Fixture {
    store: SqliteRuntimeStore,
    _directory: axon_test_support::TestTempDir,
    service: GatewayNotificationService<SqliteRuntimeStore, RecordingPublisher, FixedClock>,
    session_id: DaemonSessionId,
}

fn fixture() -> Fixture {
    let directory = axon_test_support::test_temp_dir();
    let store = SqliteRuntimeStore::new(directory.path().join("runtime.sqlite3"));
    let session_id = DaemonSessionId::new(SESSION_ID).expect("会话 ID");
    store
        .create_session_with(&NewSessionRequest {
            session_id: session_id.clone(),
            kind: SessionKind::Primary,
            trust_scope: SessionTrustScope::Private,
            workspace_id: Some(WORKSPACE_ID.to_owned()),
            root_session_id: None,
            agent_path: None,
            goal_id: None,
            execution_id: None,
            cwd: directory.path().display().to_string(),
            now_ms: NOW_MS,
        })
        .expect("创建会话");
    let host = store
        .claim_host(
            &RuntimeHostId::new("notification-test-host").expect("Host ID"),
            std::process::id(),
            None,
            NOW_MS,
            60_000,
        )
        .expect("领取 Host");
    let service = GatewayNotificationService::new(
        store.clone(),
        RecordingPublisher::default(),
        FixedClock(NOW_MS),
        Arc::new(EventStreamBridge::new()),
        host,
        None,
    );
    Fixture {
        store,
        _directory: directory,
        service,
        session_id,
    }
}

fn submission(
    session_id: &str,
    notification_id: &str,
    summary: &str,
    wake: bool,
    expires_at_ms: Option<u64>,
) -> NotificationSubmission {
    NotificationSubmission {
        session_id: session_id.to_owned(),
        workspace_id: String::new(),
        source: NotificationSource {
            channel: "cli-delegation".to_owned(),
            tool: Some("codex".to_owned()),
            task_id: Some("task-1".to_owned()),
        },
        event: WireNotificationEvent {
            notification_id: notification_id.to_owned(),
            kind: WIRE_NOTIFICATION_KIND_NOTIFICATION.to_owned(),
            title: "Codex 进度".to_owned(),
            summary: summary.to_owned(),
            status: "running".to_owned(),
            icon: "tool/codex".to_owned(),
            wake,
            at_ms: i64::try_from(NOW_MS).expect("时间"),
            correlation_key: Some("task:1".to_owned()),
            progress: Some(WireNotificationProgress {
                current: 3,
                total: Some(6),
                label: Some("替换版本目录".to_owned()),
            }),
            links: vec![WireNotificationLink {
                label: "安装日志".to_owned(),
                href: "file:///tmp/build.log".to_owned(),
            }],
        },
        expires_at_ms,
    }
}

#[test]
fn passive_notification_is_persisted_and_published_without_a_turn() {
    let fixture = fixture();
    fixture
        .service
        .submit_notification(submission(
            SESSION_ID,
            "notify-passive",
            "编译完成",
            false,
            None,
        ))
        .expect("提交通知");

    let listed = fixture
        .service
        .list_notifications(SESSION_ID, 50)
        .expect("列表");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].event.notification_id, "notify-passive");
    assert_eq!(listed[0].source.tool.as_deref(), Some("codex"));
    assert_eq!(
        listed[0].event.progress.as_ref().map(|p| p.current),
        Some(3)
    );
    assert_eq!(listed[0].event.links.len(), 1);

    assert!(
        fixture
            .store
            .claim_processing(10, NOW_MS, 60_000)
            .expect("领取队列")
            .is_empty(),
        "passive 通知不得创建 turn"
    );
    let events = fixture
        .store
        .replay_events(&fixture.session_id, 0, 10)
        .expect("读取事件");
    assert_eq!(events.len(), 1, "通知必须发布一条 wire 事件");
    let payload: serde_json::Value =
        serde_json::from_str(&events[0].payload_json).expect("wire 载荷");
    assert_eq!(payload["kind"]["type"], "notification");
    assert_eq!(payload["interactionId"], "notify-passive");
}

#[test]
fn wake_notification_derives_an_independent_system_turn() {
    let fixture = fixture();
    fixture
        .service
        .submit_notification(submission(
            SESSION_ID,
            "notify-wake",
            "请继续处理",
            true,
            None,
        ))
        .expect("提交通知");

    let leases = fixture
        .store
        .claim_processing(10, NOW_MS, 60_000)
        .expect("领取队列");
    assert_eq!(leases.len(), 1, "wake=true 必须派生一轮可领取的回合");
    let wake = &leases[0].interaction;
    assert_eq!(wake.kind, InteractionKind::UserInput);
    assert!(
        wake.source
            .source_message_id()
            .starts_with(NOTIFICATION_WAKE_SOURCE_PREFIX),
        "唤醒回合必须以系统前缀标注来源"
    );
    assert!(wake.content.contains("系统通知"));
}

#[test]
fn repeated_notification_updates_in_place_and_dismiss_hides_it() {
    let fixture = fixture();
    fixture
        .service
        .submit_notification(submission(SESSION_ID, "notify-update", "开始", false, None))
        .expect("首次提交");
    let mut update = submission(SESSION_ID, "notify-update", "完成", false, None);
    update.event.status = "success".to_owned();
    fixture
        .service
        .submit_notification(update)
        .expect("覆盖提交");

    let listed = fixture
        .service
        .list_notifications(SESSION_ID, 50)
        .expect("列表");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].event.summary, "完成");
    assert_eq!(listed[0].event.status, "success");

    fixture
        .service
        .dismiss_notification(SESSION_ID, "notify-update")
        .expect("撤回");
    assert!(
        fixture
            .service
            .list_notifications(SESSION_ID, 50)
            .expect("列表")
            .is_empty(),
        "撤回后不得再出现在列表里"
    );
    fixture
        .service
        .dismiss_notification(SESSION_ID, "notify-update")
        .expect("重复撤回应幂等");
}

#[test]
fn rejects_missing_session_workspace_mismatch_and_expired_events() {
    let fixture = fixture();
    assert_eq!(
        fixture.service.submit_notification(submission(
            "missing-session",
            "notify-x",
            "x",
            false,
            None
        )),
        Err(NotificationBackendError::SessionMissing)
    );

    let mut mismatch = submission(SESSION_ID, "notify-workspace", "x", false, None);
    mismatch.workspace_id = "workspace-other".to_owned();
    assert_eq!(
        fixture.service.submit_notification(mismatch),
        Err(NotificationBackendError::WorkspaceMismatch)
    );

    assert_eq!(
        fixture.service.submit_notification(submission(
            SESSION_ID,
            "notify-expired",
            "x",
            false,
            Some(NOW_MS - 1)
        )),
        Err(NotificationBackendError::EventExpired)
    );
}

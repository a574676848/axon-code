//! 通知应用服务：durable 写入、wire 发布与唤醒回合。
//!
//! 传输层只做协议校验与限流；本模块负责把一条已校验的通知变成
//! 1. 一行 `inbox` 通知记录（只展示，不进入主 turn 领取队列）；
//! 2. 一条 `wire_event`（与回合事件同一条会话事件流，端侧直接投影）；
//! 3. 当 `wake=true` 时，一条以 `notification-wake:` 为来源的独立唤醒回合。
//!
//! 三条事实都经既有存储与发布端口，不新开存储、不复制订阅扇出。

use std::sync::Arc;

use axon_crypto::sha256_hex;
use axon_domain::{
    AudienceContext, AudienceKind, DaemonSessionId, DisclosurePolicy, InteractionId,
    InteractionKind, InteractionRecord, InteractionSource, MAX_INTERACTION_CONTENT_LENGTH,
    MAX_NOTIFICATION_CORRELATION_KEY_CHARS, MAX_NOTIFICATION_TITLE_CHARS,
    NOTIFICATION_WAKE_SOURCE_PREFIX, NotificationStatus, ReplyRoute, SYSTEM_SOURCE_CHANNEL,
    ScopeRef,
};
use axon_protocol::wire::{
    WIRE_NOTIFICATION_KIND_NOTIFICATION, WIRE_NOTIFICATION_KIND_SYSTEM_NOTICE, WireCorrelationId,
    WireEventEnvelope, WireEventKind, WireNotificationEvent, WireNotificationLink,
    WireNotificationProgress, WireSchemaVersion, WireSessionRef, wire_notification_icon_is_valid,
    wire_notification_kind_is_valid, wire_notification_status_is_valid,
};
use axon_session::{
    DaemonHostRecord, EventLogStore, InteractionStore, NotificationStore, RuntimeStore,
    RuntimeStoreError, SessionRuntimeRecord,
};
use axon_session_runtime::{EventPublisher, RuntimeClock, wire_event_to_runtime_event};

use crate::application::egress_bridge::CommittedEventEgress;
use crate::application::event_stream_bridge::EventStreamBridge;
use crate::infrastructure::gateway_http::{
    GatewayNotificationBackend, NotificationBackendError, NotificationListItem, NotificationSource,
    NotificationSubmission,
};

/// 通知写入的会话事件类型。
const WIRE_EVENT_TYPE: &str = "wire_event";

/// 通知列表项回读时的内部载荷。
///
/// 只存展示所需的三块扩展信息：来源（tool/task 用于端侧图标与来源标注）、进度与链接。
/// 其余字段已经是 `inbox` 的独立列，不再重复序列化。
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredNotificationPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<NotificationSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<WireNotificationProgress>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<WireNotificationLink>,
}

/// 通知应用服务。
pub struct GatewayNotificationService<S, P, C> {
    store: S,
    publisher: P,
    clock: C,
    stream_bridge: Arc<EventStreamBridge>,
    host: DaemonHostRecord,
    /// 唤醒回合落库后的即时领取提示；未装配时等下一次调度 tick。
    wake_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<S, P, C> GatewayNotificationService<S, P, C> {
    /// 装配通知服务。
    ///
    /// `host` 必须是当前进程已启动的 Host 记录：通知的 wire 事件与会话事件共用同一道
    /// 代际围栏，宿主尚未启动时创建服务会在第一次提交被围栏拒绝。
    #[must_use]
    pub fn new(
        store: S,
        publisher: P,
        clock: C,
        stream_bridge: Arc<EventStreamBridge>,
        host: DaemonHostRecord,
        wake_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self {
            store,
            publisher,
            clock,
            stream_bridge,
            host,
            wake_hook,
        }
    }
}

impl<S, P, C> GatewayNotificationBackend for GatewayNotificationService<S, P, C>
where
    S: RuntimeStore + InteractionStore + NotificationStore + EventLogStore + Send + Sync,
    P: EventPublisher + Send + Sync,
    C: RuntimeClock + Send + Sync,
{
    fn submit_notification(
        &self,
        submission: NotificationSubmission,
    ) -> Result<(), NotificationBackendError> {
        let now_ms = self.clock.now_ms();
        let session_id = parse_session_id(&submission.session_id)?;
        let session = self.session(&session_id)?;
        let workspace_id = verify_workspace(&session, &submission.workspace_id)?;
        if submission
            .expires_at_ms
            .is_some_and(|expires| expires <= now_ms)
        {
            return Err(NotificationBackendError::EventExpired);
        }
        let record = build_notification_record(&submission, &session_id, workspace_id, now_ms)?;
        self.store
            .save_notification(&record)
            .map_err(notification_store_error)?;
        self.publish_wire_event(&record, &submission.event, now_ms)?;
        if record.wake {
            self.wake_turn(&record)?;
        }
        Ok(())
    }

    fn list_notifications(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<Vec<NotificationListItem>, NotificationBackendError> {
        let session_id = parse_session_id(session_id)?;
        let session = self.session(&session_id)?;
        let workspace_id = session.workspace_id.clone().unwrap_or_default();
        let now_ms = self.clock.now_ms();
        let records = self
            .store
            .list_notifications(&session_id, limit, now_ms)
            .map_err(notification_store_error)?;
        records
            .into_iter()
            .map(|record| notification_list_item(record, &workspace_id))
            .collect()
    }

    fn dismiss_notification(
        &self,
        session_id: &str,
        notification_id: &str,
    ) -> Result<(), NotificationBackendError> {
        let session_id = parse_session_id(session_id)?;
        let _session = self.session(&session_id)?;
        let notification_id = InteractionId::new(notification_id)
            .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
        self.store
            .dismiss_notification(&session_id, &notification_id, self.clock.now_ms())
            .map_err(notification_store_error)
    }
}

impl<S, P, C> GatewayNotificationService<S, P, C>
where
    S: RuntimeStore + InteractionStore + NotificationStore + EventLogStore + Send + Sync,
    P: EventPublisher + Send + Sync,
    C: RuntimeClock,
{
    fn session(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<SessionRuntimeRecord, NotificationBackendError> {
        self.store
            .get_session(session_id)
            .map_err(|error| match error {
                RuntimeStoreError::NotFound(_) => NotificationBackendError::SessionMissing,
                other => NotificationBackendError::Unavailable(other.to_string()),
            })
    }

    /// 把通知写成会话事件流里的 `wire_event`。
    ///
    /// 事件带通知自己的 Interaction 归属，端侧按会话订阅即可收到；它不属于任何
    /// 用户回合，因此不会改变主 turn 的事件视图。
    fn publish_wire_event(
        &self,
        record: &InteractionRecord,
        event: &WireNotificationEvent,
        now_ms: u64,
    ) -> Result<(), NotificationBackendError> {
        let envelope = WireEventEnvelope {
            schema_version: WireSchemaVersion::default(),
            event_id: WireCorrelationId(format!("notification:{}", record.interaction_id.as_str())),
            correlation_id: WireCorrelationId(record.interaction_id.as_str().to_owned()),
            session: WireSessionRef {
                session_id: record.session_id.as_str().to_owned(),
                run_id: None,
                parent_session_id: None,
            },
            sequence: 0,
            recorded_at_ms: event.at_ms,
            kind: WireEventKind::Notification(event.clone()),
        };
        let runtime = wire_event_to_runtime_event(&envelope)
            .map_err(NotificationBackendError::Unavailable)?;
        let payload_json =
            annotate_interaction_id(&runtime.payload_json, &record.interaction_id)
                .map_err(|error| NotificationBackendError::Unavailable(error.to_string()))?;
        let events = [(WIRE_EVENT_TYPE.to_owned(), payload_json)];
        let persisted = self
            .store
            .append_attributed_events(
                &record.session_id,
                &self.host,
                &record.interaction_id,
                &events,
                now_ms,
            )
            .map_err(|error| NotificationBackendError::Unavailable(error.to_string()))?;
        let egress = CommittedEventEgress::new(&self.publisher, self.stream_bridge.as_ref());
        for event in &persisted {
            egress
                .publish_for_interaction(&record.interaction_id, event, &event.cursor())
                .map_err(NotificationBackendError::Unavailable)?;
        }
        Ok(())
    }

    /// `wake=true`：派生一条独立的系统唤醒回合。
    ///
    /// 通知本身永远不被领取（领取队列只消费 `user_input`）。唤醒回合是一条独立的
    /// `user_input` 记录，来源键带 `notification-wake:` 前缀，调度器因此既会像普通输入
    /// 一样领取它，又能把它识别为系统生成、不允许并入用户正在进行的回合。
    fn wake_turn(&self, record: &InteractionRecord) -> Result<(), NotificationBackendError> {
        let wake = build_wake_interaction(record)?;
        match self.store.append(&wake) {
            Ok(_) => {}
            // 重复上报同一个通知时唤醒回合已存在：按幂等处理，不重复派生。
            Err(axon_session::InteractionStoreError::Conflict(_)) => {}
            Err(error) => {
                return Err(NotificationBackendError::Unavailable(format!(
                    "唤醒回合写入失败：{error}"
                )));
            }
        }
        if let Some(hook) = self.wake_hook.as_deref() {
            hook();
        }
        Ok(())
    }
}

fn parse_session_id(value: &str) -> Result<DaemonSessionId, NotificationBackendError> {
    DaemonSessionId::new(value)
        .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))
}

/// 校验提交方声明的 Workspace；为空时按会话归属补齐。
fn verify_workspace(
    session: &SessionRuntimeRecord,
    submitted: &str,
) -> Result<String, NotificationBackendError> {
    let submitted = submitted.trim();
    if !submitted.is_empty() && session.workspace_id.as_deref() != Some(submitted) {
        return Err(NotificationBackendError::WorkspaceMismatch);
    }
    Ok(session.workspace_id.clone().unwrap_or_default())
}

fn build_notification_record(
    submission: &NotificationSubmission,
    session_id: &DaemonSessionId,
    workspace_id: String,
    _now_ms: u64,
) -> Result<InteractionRecord, NotificationBackendError> {
    let event = &submission.event;
    let interaction_id = InteractionId::new(event.notification_id.clone())
        .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
    let title = validate_title(&event.title)?;
    let summary = validate_summary(&event.summary)?;
    let status = NotificationStatus::from_token(&event.status).ok_or_else(|| {
        NotificationBackendError::InvalidEvent(format!("不支持的通知状态：{}", event.status))
    })?;
    if !wire_notification_kind_is_valid(&event.kind) {
        return Err(NotificationBackendError::InvalidEvent(format!(
            "不支持的通知种类：{}",
            event.kind
        )));
    }
    if !wire_notification_status_is_valid(&event.status)
        || !wire_notification_icon_is_valid(&event.icon)
    {
        return Err(NotificationBackendError::InvalidEvent(
            "通知状态或图标不在协议枚举内".to_owned(),
        ));
    }
    let kind = match event.kind.as_str() {
        WIRE_NOTIFICATION_KIND_NOTIFICATION => InteractionKind::Notification,
        WIRE_NOTIFICATION_KIND_SYSTEM_NOTICE => InteractionKind::SystemNotice,
        _ => unreachable!("通知种类已在上方校验"),
    };
    // 系统提示只做展示，不派生唤醒回合。
    if kind == InteractionKind::SystemNotice && event.wake {
        return Err(NotificationBackendError::InvalidEvent(
            "系统提示不得唤醒回合".to_owned(),
        ));
    }
    if event.at_ms <= 0 {
        return Err(NotificationBackendError::InvalidEvent(
            "通知时间必须为正".to_owned(),
        ));
    }
    let correlation_key = event
        .correlation_key
        .as_deref()
        .map(|value| {
            let value = value.trim();
            if value.chars().count() > MAX_NOTIFICATION_CORRELATION_KEY_CHARS {
                return Err(NotificationBackendError::InvalidEvent(
                    "聚合键超过长度上限".to_owned(),
                ));
            }
            Ok(value.to_owned())
        })
        .transpose()?
        .filter(|value| !value.is_empty());
    let scope = if workspace_id.is_empty() {
        ScopeRef::Global
    } else {
        ScopeRef::workspace(workspace_id)
            .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?
    };
    let source = InteractionSource::new(
        submission.source.channel.clone(),
        format!(
            "notification:{}",
            notification_source_key(session_id.as_str(), &event.notification_id)
        ),
    )
    .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
    let reply_route = ReplyRoute::new(submission.source.channel.clone(), session_id.as_str())
        .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
    let payload = StoredNotificationPayload {
        source: Some(submission.source.clone()),
        progress: event.progress.clone(),
        links: event.links.clone(),
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|error| NotificationBackendError::Unavailable(error.to_string()))?;
    let mut record = InteractionRecord::new(
        session_id.clone(),
        interaction_id,
        source,
        scope,
        AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
        reply_route,
        summary,
        u64::try_from(event.at_ms)
            .map_err(|_| NotificationBackendError::InvalidEvent("通知时间超出范围".to_owned()))?,
    )
    .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
    record.kind = kind;
    record.title = Some(title);
    record.notify_status = Some(status);
    record.icon = Some(event.icon.clone());
    record.wake = event.wake;
    record.correlation_key = correlation_key;
    record.expires_at_ms = submission.expires_at_ms;
    record.payload = Some(payload_json);
    Ok(record)
}

fn validate_title(title: &str) -> Result<String, NotificationBackendError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(NotificationBackendError::InvalidEvent(
            "通知标题不能为空".to_owned(),
        ));
    }
    if title.chars().count() > MAX_NOTIFICATION_TITLE_CHARS {
        return Err(NotificationBackendError::InvalidEvent(
            "通知标题超过长度上限".to_owned(),
        ));
    }
    Ok(title.to_owned())
}

fn validate_summary(summary: &str) -> Result<String, NotificationBackendError> {
    let summary = summary.trim();
    if summary.is_empty() {
        return Err(NotificationBackendError::InvalidEvent(
            "通知摘要不能为空".to_owned(),
        ));
    }
    if summary.chars().count() > MAX_INTERACTION_CONTENT_LENGTH {
        return Err(NotificationBackendError::InvalidEvent(
            "通知摘要超过长度上限".to_owned(),
        ));
    }
    Ok(summary.to_owned())
}

/// 构造唤醒回合：独立成轮、来源可识别、内容明确标注为系统通知。
fn build_wake_interaction(
    notification: &InteractionRecord,
) -> Result<InteractionRecord, NotificationBackendError> {
    let notification_id = notification.interaction_id.as_str();
    // 唤醒阶身份按会话命名空间隔离：两个会话用同一个 notificationId 时不会互相吞掉。
    let digest =
        sha256_hex(format!("{}:{}", notification.session_id.as_str(), notification_id).as_bytes());
    let source = InteractionSource::new(
        SYSTEM_SOURCE_CHANNEL,
        format!("{NOTIFICATION_WAKE_SOURCE_PREFIX}{digest}"),
    )
    .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
    let interaction_id = InteractionId::new(format!("notification-wake-{digest}"))
        .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
    let title = notification.title.as_deref().unwrap_or("通知");
    let content = wake_content(title, &notification.content);
    let mut wake = InteractionRecord::new(
        notification.session_id.clone(),
        interaction_id,
        source,
        notification.scope.clone(),
        notification.audience.clone(),
        notification.reply_route.clone(),
        content,
        notification.received_at_ms,
    )
    .map_err(|error| NotificationBackendError::InvalidEvent(error.to_string()))?;
    wake.kind = InteractionKind::UserInput;
    wake.wake = true;
    Ok(wake)
}

/// 唤醒回合正文：保留来源标注与摘要，并夹在 Interaction 内容上限内。
fn wake_content(title: &str, summary: &str) -> String {
    let mut content = format!("系统通知：{title}\n{summary}");
    if content.chars().count() > MAX_INTERACTION_CONTENT_LENGTH {
        content = content
            .chars()
            .take(MAX_INTERACTION_CONTENT_LENGTH)
            .collect();
    }
    content
}

fn notification_list_item(
    record: InteractionRecord,
    session_workspace_id: &str,
) -> Result<NotificationListItem, NotificationBackendError> {
    let payload = record
        .payload
        .as_deref()
        .and_then(|raw| serde_json::from_str::<StoredNotificationPayload>(raw).ok())
        .unwrap_or_default();
    let source = payload.source.unwrap_or_else(|| NotificationSource {
        channel: record.source.channel().to_owned(),
        tool: None,
        task_id: None,
    });
    let event = WireNotificationEvent {
        notification_id: record.interaction_id.as_str().to_owned(),
        kind: record.kind.as_str().to_owned(),
        title: record.title.unwrap_or_else(|| "通知".to_owned()),
        summary: record.content,
        status: record
            .notify_status
            .unwrap_or(NotificationStatus::Info)
            .as_str()
            .to_owned(),
        icon: record.icon.unwrap_or_else(|| "info".to_owned()),
        wake: record.wake,
        at_ms: i64::try_from(record.received_at_ms).unwrap_or(i64::MAX),
        correlation_key: record.correlation_key,
        progress: payload.progress,
        links: payload.links,
    };
    Ok(NotificationListItem {
        session_id: record.session_id.as_str().to_owned(),
        workspace_id: session_workspace_id.to_owned(),
        source,
        expires_at_ms: record.expires_at_ms,
        event,
    })
}

fn notification_store_error(
    error: axon_session::InteractionStoreError,
) -> NotificationBackendError {
    match error {
        // 通知标识被其他会话占用：这是冲突而不是“后端暂不可用”，必须让调用方看见。
        axon_session::InteractionStoreError::Conflict(message) => {
            NotificationBackendError::InvalidEvent(format!("通知标识已被其他会话占用：{message}"))
        }
        other => NotificationBackendError::Unavailable(format!("通知持久化失败：{other}")),
    }
}

/// 在 wire 载荷顶层标注交互标识；端侧按同一字段把通知落到对应会话视图。
fn annotate_interaction_id(
    payload_json: &str,
    interaction_id: &InteractionId,
) -> Result<String, String> {
    let mut value: serde_json::Value =
        serde_json::from_str(payload_json).map_err(|error| error.to_string())?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "interactionId".to_owned(),
            serde_json::Value::String(interaction_id.as_str().to_owned()),
        );
    }
    serde_json::to_string(&value).map_err(|error| error.to_string())
}

/// 通知来源键：按会话命名空间隔离，同一 notificationId 在两个会话里是两条事实。
fn notification_source_key(session_id: &str, notification_id: &str) -> String {
    sha256_hex(format!("{session_id}:{notification_id}").as_bytes())
}

#[cfg(test)]
#[path = "notification_service_tests.rs"]
mod tests;

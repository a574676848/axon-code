//! Daemon 应用服务。

mod daemon_host;
mod daemon_host_event_subscription;
pub(super) mod egress_bridge;
pub(super) mod event_stream_bridge;
mod event_stream_bridge_live_status;
mod event_stream_bridge_notifications;
mod event_stream_bridge_subscribers;
mod event_stream_bridge_telemetry;
mod external_event_ingress;
mod interaction_ingress;
/// 通知的 durable 写入、wire 发布与唤醒回合。
mod notification_service;
mod primary_turn_service;
mod primary_turn_sessions;
mod primary_turn_worker_pool;
mod scheduler_service;
mod session_registry;
/// 静默轮次的判死与显式收口。
pub mod silent_turn_settlement;

/// 外部事件来源消息键的前缀：表达「这一轮来自外部事件」的来源出处，不参与会话身份。
pub(crate) const EXTERNAL_EVENT_SOURCE_PREFIX: &str = "external:";

pub use daemon_host::{
    DaemonHost, DaemonHostError, GatewayHostDependencies, HostTickReport, PRIMARY_TURN_ACTION_KIND,
    SessionAttachSnapshot, primary_session_id_for_interaction, queued_action,
};
pub use event_stream_bridge::{
    EventStreamBridge, EventStreamSubscription, SessionEventObserver, StreamEvent,
    StreamNotification,
};
pub use event_stream_bridge_telemetry::EventStreamBridgeTelemetrySnapshot;
pub use external_event_ingress::{
    DEFAULT_EXTERNAL_EVENT_MAX_CLOCK_SKEW_MS, ExternalEventEnvelope, ExternalEventIngress,
    ExternalEventIngressError, MAX_EXTERNAL_EVENT_CORRELATION_KEY_LENGTH,
    MAX_EXTERNAL_EVENT_ID_LENGTH, MAX_EXTERNAL_EVENT_TITLE_LENGTH,
};
pub use interaction_ingress::{
    ActiveTurnSteerSink, InteractionDelivery, InteractionIngressPolicy,
    InteractionIngressPolicyError, InteractionIngressReceipt, NoActiveTurnSteerSink,
    PrimaryTurnIngress,
};
pub use notification_service::GatewayNotificationService;
pub use primary_turn_service::{
    LeaseLostHook, PrimaryTurnErrorLayer, PrimaryTurnFailure, PrimaryTurnRequest,
    PrimaryTurnRunner, PrimaryTurnRunnerError, PrimaryTurnService, PrimaryTurnServiceError,
    PrimaryTurnTickReport,
};
pub use scheduler_service::{SchedulerError, SchedulerService, SchedulerTickReport};
pub use session_registry::SessionRegistry;
pub use silent_turn_settlement::{
    SettleSilentTurnReceipt, SettleSilentTurnRequest, SilentTurnBatchReport,
    SilentTurnSettlementOutcome, SilentTurnSettlementService,
};

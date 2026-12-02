//! 移动端后台离线系统推送分发器。
//!
//! 实现 [`SessionEventObserver`] 挂载到 `EventStreamBridge`：当会话有活跃实时订阅者时
//! 自动抑制系统推送；无活跃订阅者时，通过有界异步队列向已登记设备投递脱敏通知
//! （APNs/FCM 经 `axon-push-relay`，UnifiedPush 与 HMAC-SHA256 Webhook 由本机直投）。

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axon_session::SessionEventRecord;
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;

use crate::application::SessionEventObserver;

#[path = "mobile_push_events.rs"]
mod events;

use events::{PushNoticeCandidate, extract_push_candidate, format_notice_body};

use super::mobile_push_store::{
    MobilePushDeviceRecord, MobilePushStore, PushPrivacyMode, PushProvider,
};

const DEDUP_CAPACITY: usize = 1024;
const WORKER_QUEUE_CAPACITY: usize = 256;
const HTTP_DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);

/// `MobilePushDispatcher` 运行配置。
#[derive(Debug, Clone)]
pub struct MobilePushDispatcherConfig {
    /// 是否启用事件流触发的离线推送。
    pub enabled: bool,
    /// 可选 `axon-push-relay` HTTP 地址（APNs/FCM 设备必选）。
    pub relay_url: String,
    /// 可选 `axon-push-relay` Bearer 鉴权令牌。
    pub relay_token: Option<String>,
    /// 全局默认通知隐私模式。
    pub default_privacy_mode: PushPrivacyMode,
}

impl Default for MobilePushDispatcherConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: String::new(),
            relay_token: None,
            default_privacy_mode: PushPrivacyMode::Redacted,
        }
    }
}

/// 单台设备的测试或即时推送结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushDeliveryOutcome {
    /// 目标设备 ID。
    pub device_id: String,
    /// 推送通道名。
    pub provider: String,
    /// 是否投递成功。
    pub ok: bool,
    /// 下游 HTTP 状态码（网络未达时为 `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// 失败说明（成功时为 `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Default)]
struct NoticeDedupRing {
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl NoticeDedupRing {
    fn accept_if_new(&mut self, notice_id: &str) -> bool {
        if notice_id.is_empty() || self.seen.contains(notice_id) {
            return false;
        }
        if self.order.len() >= DEDUP_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.seen.insert(notice_id.to_owned());
        self.order.push_back(notice_id.to_owned());
        true
    }
}

/// Daemon 移动端系统推送分发器。
pub struct MobilePushDispatcher {
    store: Arc<MobilePushStore>,
    config: MobilePushDispatcherConfig,
    agent: ureq::Agent,
    dedup: Mutex<NoticeDedupRing>,
    worker_tx: Mutex<mpsc::SyncSender<PushNoticeCandidate>>,
}

impl MobilePushDispatcher {
    /// 构造分发器并拉起后台异步投递线程。
    #[must_use]
    pub fn new(store: Arc<MobilePushStore>, config: MobilePushDispatcherConfig) -> Arc<Self> {
        axon_rustls_provider::ensure_rustls_crypto_provider();
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .timeout_global(Some(HTTP_DELIVERY_TIMEOUT))
                .http_status_as_error(false)
                .build(),
        );
        let (tx, rx) = mpsc::sync_channel::<PushNoticeCandidate>(WORKER_QUEUE_CAPACITY);
        let worker_store = Arc::clone(&store);
        let worker_config = config.clone();
        let worker_agent = agent.clone();
        let _ = thread::Builder::new()
            .name("axon-mobile-push-worker".to_owned())
            .spawn(move || {
                while let Ok(candidate) = rx.recv() {
                    let devices = worker_store.list_devices_for_dispatch();
                    for device in devices {
                        let outcome =
                            deliver_to_device(&worker_agent, &worker_config, &device, &candidate);
                        if !outcome.ok {
                            axon_logger::warning(&format!(
                                "[mobile-push] 投递失败 device={} provider={} err={}",
                                outcome.device_id,
                                outcome.provider,
                                outcome.error.as_deref().unwrap_or("unknown")
                            ));
                        }
                    }
                }
            });

        Arc::new(Self {
            store,
            config,
            agent,
            dedup: Mutex::new(NoticeDedupRing::default()),
            worker_tx: Mutex::new(tx),
        })
    }

    /// 返回当前推送总开关状态。
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.config.enabled
    }

    /// 返回全局默认隐私模式。
    #[must_use]
    pub const fn default_privacy_mode(&self) -> PushPrivacyMode {
        self.config.default_privacy_mode
    }

    /// 同步向指定设备集合发送一次测试通知（供 `POST /api/v1/mobile/push/test` 调用）。
    #[must_use]
    pub fn send_test_push(
        &self,
        devices: &[MobilePushDeviceRecord],
        title: Option<&str>,
        body: Option<&str>,
    ) -> (String, Vec<MobilePushDeliveryOutcome>) {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let notice_id = format!("test:{now_ms}");
        let summary_text = body
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("这是一条来自 Axon Daemon 的测试推送通知。")
            .to_owned();
        let resolved_title = title
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("Axon 测试推送")
            .to_owned();
        let candidate = PushNoticeCandidate {
            notice_id: notice_id.clone(),
            kind: "test",
            session_id: "test".to_owned(),
            turn_id: String::new(),
            interaction_id: String::new(),
            deep_link: "axon://session/test".to_owned(),
            title: resolved_title,
            redacted_body: "推送通道连通性测试正常，点击可打开 Axon。",
            summary_raw: summary_text,
        };
        let outcomes = devices
            .iter()
            .map(|device| deliver_to_device(&self.agent, &self.config, device, &candidate))
            .collect();
        (notice_id, outcomes)
    }

    /// 返回关联的设备存储句柄。
    #[must_use]
    pub fn store(&self) -> &Arc<MobilePushStore> {
        &self.store
    }
}

impl SessionEventObserver for MobilePushDispatcher {
    fn on_session_event(&self, event: &SessionEventRecord, active_subscribers: usize) {
        if !self.config.enabled || active_subscribers > 0 {
            return;
        }
        let Some(candidate) = extract_push_candidate(event) else {
            return;
        };
        let is_new = {
            let mut dedup = self
                .dedup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dedup.accept_if_new(&candidate.notice_id)
        };
        if !is_new {
            return;
        }
        if let Ok(tx) = self.worker_tx.lock() {
            let _ = tx.try_send(candidate);
        }
    }
}

fn deliver_to_device(
    agent: &ureq::Agent,
    config: &MobilePushDispatcherConfig,
    device: &MobilePushDeviceRecord,
    candidate: &PushNoticeCandidate,
) -> MobilePushDeliveryOutcome {
    let privacy = device.privacy_mode.unwrap_or(config.default_privacy_mode);
    let title = candidate.title.as_str();
    let body = format_notice_body(privacy, candidate);

    match device.provider {
        PushProvider::Apns | PushProvider::Fcm => {
            deliver_via_relay(agent, config, device, candidate, title, &body, privacy)
        }
        PushProvider::UnifiedPush => {
            deliver_direct_http(agent, device, candidate, title, &body, privacy, false)
        }
        PushProvider::Webhook => {
            deliver_direct_http(agent, device, candidate, title, &body, privacy, true)
        }
    }
}

fn deliver_via_relay(
    agent: &ureq::Agent,
    config: &MobilePushDispatcherConfig,
    device: &MobilePushDeviceRecord,
    candidate: &PushNoticeCandidate,
    title: &str,
    body: &str,
    privacy: PushPrivacyMode,
) -> MobilePushDeliveryOutcome {
    let relay_base = config.relay_url.trim().trim_end_matches('/');
    if relay_base.is_empty() {
        return MobilePushDeliveryOutcome {
            device_id: device.device_id.clone(),
            provider: device.provider.as_str().to_owned(),
            ok: false,
            status: None,
            error: Some("未配置 remote.push.relay_url，无法经中继投递".to_owned()),
        };
    }
    let endpoint = format!("{relay_base}/push/v1/send");
    let payload = json!({
        "notice_id": candidate.notice_id,
        "provider": device.provider.as_str(),
        "token": device.token,
        "title": title,
        "body": body,
        "deep_link": candidate.deep_link,
        "privacy_mode": privacy.as_str(),
        "event": {
            "kind": candidate.kind,
            "session_id": candidate.session_id,
            "turn_id": candidate.turn_id,
            "interaction_id": candidate.interaction_id,
        }
    });
    let payload_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut request = agent
        .post(&endpoint)
        .header("content-type", "application/json");
    if let Some(token) = config
        .relay_token
        .as_deref()
        .map(str::trim)
        .filter(|val| !val.is_empty())
    {
        request = request.header("authorization", &format!("Bearer {token}"));
    }
    execute_post(device, request, &payload_bytes)
}

fn deliver_direct_http(
    agent: &ureq::Agent,
    device: &MobilePushDeviceRecord,
    candidate: &PushNoticeCandidate,
    title: &str,
    body: &str,
    privacy: PushPrivacyMode,
    sign_webhook: bool,
) -> MobilePushDeliveryOutcome {
    let payload = json!({
        "noticeId": candidate.notice_id,
        "kind": candidate.kind,
        "title": title,
        "body": body,
        "deepLink": candidate.deep_link,
        "privacyMode": privacy.as_str(),
        "sessionId": candidate.session_id,
        "turnId": candidate.turn_id,
        "interactionId": candidate.interaction_id,
    });
    let payload_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let mut request = agent
        .post(device.token.trim())
        .header("content-type", "application/json")
        .header("x-axon-notice-id", &candidate.notice_id);
    if sign_webhook
        && let Some(secret) = device
            .webhook_secret
            .as_deref()
            .map(str::trim)
            .filter(|val| !val.is_empty())
    {
        let sig = compute_hmac_sha256_header(secret, &payload_bytes);
        request = request.header("x-axon-signature-256", &sig);
    }
    execute_post(device, request, &payload_bytes)
}

fn execute_post(
    device: &MobilePushDeviceRecord,
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    payload_bytes: &[u8],
) -> MobilePushDeliveryOutcome {
    match request.send(payload_bytes) {
        Ok(response) => {
            let status = response.status().as_u16();
            let ok = (200..300).contains(&status);
            let error = if ok {
                None
            } else {
                let text = response.into_body().read_to_string().unwrap_or_default();
                let snippet: String = text.chars().take(120).collect();
                Some(format!("HTTP {status}：{snippet}"))
            };
            MobilePushDeliveryOutcome {
                device_id: device.device_id.clone(),
                provider: device.provider.as_str().to_owned(),
                ok,
                status: Some(status),
                error,
            }
        }
        Err(error) => MobilePushDeliveryOutcome {
            device_id: device.device_id.clone(),
            provider: device.provider.as_str().to_owned(),
            ok: false,
            status: None,
            error: Some(error.to_string()),
        },
    }
}

/// 生成 Webhook HMAC-SHA256 签名请求头（`sha256=<lowercase_hex>`）。
#[must_use]
pub fn compute_hmac_sha256_header(secret: &str, body: &[u8]) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_domain::DaemonSessionId;

    #[test]
    fn suppresses_push_when_active_subscribers_present() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
        let dispatcher = MobilePushDispatcher::new(
            store,
            MobilePushDispatcherConfig {
                enabled: true,
                ..MobilePushDispatcherConfig::default()
            },
        );
        let record = SessionEventRecord {
            session_id: DaemonSessionId::new("sess-suppressed").unwrap(),
            sequence: 1,
            generation: "gen-1".to_owned(),
            event_type: "turn_completed".to_owned(),
            payload_json: json!({
                "interactionId": "int-1",
                "status": "completed"
            })
            .to_string(),
            emitted_at_ms: 1,
        };
        dispatcher.on_session_event(&record, 1);
        assert!(
            dispatcher
                .dedup
                .lock()
                .unwrap()
                .accept_if_new("turn:sess-suppressed:int-1:completed")
        );
    }

    #[test]
    fn dedup_ring_and_hmac_signature_work_deterministically() {
        let mut ring = NoticeDedupRing::default();
        assert!(ring.accept_if_new("turn:s:1:completed"));
        assert!(!ring.accept_if_new("turn:s:1:completed"));

        let sig = compute_hmac_sha256_header("top-secret", br#"{"hello":"world"}"#);
        assert!(sig.starts_with("sha256="));
        assert_eq!(sig.len(), 7 + 64);
    }
}

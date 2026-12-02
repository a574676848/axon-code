//! 移动端后台离线系统推送分发器。
//!
//! 实现 [`SessionEventObserver`] 挂载到 `EventStreamBridge`：当会话有活跃实时订阅者时
//! 自动抑制系统推送；无活跃订阅者时，通过有界异步队列向已登记设备投递脱敏通知
//! （APNs/FCM 经 `axon-push-relay`，UnifiedPush 与 HMAC-SHA256 Webhook 由本机直投）。

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axon_session::SessionEventRecord;
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;

use crate::application::SessionEventObserver;

#[path = "mobile_push_events.rs"]
mod events;

use events::{PushNoticeCandidate, extract_push_candidate, format_notice_body};

use super::gateway_auth::GatewayKeyStore;
use super::mobile_push_store::{
    MobilePushDeviceRecord, MobilePushStore, PushPrivacyMode, PushProvider,
};

const DEDUP_CAPACITY: usize = 1024;
const WORKER_QUEUE_CAPACITY: usize = 256;
const HTTP_DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
const TEST_PUSH_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);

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
    /// 仅供本地集成测试开启，允许投递到本机回环测试探针端口；生产默认 `false`。
    pub allow_insecure_loopback: bool,
}

impl Default for MobilePushDispatcherConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            relay_url: String::new(),
            relay_token: None,
            default_privacy_mode: PushPrivacyMode::Redacted,
            allow_insecure_loopback: false,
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
    fn contains(&self, notice_id: &str) -> bool {
        notice_id.is_empty() || self.seen.contains(notice_id)
    }

    fn record(&mut self, notice_id: &str) {
        if notice_id.is_empty() || self.seen.contains(notice_id) {
            return;
        }
        if self.order.len() >= DEDUP_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.seen.insert(notice_id.to_owned());
        self.order.push_back(notice_id.to_owned());
    }

    #[cfg(test)]
    fn accept_if_new(&mut self, notice_id: &str) -> bool {
        if self.contains(notice_id) {
            return false;
        }
        self.record(notice_id);
        true
    }
}

/// Daemon 移动端系统推送分发器。
pub struct MobilePushDispatcher {
    store: Arc<MobilePushStore>,
    key_store: Option<Arc<GatewayKeyStore>>,
    config: MobilePushDispatcherConfig,
    agent: ureq::Agent,
    dedup: Mutex<NoticeDedupRing>,
    worker_tx: Option<Mutex<mpsc::SyncSender<PushNoticeCandidate>>>,
}

impl MobilePushDispatcher {
    /// 构造分发器并在启用推送时拉起后台异步投递线程。
    #[must_use]
    pub fn new(store: Arc<MobilePushStore>, config: MobilePushDispatcherConfig) -> Arc<Self> {
        Self::new_with_key_store(store, config, None)
    }

    /// 构造分发器并注入可选的多 Key 存储，以便跳过已吊销 Key 登记的设备。
    #[must_use]
    pub fn new_with_key_store(
        store: Arc<MobilePushStore>,
        config: MobilePushDispatcherConfig,
        key_store: Option<Arc<GatewayKeyStore>>,
    ) -> Arc<Self> {
        axon_rustls_provider::ensure_rustls_crypto_provider();
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_DELIVERY_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        let worker_tx = if config.enabled {
            let (tx, rx) = mpsc::sync_channel::<PushNoticeCandidate>(WORKER_QUEUE_CAPACITY);
            let worker_store = Arc::clone(&store);
            let worker_key_store = key_store.clone();
            let worker_config = config.clone();
            let worker_agent = agent.clone();
            let _ = thread::Builder::new()
                .name("axon-mobile-push-worker".to_owned())
                .spawn(move || {
                    while let Ok(candidate) = rx.recv() {
                        let devices = worker_store.list_devices_for_dispatch();
                        for device in devices {
                            if !is_device_owner_active(worker_key_store.as_deref(), &device) {
                                continue;
                            }
                            let outcome = deliver_to_device(
                                &worker_agent,
                                &worker_config,
                                &device,
                                &candidate,
                            );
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
            Some(Mutex::new(tx))
        } else {
            None
        };

        Arc::new(Self {
            store,
            key_store,
            config,
            agent,
            dedup: Mutex::new(NoticeDedupRing::default()),
            worker_tx,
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
        let deadline = Instant::now() + TEST_PUSH_TOTAL_TIMEOUT;
        let outcomes = devices
            .iter()
            .map(|device| {
                if !is_device_owner_active(self.key_store.as_deref(), device) {
                    return MobilePushDeliveryOutcome {
                        device_id: device.device_id.clone(),
                        provider: device.provider.as_str().to_owned(),
                        ok: false,
                        status: None,
                        error: Some("设备归属的 Gateway Key 已被吊销".to_owned()),
                    };
                }
                if Instant::now() >= deadline {
                    return MobilePushDeliveryOutcome {
                        device_id: device.device_id.clone(),
                        provider: device.provider.as_str().to_owned(),
                        ok: false,
                        status: None,
                        error: Some("批量测试推送已达总超时上限，已跳过后续设备".to_owned()),
                    };
                }
                deliver_to_device(&self.agent, &self.config, device, &candidate)
            })
            .collect();
        (notice_id, outcomes)
    }

    /// 返回关联的设备存储句柄。
    #[must_use]
    pub fn store(&self) -> &Arc<MobilePushStore> {
        &self.store
    }
}

fn is_device_owner_active(
    key_store: Option<&GatewayKeyStore>,
    device: &MobilePushDeviceRecord,
) -> bool {
    match (key_store, device.owner_key_id.as_deref()) {
        (Some(store), Some(owner_key_id)) => store.is_key_active(owner_key_id),
        _ => true,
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
        let notice_id = candidate.notice_id.clone();
        if notice_id.is_empty() {
            return;
        }
        {
            let dedup = self
                .dedup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if dedup.contains(&notice_id) {
                return;
            }
        }
        let Some(worker_tx) = self.worker_tx.as_ref() else {
            return;
        };
        let sent = worker_tx
            .lock()
            .ok()
            .is_some_and(|tx| tx.try_send(candidate).is_ok());
        if sent {
            let mut dedup = self
                .dedup
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dedup.record(&notice_id);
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
        PushProvider::UnifiedPush => deliver_direct_http(
            agent, config, device, candidate, title, &body, privacy, false,
        ),
        PushProvider::Webhook => deliver_direct_http(
            agent, config, device, candidate, title, &body, privacy, true,
        ),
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
    config: &MobilePushDispatcherConfig,
    device: &MobilePushDeviceRecord,
    candidate: &PushNoticeCandidate,
    title: &str,
    body: &str,
    privacy: PushPrivacyMode,
    sign_webhook: bool,
) -> MobilePushDeliveryOutcome {
    let validated_url = match super::mobile_push_ssrf::validate_push_endpoint_resolved(
        device.token.trim(),
        config.allow_insecure_loopback,
    ) {
        Ok(url) => url,
        Err(message) => {
            return MobilePushDeliveryOutcome {
                device_id: device.device_id.clone(),
                provider: device.provider.as_str().to_owned(),
                ok: false,
                status: None,
                error: Some(message),
            };
        }
    };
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
        .post(validated_url.as_str())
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
            let error = (!ok).then(|| format!("上游返回 HTTP {status}"));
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
            error: Some(redact_delivery_error(&error)),
        },
    }
}

fn redact_delivery_error(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) | ureq::Error::BodyStalled => "推送下游请求超时".to_owned(),
        ureq::Error::Tls(_) | ureq::Error::TlsRequired => "推送下游 TLS 证书校验失败".to_owned(),
        ureq::Error::HostNotFound => "推送下游域名解析失败".to_owned(),
        ureq::Error::ConnectionFailed => "推送下游连接被拒绝".to_owned(),
        ureq::Error::Io(_) => "推送下游网络 IO 异常".to_owned(),
        _ => "推送下游 HTTP 投递失败".to_owned(),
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

    #[test]
    fn disabled_dispatcher_skips_worker_thread_and_blocks_ssrf_targets() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(MobilePushStore::open(dir.path()).unwrap());
        let dispatcher = MobilePushDispatcher::new(store, MobilePushDispatcherConfig::default());
        assert!(dispatcher.worker_tx.is_none());

        let internal_device = MobilePushDeviceRecord {
            device_id: "ssrf-test".to_owned(),
            device_name: "SSRF".to_owned(),
            platform: "webhook".to_owned(),
            provider: PushProvider::Webhook,
            token: "https://169.254.169.254/latest/meta-data".to_owned(),
            webhook_secret: None,
            privacy_mode: None,
            owner_key_id: None,
            registered_at_ms: 1,
            updated_at_ms: 1,
        };
        let (_, outcomes) = dispatcher.send_test_push(&[internal_device], None, None);
        assert_eq!(outcomes.len(), 1);
        assert!(!outcomes[0].ok);
        assert!(
            !outcomes[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("169.254.169.254")
        );
    }
}

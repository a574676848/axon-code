//! 会话通知订阅：按会话差分推送通知卡片所需的 wire 事实。
//!
//! 通知不参与用户轮次，因此这条流不走 durable 事件回放，而是按固定节拍读一次
//! `inbox` 里的通知行做差分：首轮把当前未撤回、未过期的通知全部补一遍（客户端因此
//! 重开会话也能看到历史），之后只推新增与状态变化的行。撤回与过期由「上一轮见过、
//! 这一轮不见了」判定，客户端据此移除卡片。
//!
//! 查询本身走 `NotificationStore::list_notifications`：与 HTTP 列表接口同源，
//! 命中 `inbox_session_kind_recent` 索引，单次读在几十微秒量级。

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axon_domain::{DaemonSessionId, NotificationStatus};
use axon_session::NotificationStore;

use super::gateway_kernel::{GatewayEvent, GatewayEventStream, GatewayKernelError};

/// 单条通知事件类型：载荷是 `WireNotificationEvent` 的 JSON。
pub(super) const NOTIFICATION_EVENT: &str = "notification";
/// 通知撤回/过期事件类型：载荷是 `{ "notificationId": "..." }`。
pub(super) const NOTIFICATION_DISMISSED_EVENT: &str = "notification.dismissed";

/// 活跃节拍：进度更新要尽快被看见。
const POLL_MIN: Duration = Duration::from_millis(700);
/// 空闲节拍上限：连续无差异后退到这里，久坐会话不再按活跃频率查库。
const POLL_MAX: Duration = Duration::from_secs(2);
/// 连续多少次无差异后开始退避。
const IDLE_POLLS_BEFORE_BACKOFF: u32 = 4;
/// 每次比较读取的通知窗口：比 HTTP 列表口径大一档，窗口满时不做撤回判定，
/// 避免「新通知把旧行挤出 LIMIT」被误判成撤回。
const WINDOW: u32 = 200;
/// 一次 `recv_timeout` 内最长的单次休眠：保证退订能在百毫秒级被看见。
const SLEEP_STEP: Duration = Duration::from_millis(60);

/// 只看一条会话通知集合的订阅。
pub(super) struct SessionNotificationsStream<S> {
    store: S,
    session_id: DaemonSessionId,
    /// 已推送过的通知指纹：`interaction_id -> 完整载荷`。
    ///
    /// 用完整载荷而不是「时间+状态」做指纹：只改 title/icon/links 的更新也必须被看见。
    known: HashMap<String, String>,
    last_poll: Option<Instant>,
    interval: Duration,
    idle_polls: u32,
    pending: VecDeque<GatewayEvent>,
}

impl<S> SessionNotificationsStream<S>
where
    S: NotificationStore + Clone,
{
    /// 建流即读一次基线：订阅回执之后客户端不会错过之前已有的通知。
    pub(super) fn new(store: S, session_id: DaemonSessionId) -> Result<Self, GatewayKernelError> {
        let mut stream = Self {
            store,
            session_id,
            known: HashMap::new(),
            last_poll: None,
            interval: POLL_MIN,
            idle_polls: 0,
            pending: VecDeque::new(),
        };
        stream.poll()?;
        stream.last_poll = Some(Instant::now());
        Ok(stream)
    }

    fn due(&mut self) -> bool {
        let now = Instant::now();
        let due = self
            .last_poll
            .is_none_or(|last| now.duration_since(last) >= self.interval);
        if due {
            self.last_poll = Some(now);
        }
        due
    }

    fn tune_pace(&mut self, changed: bool) {
        if changed {
            self.idle_polls = 0;
            self.interval = POLL_MIN;
            return;
        }
        self.idle_polls = self.idle_polls.saturating_add(1);
        if self.idle_polls >= IDLE_POLLS_BEFORE_BACKOFF {
            self.interval = POLL_MAX;
        }
    }

    /// 读一次通知集合，把新增/变化/消失翻译成待发事件。
    fn poll(&mut self) -> Result<(), GatewayKernelError> {
        let rows = self
            .store
            .list_notifications(&self.session_id, WINDOW, now_ms())
            .map_err(|error| GatewayKernelError::Ingress(error.to_string()))?;
        let row_count = rows.len();
        let mut current: HashMap<String, String> = HashMap::with_capacity(row_count);
        let mut changed = false;

        /*
         * 存储按时间倒序返回；这里反着遍历成升序，端侧收到的先后顺序才与时间一致：
         * 否则同键的多条更新会被旧载荷覆盖回去，截断时丢掉的也是最新一条。
         */
        for row in rows.into_iter().rev() {
            let id = row.interaction_id.as_str().to_owned();
            let payload = notification_payload(&row);
            let is_new = self.known.get(&id) != Some(&payload);
            current.insert(id, payload.clone());
            if is_new {
                changed = true;
                self.pending.push_back(GatewayEvent {
                    event_type: NOTIFICATION_EVENT.to_owned(),
                    payload_json: payload,
                    cursor: None,
                    replay: false,
                });
            }
        }

        /*
         * 窗口读满时无法区分「被撤回」与「被更新的通知挤出窗口」：这时不做撤回判定，
         * 并把未出现的旧指纹留在已知集合里。宁可让一张旧卡片多留一会儿，也不能把
         * 仍然有效的通知误报成撤回。
         */
        let truncated = row_count >= WINDOW as usize;
        if truncated {
            for (id, payload) in &self.known {
                current.entry(id.clone()).or_insert_with(|| payload.clone());
            }
        } else {
            // 上一轮见过、这一轮不在了：撤回或过期，端侧据此移除卡片。
            for id in self.known.keys() {
                if !current.contains_key(id) {
                    changed = true;
                    self.pending.push_back(GatewayEvent {
                        event_type: NOTIFICATION_DISMISSED_EVENT.to_owned(),
                        payload_json: serde_json::json!({ "notificationId": id }).to_string(),
                        cursor: None,
                        replay: false,
                    });
                }
            }
        }

        self.known = current;
        self.tune_pace(changed);
        Ok(())
    }
}

impl<S> GatewayEventStream for SessionNotificationsStream<S>
where
    S: NotificationStore + Clone,
{
    fn recv_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<GatewayEvent>, GatewayKernelError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(Some(event));
            }
            if self.due() {
                self.poll()?;
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep(SLEEP_STEP.min(deadline - now));
        }
    }
}

/// 把一条通知行投影成端侧卡片载荷；`progress` 与 `links` 直接取存储的 JSON 片段。
fn notification_payload(record: &axon_domain::InteractionRecord) -> String {
    let payload = record
        .payload
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let progress = payload
        .as_ref()
        .and_then(|value| value.get("progress"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let links = payload
        .as_ref()
        .and_then(|value| value.get("links"))
        .cloned()
        .unwrap_or(serde_json::Value::Array(Vec::new()));
    let mut event = serde_json::json!({
        "notificationId": record.interaction_id.as_str(),
        "kind": record.kind.as_str(),
        "title": record.title.clone().unwrap_or_else(|| "通知".to_owned()),
        "summary": record.content,
        "status": record
            .notify_status
            .unwrap_or(NotificationStatus::Info)
            .as_str(),
        "icon": record.icon.clone().unwrap_or_else(|| "info".to_owned()),
        "wake": record.wake,
        "atMs": i64::try_from(record.received_at_ms).unwrap_or(i64::MAX),
        "links": links,
    });
    if let Some(key) = record.correlation_key.as_deref() {
        event["correlationKey"] = serde_json::Value::String(key.to_owned());
    }
    if !progress.is_null() {
        event["progress"] = progress;
    }
    event.to_string()
}

/// 当前 Unix 毫秒；读失败按 0 处理，只影响过期过滤的边界。
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().try_into().unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "gateway_session_notifications_stream_tests.rs"]
mod tests;

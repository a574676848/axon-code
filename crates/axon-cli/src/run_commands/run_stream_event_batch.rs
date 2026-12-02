//! Provider 实时文本事件的有界聚合与强制 flush。
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use axon_protocol::wire::{WireEventEnvelope, WireEventKind};
use axon_session_runtime::model::RuntimeEvent;
use axon_session_runtime::{TurnEventSink, wire_event_to_runtime_event};

const TEXT_BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(12);
const TEXT_BATCH_MAX_BYTES: usize = 16 * 1024;
const TEXT_EVENT_CHANNEL_CAPACITY: usize = 128;
/// 库忙时的总尝试次数（含首次）。
///
/// 运行态库自己已按 `busy_timeout` 重试过一轮，这里只兜「更长一拍」的争用：现场出现过
/// 单帧事务 1 至 39 秒的写锁等待，锁的持有者最终会放掉，多等一拍就能保住这一批帧。
/// 终止 worker 的代价是整条实时通道死亡、后续每一帧都被丢弃，远大于多等几秒。
const COMMIT_BUSY_RETRY_ATTEMPTS: u32 = 3;
/// 线性退避的基准间隔：第 n 次重试前等 `n * 基准`。
const COMMIT_BUSY_RETRY_BASE_DELAY: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, PartialEq, Eq)]
enum TextBatchKey {
    Assistant(String),
    Reasoning(String),
}

struct PendingTextBatch {
    key: TextBatchKey,
    events: Vec<RuntimeEvent>,
    bytes: usize,
    started_at: Instant,
}

impl PendingTextBatch {
    fn new(key: TextBatchKey, event: RuntimeEvent) -> Self {
        let bytes = event.payload_json.len();
        Self {
            key,
            events: vec![event],
            bytes,
            started_at: Instant::now(),
        }
    }

    fn can_append(&self, key: &TextBatchKey, event: &RuntimeEvent) -> bool {
        self.key == *key
            && self.bytes.saturating_add(event.payload_json.len()) <= TEXT_BATCH_MAX_BYTES
    }

    fn push(&mut self, event: RuntimeEvent) {
        self.bytes = self.bytes.saturating_add(event.payload_json.len());
        self.events.push(event);
    }

    fn remaining(&self) -> Duration {
        TEXT_BATCH_FLUSH_INTERVAL.saturating_sub(self.started_at.elapsed())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextEventClass {
    Assistant,
    Reasoning,
}

impl TextEventClass {
    fn key(self, envelope: &WireEventEnvelope) -> TextBatchKey {
        match (self, &envelope.kind) {
            (Self::Assistant, WireEventKind::AssistantMessage(message)) => {
                TextBatchKey::Assistant(message.part_id.clone())
            }
            (Self::Reasoning, WireEventKind::ReasoningDelta(reasoning)) => {
                TextBatchKey::Reasoning(reasoning.part_id.clone())
            }
            _ => unreachable!("文本事件类别与 wire event 不匹配"),
        }
    }
}

fn text_event_class(envelope: &WireEventEnvelope) -> Option<TextEventClass> {
    match &envelope.kind {
        WireEventKind::AssistantMessage(message)
            if message.delta && !message.content.is_empty() =>
        {
            Some(TextEventClass::Assistant)
        }
        WireEventKind::ReasoningDelta(reasoning) if !reasoning.delta.is_empty() => {
            Some(TextEventClass::Reasoning)
        }
        _ => None,
    }
}

fn is_first_visible_text(class: TextEventClass) -> bool {
    matches!(class, TextEventClass::Assistant | TextEventClass::Reasoning)
}

/// 是否为「库正忙」这一类瞬时错误。
///
/// 判据只有一份实现（[`axon_session::message_is_transient_busy`]）：事件通道与存储层
/// 各写一遍会在改口径时分叉；宽泛匹配 `busy` 还会把网关侧的 `gateway_busy` 当成存储忙
/// 来白等一轮。
fn is_transient_busy(error: &str) -> bool {
    axon_session::message_is_transient_busy(error)
}

/// 提交一批事件；瞬时锁争用按有界退避重试，其余失败立刻上抛。
///
/// 失败即终止 worker 的契约不变（禁止带缺口收口），变的只是「瞬时忙」不再算失败：现场
/// 一次 `database is locked` 就让整条实时投影通道永久死亡，后续 1169 帧全部被丢弃，
/// 投影再也追不上事件水位。重试只作用于未提交成功的整批，不会重复推进水位。
///
/// **为什么不复用 `axon_session::with_busy_retry`**：那个入口绑定在 `RuntimeStoreError`
/// 上，而这里的 `TurnEventSink::publish_batch` 返回 `String`，泛型化它需要改动存储层的
/// 公开签名。三者（判据、次数、退避）里只有**判据**会因口径变化而分叉，因此只共享判据
/// （见 [`is_transient_busy`]）；次数与退避是本地常量，改动时不需要跨 crate 协调。
fn commit_events(sink: &dyn TurnEventSink, events: &mut Vec<RuntimeEvent>) -> Result<(), String> {
    if events.is_empty() {
        return Ok(());
    }
    let mut attempt: u32 = 0;
    loop {
        match sink.publish_batch(events) {
            Ok(()) => {
                if attempt > 0 {
                    axon_logger::warning(&format!(
                        "实时事件在库忙第 {attempt} 次重试后落盘成功（{} 帧）",
                        events.len()
                    ));
                }
                events.clear();
                return Ok(());
            }
            Err(error) if is_transient_busy(&error) && attempt + 1 < COMMIT_BUSY_RETRY_ATTEMPTS => {
                attempt = attempt.saturating_add(1);
                let delay = COMMIT_BUSY_RETRY_BASE_DELAY.saturating_mul(attempt);
                axon_logger::debug(&format!(
                    "实时事件遇到库忙，{}ms 后重试（第 {attempt} 次）: {error}",
                    delay.as_millis()
                ));
                std::thread::sleep(delay);
            }
            Err(error) => return Err(error),
        }
    }
}

fn flush_pending(
    sink: &dyn TurnEventSink,
    pending: &mut Option<PendingTextBatch>,
) -> Result<(), String> {
    if let Some(mut batch) = pending.take() {
        commit_events(sink, &mut batch.events)?;
    }
    Ok(())
}

fn receive_timeout(
    receiver: &Receiver<WireEventEnvelope>,
    pending: &Option<PendingTextBatch>,
) -> Result<WireEventEnvelope, RecvTimeoutError> {
    match pending {
        Some(batch) => receiver.recv_timeout(batch.remaining()),
        None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
    }
}

/// 消费一个 turn 的事件。任一 durable 投影失败都会终止 worker，禁止带缺口收口。
pub(super) fn run_event_batch_worker(
    receiver: Receiver<WireEventEnvelope>,
    sink: &dyn TurnEventSink,
) -> Result<(), String> {
    let mut pending = None;
    let mut first_visible_text = false;

    loop {
        match receive_timeout(&receiver, &pending) {
            Ok(envelope) => {
                let runtime_event = wire_event_to_runtime_event(&envelope)?;
                if let Some(class) = text_event_class(&envelope) {
                    let key = class.key(&envelope);
                    if !first_visible_text {
                        flush_pending(sink, &mut pending)?;
                        let mut events = vec![runtime_event];
                        commit_events(sink, &mut events)?;
                        first_visible_text = is_first_visible_text(class);
                    } else if pending
                        .as_ref()
                        .is_some_and(|batch| batch.can_append(&key, &runtime_event))
                    {
                        pending
                            .as_mut()
                            .expect("pending batch checked")
                            .push(runtime_event);
                        if pending
                            .as_ref()
                            .is_some_and(|batch| batch.bytes >= TEXT_BATCH_MAX_BYTES)
                        {
                            flush_pending(sink, &mut pending)?;
                        }
                    } else {
                        flush_pending(sink, &mut pending)?;
                        pending = Some(PendingTextBatch::new(key, runtime_event));
                    }
                } else {
                    flush_pending(sink, &mut pending)?;
                    let mut events = vec![runtime_event];
                    commit_events(sink, &mut events)?;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                flush_pending(sink, &mut pending)?;
            }
            Err(RecvTimeoutError::Disconnected) => {
                flush_pending(sink, &mut pending)?;
                return Ok(());
            }
        }
    }
}

pub(super) const fn channel_capacity() -> usize {
    TEXT_EVENT_CHANNEL_CAPACITY
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_protocol::wire::{
        WireAssistantMessage, WireCorrelationId, WireReasoningDelta, WireSchemaVersion,
        WireSessionRef,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingSink {
        batches: Mutex<Vec<Vec<String>>>,
    }

    impl TurnEventSink for RecordingSink {
        fn publish(&self, event: &RuntimeEvent) -> Result<(), String> {
            self.publish_batch(std::slice::from_ref(event))
        }

        fn publish_batch(&self, events: &[RuntimeEvent]) -> Result<(), String> {
            self.batches.lock().expect("记录批次锁").push(
                events
                    .iter()
                    .map(|event| event.payload_json.clone())
                    .collect(),
            );
            Ok(())
        }
    }

    fn envelope(sequence: u64, kind: WireEventKind) -> WireEventEnvelope {
        WireEventEnvelope {
            schema_version: WireSchemaVersion::default(),
            event_id: WireCorrelationId(format!("event:{sequence}")),
            correlation_id: WireCorrelationId("turn".to_owned()),
            session: WireSessionRef {
                session_id: "session".to_owned(),
                run_id: None,
                parent_session_id: None,
            },
            sequence,
            recorded_at_ms: 1,
            kind,
        }
    }

    fn assistant(sequence: u64, part_id: &str, content: &str) -> WireEventEnvelope {
        envelope(
            sequence,
            WireEventKind::AssistantMessage(WireAssistantMessage {
                part_id: part_id.to_owned(),
                message_id: "message".to_owned(),
                content: content.to_owned(),
                delta: true,
            }),
        )
    }

    fn reasoning(sequence: u64, part_id: &str, delta: &str) -> WireEventEnvelope {
        envelope(
            sequence,
            WireEventKind::ReasoningDelta(WireReasoningDelta {
                part_id: part_id.to_owned(),
                reasoning_id: "reasoning".to_owned(),
                delta: delta.to_owned(),
            }),
        )
    }

    fn assistant_final(sequence: u64, part_id: &str) -> WireEventEnvelope {
        envelope(
            sequence,
            WireEventKind::AssistantMessage(WireAssistantMessage {
                part_id: part_id.to_owned(),
                message_id: "message".to_owned(),
                content: "完成".to_owned(),
                delta: false,
            }),
        )
    }

    struct FailingSink;

    impl TurnEventSink for FailingSink {
        fn publish(&self, _event: &RuntimeEvent) -> Result<(), String> {
            Err("测试提交失败".to_owned())
        }
    }

    /// 先按库忙失败指定次数、之后成功的 sink。
    #[derive(Default)]
    struct BusyThenOkSink {
        busy_remaining: Mutex<u32>,
        committed: Mutex<usize>,
    }

    impl TurnEventSink for BusyThenOkSink {
        fn publish(&self, event: &RuntimeEvent) -> Result<(), String> {
            self.publish_batch(std::slice::from_ref(event))
        }

        fn publish_batch(&self, events: &[RuntimeEvent]) -> Result<(), String> {
            let mut remaining = self.busy_remaining.lock().expect("忙计数锁");
            if *remaining > 0 {
                *remaining -= 1;
                return Err("运行时持久化失败：database is locked".to_owned());
            }
            *self.committed.lock().expect("提交计数锁") += events.len();
            Ok(())
        }
    }

    /// 瞬时库忙必须被重试掉：终止 worker 会让整条实时通道死亡、后续每一帧都被丢弃。
    #[test]
    fn transient_busy_is_retried_instead_of_killing_the_channel() {
        let sink = BusyThenOkSink {
            busy_remaining: Mutex::new(2),
            committed: Mutex::new(0),
        };
        let mut events = vec![
            wire_event_to_runtime_event(&assistant(1, "part", "a")).expect("wire 事件应可转换"),
        ];
        commit_events(&sink, &mut events).expect("两次库忙后必须落盘成功");
        assert!(events.is_empty(), "提交成功后必须清空待提交批");
        assert_eq!(
            *sink.committed.lock().expect("提交计数锁"),
            1,
            "同一批只能提交一次，重试不得重复推进水位"
        );
    }

    /// 一直忙仍然算失败：禁止带缺口收口这条契约不能被重试改写。
    #[test]
    fn permanent_busy_still_stops_the_channel() {
        let sink = BusyThenOkSink {
            busy_remaining: Mutex::new(u32::MAX),
            committed: Mutex::new(0),
        };
        let mut events = vec![
            wire_event_to_runtime_event(&assistant(1, "part", "a")).expect("wire 事件应可转换"),
        ];
        assert!(
            commit_events(&sink, &mut events).is_err(),
            "一直忙必须按失败上抛"
        );
        assert_eq!(events.len(), 1, "失败时不得清空待提交批");
        assert_eq!(
            *sink.committed.lock().expect("提交计数锁"),
            0,
            "失败不得提交任何帧"
        );
    }

    #[test]
    fn first_delta_is_immediate_and_following_same_part_is_batched() {
        let sink = RecordingSink::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(assistant(1, "part", "a")).expect("首帧");
        sender.send(assistant(2, "part", "b")).expect("第二帧");
        sender.send(assistant(3, "part", "c")).expect("第三帧");
        drop(sender);

        run_event_batch_worker(receiver, &sink).expect("批处理应成功");
        let batches = sink.batches.lock().expect("读取批次");
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 1);
        assert_eq!(batches[1].len(), 2);
    }

    #[test]
    fn type_and_part_changes_flush_before_next_text() {
        let sink = RecordingSink::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(assistant(1, "a", "a")).expect("首帧");
        sender.send(assistant(2, "a", "b")).expect("assistant");
        sender.send(reasoning(3, "r", "r")).expect("reasoning");
        sender.send(assistant(4, "b", "c")).expect("part");
        drop(sender);

        run_event_batch_worker(receiver, &sink).expect("批处理应成功");
        let batches = sink.batches.lock().expect("读取批次");
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1, 1, 1, 1]
        );
    }

    #[test]
    fn timer_flushes_without_a_following_provider_frame() {
        let sink = RecordingSink::default();
        let (sender, receiver) = std::sync::mpsc::sync_channel(channel_capacity());
        sender.send(assistant(1, "a", "a")).expect("首帧");
        sender.send(assistant(2, "a", "b")).expect("第二帧");
        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(|| run_event_batch_worker(receiver, &sink));
            std::thread::sleep(TEXT_BATCH_FLUSH_INTERVAL + Duration::from_millis(4));
            drop(sender);
            worker.join().expect("worker")
        });
        result.expect("定时 flush 应成功");
    }

    #[test]
    fn one_hundred_deltas_use_bounded_number_of_batches() {
        let sink = RecordingSink::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        for sequence in 1..=100 {
            sender
                .send(assistant(sequence, "part", "片段"))
                .expect("delta");
        }
        drop(sender);

        run_event_batch_worker(receiver, &sink).expect("批处理应成功");
        let batches = sink.batches.lock().expect("读取批次");
        assert!(
            batches.len() <= 30,
            "100 个 delta 未达到至少 70% 批次下降: {}",
            batches.len()
        );
        assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 100);
    }

    #[test]
    fn byte_limit_flushes_before_the_next_large_delta() {
        let sink = RecordingSink::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        let large = "x".repeat(TEXT_BATCH_MAX_BYTES);
        sender.send(assistant(1, "part", "a")).expect("首帧");
        sender.send(assistant(2, "part", &large)).expect("大帧");
        sender.send(assistant(3, "part", &large)).expect("大帧");
        drop(sender);

        run_event_batch_worker(receiver, &sink).expect("批处理应成功");
        let batches = sink.batches.lock().expect("读取批次");
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1, 1, 1]
        );
    }

    #[test]
    fn non_text_event_flushes_pending_text_first() {
        let sink = RecordingSink::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(assistant(1, "part", "a")).expect("首帧");
        sender.send(assistant(2, "part", "b")).expect("文本");
        sender.send(assistant_final(3, "part")).expect("终态边界");
        drop(sender);

        run_event_batch_worker(receiver, &sink).expect("批处理应成功");
        let batches = sink.batches.lock().expect("读取批次");
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1, 1, 1]
        );
    }

    #[test]
    fn failed_batch_stops_the_projection_worker() {
        let (sender, receiver) = std::sync::mpsc::channel();
        sender.send(assistant(1, "part", "a")).expect("首帧");
        drop(sender);

        let error = run_event_batch_worker(receiver, &FailingSink)
            .expect_err("durable 投影失败必须结束 worker");
        assert_eq!(error, "测试提交失败");
    }
}

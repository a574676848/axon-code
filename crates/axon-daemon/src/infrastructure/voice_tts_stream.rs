//! 会话级双向流式 TTS 合成引擎（火山引擎 `BidirectionalTTS` + 阿里百炼 `duplex`）。
//!
//! 为 WS `/api/v1/voice` 连续对话提供边推句、边收 PCM、跨分片 24k -> 16k 流式降采样与
//! 热连接复用；同时支持即时打断（`generation` 原子代次立即作废旧流）与慢工具 `cue` 缓存。

#[path = "voice_tts_stream_backends.rs"]
mod backends;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use backends::{BackendEvent, BackendPool};
use tokio::sync::{Notify, mpsc as tokio_mpsc};

use super::gateway_voice_provider::VoiceTtsConfig;
use super::voice_pcm_resample::Resampler24kTo16k;

const TTS_CMD_CAPACITY: usize = 64;
const TTS_OUT_CAPACITY: usize = 64;
/// 下行对话/cue PCM 固定切块上限：6,400 B 约 200 ms（16 kHz 单声道 s16le）。
pub(super) const PCM_CHUNK_BYTES: usize = 6_400;
const TURN_SYNTH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(super) enum TtsStreamEvent {
    Audio { epoch: u32, seq: u32, pcm: Vec<u8> },
    CueAudio { cue_id: u32, seq: u32, pcm: Vec<u8> },
    AudioEnd { epoch: u32 },
    CueStatus { cached: u32 },
    Error { code: String, stage: &'static str },
}

enum TtsCommand {
    Warmup(std_mpsc::Sender<Result<u64, ()>>),
    Speak {
        epoch: u32,
        text: String,
        generation: u64,
    },
    FinishTurn {
        epoch: u32,
        generation: u64,
    },
    CueSpeak {
        cue_id: u32,
        kind: String,
        text: String,
        generation: u64,
    },
    Cancel,
    Shutdown,
}

/// 进程内流式 TTS 线程句柄（通过有界队列与原子代次控制生命周期）。
pub(super) struct TtsStreamHandle {
    cmd_tx: tokio_mpsc::Sender<TtsCommand>,
    out_rx: std_mpsc::Receiver<TtsStreamEvent>,
    generation: Arc<AtomicU64>,
    cancel_notify: Arc<Notify>,
    dropped_out: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl TtsStreamHandle {
    /// 启动流式 TTS 工作线程；按 `config` 在构造期绑定唯一后端。
    pub(super) fn spawn(config: VoiceTtsConfig) -> Self {
        let (cmd_tx, cmd_rx) = tokio_mpsc::channel(TTS_CMD_CAPACITY);
        let (out_tx, out_rx) = std_mpsc::sync_channel(TTS_OUT_CAPACITY);
        let generation = Arc::new(AtomicU64::new(1));
        let cancel_notify = Arc::new(Notify::new());
        let dropped_out = Arc::new(AtomicU64::new(0));

        let gen_worker = Arc::clone(&generation);
        let notify_worker = Arc::clone(&cancel_notify);
        let dropped_worker = Arc::clone(&dropped_out);
        let thread = std::thread::spawn(move || {
            run_worker(
                config,
                cmd_rx,
                out_tx,
                gen_worker,
                notify_worker,
                dropped_worker,
            );
        });
        Self {
            cmd_tx,
            out_rx,
            generation,
            cancel_notify,
            dropped_out,
            thread: Some(thread),
        }
    }

    /// 预热建连，返回建连耗时（ms）；失败不阻断 ASR，返回 `Err(())` 降级。
    pub(super) fn warmup(&self, timeout: Duration) -> Result<u64, ()> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        if self.cmd_tx.try_send(TtsCommand::Warmup(reply_tx)).is_err() {
            return Err(());
        }
        reply_rx.recv_timeout(timeout).unwrap_or(Err(()))
    }

    /// 下发一句文本开始或继续本轮流式合成。
    pub(super) fn speak(&self, epoch: u32, text: String) {
        let generation = self.generation.load(Ordering::SeqCst);
        let _ = self.cmd_tx.try_send(TtsCommand::Speak {
            epoch,
            text,
            generation,
        });
    }

    /// 告知后台本轮文本句已全部推完，等待所有下行音频产出后发 `AudioEnd`。
    pub(super) fn finish_turn(&self, epoch: u32) {
        let generation = self.generation.load(Ordering::SeqCst);
        let _ = self
            .cmd_tx
            .try_send(TtsCommand::FinishTurn { epoch, generation });
    }

    /// 请求合成或从内存缓存发送一条慢工具口语 `cue`。
    pub(super) fn cue_speak(&self, cue_id: u32, kind: String, text: String) {
        let generation = self.generation.load(Ordering::SeqCst);
        let _ = self.cmd_tx.try_send(TtsCommand::CueSpeak {
            cue_id,
            kind,
            text,
            generation,
        });
    }

    /// 立即作废当前轮次并通知后台中断合成。
    pub(super) fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cancel_notify.notify_waiters();
        let _ = self.cmd_tx.try_send(TtsCommand::Cancel);
    }

    /// 非阻塞拉取一帧下行事件。
    pub(super) fn try_recv(&self) -> Option<TtsStreamEvent> {
        self.out_rx.try_recv().ok()
    }

    /// 带超时等待一帧下行事件。
    pub(super) fn recv_timeout(&self, timeout: Duration) -> Option<TtsStreamEvent> {
        self.out_rx.recv_timeout(timeout).ok()
    }

    /// 当前有界下行队列因满载而丢弃的块数（预留观测口径）。
    #[allow(dead_code)]
    pub(super) fn dropped_chunks(&self) -> u64 {
        self.dropped_out.load(Ordering::Relaxed)
    }

    /// 关闭后台线程并回收资源。
    pub(super) fn shutdown(mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cancel_notify.notify_waiters();
        let _ = self.cmd_tx.try_send(TtsCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TtsStreamHandle {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cancel_notify.notify_waiters();
        let _ = self.cmd_tx.try_send(TtsCommand::Shutdown);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct StreamEmit {
    tx: std_mpsc::SyncSender<TtsStreamEvent>,
    dropped_out: Arc<AtomicU64>,
    resampler: Resampler24kTo16k,
    scratch_16k: Vec<u8>,
    chunk_acc: Vec<u8>,
}

impl StreamEmit {
    fn new(tx: std_mpsc::SyncSender<TtsStreamEvent>, dropped_out: Arc<AtomicU64>) -> Self {
        Self {
            tx,
            dropped_out,
            resampler: Resampler24kTo16k::new(),
            scratch_16k: Vec::with_capacity(PCM_CHUNK_BYTES * 2),
            chunk_acc: Vec::with_capacity(PCM_CHUNK_BYTES * 2),
        }
    }

    fn reset(&mut self) {
        self.resampler.reset();
        self.scratch_16k.clear();
        self.chunk_acc.clear();
    }

    fn push_pcm(&mut self, epoch: u32, raw_24k: &[u8], seq: &mut u32) {
        self.resampler.push_into(raw_24k, &mut self.scratch_16k);
        self.chunk_acc.extend_from_slice(&self.scratch_16k);
        self.drain_full_chunks(epoch, seq);
    }

    fn flush_pcm(&mut self, epoch: u32, seq: &mut u32) {
        self.resampler.flush_into(&mut self.scratch_16k);
        self.chunk_acc.extend_from_slice(&self.scratch_16k);
        self.drain_full_chunks(epoch, seq);
        if !self.chunk_acc.is_empty() {
            *seq = seq.saturating_add(1);
            let pcm = self.chunk_acc.clone();
            self.chunk_acc.clear();
            self.send_audio(TtsStreamEvent::Audio {
                epoch,
                seq: *seq,
                pcm,
            });
        }
    }

    fn drain_full_chunks(&mut self, epoch: u32, seq: &mut u32) {
        while self.chunk_acc.len() >= PCM_CHUNK_BYTES {
            let pcm = self.chunk_acc[..PCM_CHUNK_BYTES].to_vec();
            self.chunk_acc.drain(..PCM_CHUNK_BYTES);
            *seq = seq.saturating_add(1);
            self.send_audio(TtsStreamEvent::Audio {
                epoch,
                seq: *seq,
                pcm,
            });
        }
    }

    fn emit_cue_chunks(&self, cue_id: u32, pcm_16k: &[u8]) {
        for (idx, chunk) in pcm_16k.chunks(PCM_CHUNK_BYTES).enumerate() {
            let seq = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            self.send_audio(TtsStreamEvent::CueAudio {
                cue_id,
                seq,
                pcm: chunk.to_vec(),
            });
        }
    }

    fn send_audio(&self, event: TtsStreamEvent) {
        if self.tx.try_send(event).is_err() {
            self.dropped_out.fetch_add(1, Ordering::Relaxed);
        }
    }

    async fn send_control(&self, mut event: TtsStreamEvent) {
        for _ in 0..20 {
            match self.tx.try_send(event) {
                Ok(()) => return,
                Err(std_mpsc::TrySendError::Full(returned)) => {
                    event = returned;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(std_mpsc::TrySendError::Disconnected(_)) => return,
            }
        }
    }
}

struct WorkerState {
    pool: BackendPool,
    cue_cache: HashMap<String, Vec<u8>>,
    generation: Arc<AtomicU64>,
    cancel_notify: Arc<Notify>,
    emit: StreamEmit,
    stashed: Option<TtsCommand>,
}

fn run_worker(
    config: VoiceTtsConfig,
    mut cmd_rx: tokio_mpsc::Receiver<TtsCommand>,
    out_tx: std_mpsc::SyncSender<TtsStreamEvent>,
    generation: Arc<AtomicU64>,
    cancel_notify: Arc<Notify>,
    dropped_out: Arc<AtomicU64>,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let mut state = WorkerState {
        pool: BackendPool::new(config),
        cue_cache: HashMap::new(),
        generation,
        cancel_notify,
        emit: StreamEmit::new(out_tx, dropped_out),
        stashed: None,
    };
    runtime.block_on(async {
        loop {
            let cmd = match state.stashed.take() {
                Some(cmd) => Some(cmd),
                None => cmd_rx.recv().await,
            };
            let Some(cmd) = cmd else { break };
            match cmd {
                TtsCommand::Warmup(reply) => {
                    let result = state.pool.warmup().await;
                    let _ = reply.send(result);
                }
                TtsCommand::Speak {
                    epoch,
                    text,
                    generation,
                } => {
                    if generation != state.generation.load(Ordering::SeqCst) {
                        continue;
                    }
                    if !run_turn(&mut state, &mut cmd_rx, epoch, generation, text).await {
                        break;
                    }
                }
                TtsCommand::FinishTurn { epoch, generation } => {
                    if generation == state.generation.load(Ordering::SeqCst) {
                        state
                            .emit
                            .send_control(TtsStreamEvent::AudioEnd { epoch })
                            .await;
                    }
                }
                TtsCommand::CueSpeak {
                    cue_id,
                    kind,
                    text,
                    generation,
                } => {
                    if generation != state.generation.load(Ordering::SeqCst) {
                        continue;
                    }
                    handle_cue(&mut state, cue_id, &kind, &text, generation).await;
                }
                TtsCommand::Cancel => {}
                TtsCommand::Shutdown => break,
            }
        }
        state.pool.close().await;
    });
}

async fn run_turn(
    state: &mut WorkerState,
    cmd_rx: &mut tokio_mpsc::Receiver<TtsCommand>,
    epoch: u32,
    generation: u64,
    first_text: String,
) -> bool {
    state.emit.reset();
    let mut session = match state
        .pool
        .open_turn(&first_text, generation, &state.generation)
        .await
    {
        Ok(session) => session,
        Err("cancelled") => return true,
        Err(code) => {
            state
                .emit
                .send_control(TtsStreamEvent::Error {
                    code: code.to_owned(),
                    stage: "speaking",
                })
                .await;
            state
                .emit
                .send_control(TtsStreamEvent::AudioEnd { epoch })
                .await;
            return true;
        }
    };

    let deadline = tokio::time::Instant::now() + TURN_SYNTH_TIMEOUT;
    let mut text_finished = false;
    let mut seq = 0u32;
    let mut keep_running = true;
    let mut reusable = false;

    loop {
        if state.generation.load(Ordering::SeqCst) != generation {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            state
                .emit
                .send_control(TtsStreamEvent::AudioEnd { epoch })
                .await;
            break;
        }
        tokio::select! {
            biased;
            _ = state.cancel_notify.notified() => break,
            _ = tokio::time::sleep(remaining) => {
                state.emit.send_control(TtsStreamEvent::AudioEnd { epoch }).await;
                break;
            }
            event = session.next_event() => match event {
                BackendEvent::Audio(chunk) => state.emit.push_pcm(epoch, &chunk, &mut seq),
                BackendEvent::Finished => {
                    state.emit.flush_pcm(epoch, &mut seq);
                    state.emit.send_control(TtsStreamEvent::AudioEnd { epoch }).await;
                    reusable = text_finished;
                    break;
                }
                BackendEvent::Failed => {
                    state.emit.send_control(TtsStreamEvent::Error {
                        code: "tts_failed".to_owned(),
                        stage: "speaking",
                    }).await;
                    state.emit.send_control(TtsStreamEvent::AudioEnd { epoch }).await;
                    break;
                }
                BackendEvent::Closed => {
                    state.emit.flush_pcm(epoch, &mut seq);
                    state.emit.send_control(TtsStreamEvent::AudioEnd { epoch }).await;
                    break;
                }
            },
            cmd = cmd_rx.recv(), if !text_finished => match cmd {
                Some(TtsCommand::Speak { epoch: e, text, generation: g }) if e == epoch && g == generation => {
                    if session.send_text(&text).await.is_err() {
                        state.emit.send_control(TtsStreamEvent::AudioEnd { epoch }).await;
                        break;
                    }
                }
                Some(TtsCommand::FinishTurn { epoch: e, generation: g }) if e == epoch && g == generation => {
                    text_finished = true;
                    if session.send_finish().await.is_err() {
                        state.emit.send_control(TtsStreamEvent::AudioEnd { epoch }).await;
                        break;
                    }
                }
                Some(other @ TtsCommand::Speak { .. }) => {
                    state.stashed = Some(other);
                    text_finished = true;
                    let _ = session.send_finish().await;
                }
                Some(TtsCommand::Cancel) => break,
                Some(TtsCommand::Shutdown) | None => {
                    keep_running = false;
                    break;
                }
                Some(TtsCommand::Warmup(reply)) => { let _ = reply.send(Ok(0)); }
                Some(TtsCommand::FinishTurn { .. } | TtsCommand::CueSpeak { .. }) => {}
            }
        }
    }
    state.emit.reset();
    session
        .recycle(&mut state.pool, reusable && keep_running)
        .await;
    keep_running
}

async fn handle_cue(state: &mut WorkerState, cue_id: u32, kind: &str, text: &str, generation: u64) {
    if let Some(cached) = state.cue_cache.get(kind) {
        state.emit.emit_cue_chunks(cue_id, cached);
        return;
    }
    let synthesized = state
        .pool
        .synth_cue_16k(text, generation, &state.generation)
        .await;
    if state.generation.load(Ordering::SeqCst) != generation {
        return;
    }
    if let Ok(pcm) = synthesized
        && !pcm.is_empty()
    {
        state.cue_cache.insert(kind.to_owned(), pcm.clone());
        let cached = u32::try_from(state.cue_cache.len()).unwrap_or(u32::MAX);
        state
            .emit
            .send_control(TtsStreamEvent::CueStatus { cached })
            .await;
        state.emit.emit_cue_chunks(cue_id, &pcm);
    }
}

#[cfg(test)]
#[path = "voice_tts_stream_tests.rs"]
mod tests;

//! 复合双工语音传输：把「识别上行通道」与「流式合成下行通道」组合成单一 [`HostTransport`]。
//!
//! 两路互不阻塞、互不拆连：识别端只管 16 kHz PCM 上行与 `Partial`/`Final`；
//! 合成端消费 `Speak`/`SpeakFinish`/`CueSpeak`/`Cancel` 并流式吐出 16 kHz `AudioOut`/`AudioEnd`/`CueAudio`。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axon_voice_bridge::axon_voice_protocol::{
    AudioEnd, Control, CueStatus, Frame, decode_audio_in_slice, encode_audio_in_into,
};
use axon_voice_bridge::{HostTransport, TransportError};

use super::gateway_voice_metrics::VoiceMetrics;
use super::gateway_voice_worker::BoxedTransport;
use super::voice_tts_stream::{TtsStreamEvent, TtsStreamHandle};
use super::voice_uplink_denoiser::VoiceUplinkDenoiser;

const TTS_WARMUP_TIMEOUT: Duration = Duration::from_secs(5);
const UPLINK_SCRATCH_BYTES: usize = 3_200;

/// 将独立 ASR 传输与可选会话级流式 TTS 句柄合成一路全双工 [`HostTransport`]。
pub(super) struct DuplexVoiceTransport {
    asr: BoxedTransport,
    tts: Option<TtsStreamHandle>,
    metrics: Arc<VoiceMetrics>,
    denoiser: VoiceUplinkDenoiser,
    denoised_pcm: Vec<u8>,
    asr_frame_buf: Vec<u8>,
    pending: VecDeque<Frame>,
    tts_active_epoch: Option<u32>,
    closed: bool,
}

impl DuplexVoiceTransport {
    /// 构建双工语音传输；`tts` 为空时仅保留语音识别，播报收尾自动退回纯 `AudioEnd`。
    pub(super) fn new(
        asr: BoxedTransport,
        tts: Option<TtsStreamHandle>,
        metrics: Arc<VoiceMetrics>,
    ) -> Self {
        Self {
            asr,
            tts,
            metrics,
            denoiser: VoiceUplinkDenoiser::new(),
            denoised_pcm: Vec::with_capacity(UPLINK_SCRATCH_BYTES),
            asr_frame_buf: Vec::with_capacity(UPLINK_SCRATCH_BYTES + 1),
            pending: VecDeque::new(),
            tts_active_epoch: None,
            closed: false,
        }
    }

    fn poll_tts_nonblocking(&mut self) -> Option<Frame> {
        let event = self.tts.as_ref()?.try_recv()?;
        Some(self.map_tts_event(event))
    }

    fn map_tts_event(&mut self, event: TtsStreamEvent) -> Frame {
        match event {
            TtsStreamEvent::Audio { epoch, seq, pcm } => Frame::AudioOut {
                epoch,
                seq,
                audio: pcm,
            },
            TtsStreamEvent::CueAudio { cue_id, seq, pcm } => Frame::CueAudio {
                cue_id,
                seq,
                audio: pcm,
            },
            TtsStreamEvent::AudioEnd { epoch } => {
                if self.tts_active_epoch == Some(epoch) {
                    self.tts_active_epoch = None;
                }
                Frame::Control(Control::AudioEnd(AudioEnd { epoch }))
            }
            TtsStreamEvent::CueStatus { cached } => Frame::Control(Control::CueStatus(CueStatus {
                cached,
                disabled_reason: None,
            })),
            TtsStreamEvent::Error { code, stage } => Frame::Control(Control::Error(
                axon_voice_bridge::axon_voice_protocol::ErrorMsg {
                    code,
                    stage: stage.to_owned(),
                    retryable: true,
                    detail: Some(axon_voice_bridge::axon_voice_protocol::ErrorDetail {
                        family: Some("tts".to_owned()),
                        ..Default::default()
                    }),
                },
            )),
        }
    }
}

impl HostTransport for DuplexVoiceTransport {
    fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        match control {
            Control::Warmup(_) => {
                // 预热阶段并行预建 TTS 与 ASR 连接（§4.8 P6），TTS 失败降级而不阻断 ASR。
                let tts_warmup = self.tts.as_ref().and_then(TtsStreamHandle::start_warmup);
                let asr_result = self.asr.send_control(control);
                if let Some(rx) = tts_warmup
                    && let Ok(Ok(ms)) = rx.recv_timeout(TTS_WARMUP_TIMEOUT)
                {
                    self.metrics.set_tts_warmup_ms(ms);
                }
                asr_result
            }
            Control::Speak(speak) => {
                if let Some(tts) = self.tts.as_ref() {
                    self.tts_active_epoch = Some(speak.epoch);
                    tts.speak(speak.epoch, speak.text.clone(), speak.style.clone());
                }
                Ok(())
            }
            Control::SpeakFinish(finish) => {
                if let Some(tts) = self.tts.as_ref() {
                    tts.finish_turn(finish.epoch);
                } else {
                    self.pending
                        .push_back(Frame::Control(Control::AudioEnd(AudioEnd {
                            epoch: finish.epoch,
                        })));
                }
                Ok(())
            }
            Control::CueSpeak(cue) => {
                if let Some(tts) = self.tts.as_ref() {
                    tts.cue_speak(cue.cue_id, cue.kind.clone(), cue.text.clone());
                }
                Ok(())
            }
            Control::Cancel(cancel) => {
                if let Some(tts) = self.tts.as_ref() {
                    tts.cancel();
                }
                self.tts_active_epoch = None;
                if cancel.reason != "turn_end" {
                    self.denoiser.reset();
                    let _ = self.asr.send_control(control);
                }
                Ok(())
            }
            Control::SessionStart(_) => {
                self.denoiser.reset();
                self.asr.send_control(control)
            }
            Control::UtteranceEnd(_) => {
                self.denoised_pcm.clear();
                self.denoiser.flush_remainder(&mut self.denoised_pcm);
                if !self.denoised_pcm.is_empty() {
                    encode_audio_in_into(&self.denoised_pcm, &mut self.asr_frame_buf)
                        .map_err(|error| TransportError::Write(format!("管道帧非法：{error}")))?;
                    self.asr.send_bytes(&self.asr_frame_buf)?;
                }
                self.asr.send_control(control)
            }
            Control::Close => {
                if let Some(tts) = self.tts.take() {
                    tts.shutdown();
                }
                self.tts_active_epoch = None;
                self.closed = true;
                self.asr.send_control(control)
            }
            other => self.asr.send_control(other),
        }
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if self.closed {
            return Err(TransportError::Closed);
        }
        let pcm = decode_audio_in_slice(bytes)
            .map_err(|error| TransportError::Write(format!("管道帧非法：{error}")))?;
        self.denoised_pcm.clear();
        self.denoiser.process_pcm(pcm, &mut self.denoised_pcm);
        if self.denoised_pcm.is_empty() {
            return Ok(());
        }
        encode_audio_in_into(&self.denoised_pcm, &mut self.asr_frame_buf)
            .map_err(|error| TransportError::Write(format!("管道帧非法：{error}")))?;
        self.asr.send_bytes(&self.asr_frame_buf)
    }

    fn recv(&mut self, timeout: Duration) -> Result<Frame, TransportError> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        if self.closed {
            return Err(TransportError::Closed);
        }
        if let Some(frame) = self.poll_tts_nonblocking() {
            return Ok(frame);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::Timeout);
            }
            if self.tts_active_epoch.is_some()
                && let Some(tts) = self.tts.as_ref()
                && let Some(event) = tts.recv_timeout(remaining.min(Duration::from_millis(5)))
            {
                return Ok(self.map_tts_event(event));
            }
            let asr_wait = if self.tts_active_epoch.is_some() {
                remaining.min(Duration::from_millis(5))
            } else {
                remaining.min(Duration::from_millis(25))
            };
            let t0 = Instant::now();
            match self.asr.recv(asr_wait) {
                Ok(frame) => return Ok(frame),
                Err(TransportError::Timeout) => {
                    if let Some(frame) = self.poll_tts_nonblocking() {
                        return Ok(frame);
                    }
                    // 当识别通道暂时无开放连接（空闲/播报间隙）时会瞬时超时，需小睡避开空转。
                    if t0.elapsed() < Duration::from_millis(1) {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(TransportError::Timeout);
                        }
                        if self.tts_active_epoch.is_some()
                            && let Some(tts) = self.tts.as_ref()
                        {
                            if let Some(event) =
                                tts.recv_timeout(left.min(Duration::from_millis(5)))
                            {
                                return Ok(self.map_tts_event(event));
                            }
                        } else {
                            std::thread::sleep(left.min(Duration::from_millis(25)));
                        }
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn heartbeat_ok(&self, now: Instant) -> bool {
        !self.closed && self.asr.heartbeat_ok(now)
    }

    fn alive(&mut self) -> bool {
        !self.closed && self.asr.alive()
    }

    fn terminate(&mut self) -> Option<i32> {
        if let Some(tts) = self.tts.take() {
            tts.shutdown();
        }
        self.asr.terminate()
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Some(tts) = self.tts.take() {
            tts.shutdown();
        }
        self.asr.shutdown();
    }
}

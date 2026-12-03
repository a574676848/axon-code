//! 语音上行链路纯本地神经降噪（16 kHz PCM <-> 48 kHz RNNoise -> 16 kHz PCM）。
//!
//! 直接内置纯 Rust `nnnoiseless`（衍生自 Xiph RNNoise，权重内嵌，三平台零外部模型文件），
//! 对来自麦克风的 16 kHz 单声道 s16le PCM 做跨帧有状态 3x 升采样（4 点 Catmull-Rom）、
//! 神经网络降噪与 5 抽头 Bartlett 抗混叠降采样，仅抑制稳态与突发环境噪音，不做 VAD 丢帧拦截。

use nnnoiseless::{DenoiseState, FRAME_SIZE as RNNOISE_FRAME_SIZE};

/// 语音链路输入与输出协议采样率（Hz）。
const SAMPLE_RATE_16K: usize = 16_000;
/// 每 10 ms 帧对应的 16 kHz 采样点数（与 48 kHz 下的 `RNNOISE_FRAME_SIZE = 480` 严格 1:3 对应）。
const FRAME_SAMPLES_16K: usize = SAMPLE_RATE_16K / 100;
/// 每 10 ms 帧对应的 16 kHz 单声道 s16le 字节数。
const FRAME_BYTES_16K: usize = FRAME_SAMPLES_16K * 2;
/// 4 点 Catmull-Rom 插值的 1/3 与 2/3 相位。
const THIRD: f32 = 1.0 / 3.0;
const TWO_THIRDS: f32 = 2.0 / 3.0;

/// 语音上行 16 kHz PCM 神经降噪器（按会话持有状态，热路径零堆分配）。
pub(super) struct VoiceUplinkDenoiser {
    denoiser: Box<DenoiseState<'static>>,
    pending_bytes: Vec<u8>,
    up_hist: [f32; 3],
    down_hist: [f32; 2],
    in_16k: [f32; FRAME_SAMPLES_16K],
    in_48k: [f32; RNNOISE_FRAME_SIZE],
    out_48k: [f32; RNNOISE_FRAME_SIZE],
}

impl VoiceUplinkDenoiser {
    /// 构建降噪器；初始化 48 kHz RNNoise 状态与跨帧重采样历史。
    pub(super) fn new() -> Self {
        Self {
            denoiser: DenoiseState::new(),
            pending_bytes: Vec::with_capacity(FRAME_BYTES_16K * 2),
            up_hist: [0.0; 3],
            down_hist: [0.0; 2],
            in_16k: [0.0; FRAME_SAMPLES_16K],
            in_48k: [0.0; RNNOISE_FRAME_SIZE],
            out_48k: [0.0; RNNOISE_FRAME_SIZE],
        }
    }

    /// 喂入任意长度的 16 kHz 单声道 s16le PCM，将降噪后的完整 10 ms 帧追加到 `out`。
    ///
    /// 不足 10 ms（320 字节）的尾片保留在内部缓冲，等待下一批音频拼满后处理，
    /// 或在句末由 [`Self::flush_remainder`] 补零冲刷并按原有效长度截断输出。
    pub(super) fn process_pcm(&mut self, pcm: &[u8], out: &mut Vec<u8>) {
        if pcm.is_empty() {
            return;
        }
        self.pending_bytes.extend_from_slice(pcm);
        let full_bytes = (self.pending_bytes.len() / FRAME_BYTES_16K) * FRAME_BYTES_16K;
        if full_bytes == 0 {
            return;
        }
        out.reserve(full_bytes);
        let mut offset = 0usize;
        while offset < full_bytes {
            self.process_one_frame_at(offset, out);
            offset += FRAME_BYTES_16K;
        }
        self.pending_bytes.drain(..full_bytes);
    }

    /// 句末冲刷不足一帧的残余样本（补零推理后只写出原有整采样字节数，保持总字节守恒）。
    pub(super) fn flush_remainder(&mut self, out: &mut Vec<u8>) {
        let valid_bytes = (self.pending_bytes.len() / 2) * 2;
        if valid_bytes == 0 {
            self.pending_bytes.clear();
            return;
        }
        self.pending_bytes.truncate(valid_bytes);
        self.pending_bytes.resize(FRAME_BYTES_16K, 0);
        let before = out.len();
        out.reserve(FRAME_BYTES_16K);
        self.process_one_frame_at(0, out);
        out.truncate(before + valid_bytes);
        self.pending_bytes.clear();
    }

    /// 重置重采样历史与 RNNoise 隐状态（用于新会话或取消后清场）。
    pub(super) fn reset(&mut self) {
        self.pending_bytes.clear();
        self.up_hist = [0.0; 3];
        self.down_hist = [0.0; 2];
        self.denoiser = DenoiseState::new();
    }

    fn process_one_frame_at(&mut self, byte_offset: usize, out: &mut Vec<u8>) {
        for (idx, dst) in self.in_16k.iter_mut().enumerate() {
            let pos = byte_offset + idx * 2;
            let sample = i16::from_le_bytes([self.pending_bytes[pos], self.pending_bytes[pos + 1]]);
            // `nnnoiseless` 明确要求输入幅度与 16-bit PCM 对齐（-32768..=32767），不能除以 32768。
            *dst = f32::from(sample);
        }

        // 有状态 16k -> 48k Catmull-Rom 3x 升采样（携带 3 点历史以消除 10 ms 帧边界阶跃）。
        for (idx, &sample) in self.in_16k.iter().enumerate() {
            let [p0, p1, p2] = self.up_hist;
            let base = idx * 3;
            self.in_48k[base] = p1;
            self.in_48k[base + 1] = catmull_rom(p0, p1, p2, sample, THIRD);
            self.in_48k[base + 2] = catmull_rom(p0, p1, p2, sample, TWO_THIRDS);
            self.up_hist = [p1, p2, sample];
        }

        let _vad_prob = self.denoiser.process_frame(&mut self.out_48k, &self.in_48k);

        // 5 抽头对称 Bartlett FIR [1, 2, 3, 2, 1] / 9 抗混叠降采样回 16 kHz s16le。
        for k in 0..FRAME_SAMPLES_16K {
            let filtered = if k == 0 {
                (self.down_hist[0]
                    + 2.0 * self.down_hist[1]
                    + 3.0 * self.out_48k[0]
                    + 2.0 * self.out_48k[1]
                    + self.out_48k[2])
                    / 9.0
            } else {
                let c = k * 3;
                (self.out_48k[c - 2]
                    + 2.0 * self.out_48k[c - 1]
                    + 3.0 * self.out_48k[c]
                    + 2.0 * self.out_48k[c + 1]
                    + self.out_48k[c + 2])
                    / 9.0
            };
            let quantized = filtered
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            out.extend_from_slice(&quantized.to_le_bytes());
        }
        self.down_hist = [
            self.out_48k[RNNOISE_FRAME_SIZE - 2],
            self.out_48k[RNNOISE_FRAME_SIZE - 1],
        ];
    }
}

#[inline]
fn catmull_rom(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use axon_voice_bridge::axon_voice_protocol::{
        Control, Frame, SessionStart, UtteranceEnd, decode_frame, encode_audio_in,
    };
    use axon_voice_bridge::{HostTransport, TransportError};

    use super::{FRAME_BYTES_16K, SAMPLE_RATE_16K, VoiceUplinkDenoiser};
    use crate::infrastructure::gateway_http::gateway_voice_metrics::VoiceMetrics;
    use crate::infrastructure::gateway_http::voice_duplex_transport::DuplexVoiceTransport;

    fn pcm_rms(pcm: &[u8]) -> f64 {
        let mut sum = 0.0f64;
        let mut count = 0usize;
        for &chunk in pcm.as_chunks::<2>().0 {
            let sample = f64::from(i16::from_le_bytes([chunk[0], chunk[1]]));
            sum += sample * sample;
            count += 1;
        }
        if count == 0 {
            0.0
        } else {
            (sum / count as f64).sqrt()
        }
    }

    fn white_noise_pcm(sample_count: usize, amplitude: f64) -> Vec<u8> {
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        let mut out = Vec::with_capacity(sample_count * 2);
        for _ in 0..sample_count {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let raw = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
            let unit = ((raw >> 11) as f64 / ((1u64 << 53) as f64)) * 2.0 - 1.0;
            let sample = (unit * amplitude).clamp(-32767.0, 32767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn voiced_harmonic_pcm(sample_count: usize, amplitude: f64) -> Vec<u8> {
        let mut out = Vec::with_capacity(sample_count * 2);
        for idx in 0..sample_count {
            let t = idx as f64 / SAMPLE_RATE_16K as f64;
            let wave = 0.45 * (TAU * 160.0 * t).sin()
                + 0.30 * (TAU * 320.0 * t).sin()
                + 0.15 * (TAU * 480.0 * t).sin()
                + 0.10 * (TAU * 640.0 * t).sin();
            let sample = (wave * amplitude).clamp(-32767.0, 32767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    #[test]
    fn steady_broadband_noise_is_attenuated() {
        let mut denoiser = VoiceUplinkDenoiser::new();
        let noise = white_noise_pcm(SAMPLE_RATE_16K + SAMPLE_RATE_16K / 2, 1_400.0);
        let mut denoised = Vec::new();
        denoiser.process_pcm(&noise, &mut denoised);

        let tail_start = SAMPLE_RATE_16K * 2;
        let in_rms = pcm_rms(&noise[tail_start..]);
        let out_rms = pcm_rms(&denoised[tail_start..]);
        assert!(
            out_rms < in_rms * 0.30,
            "稳态宽带噪音应被显著抑制: in_rms={in_rms:.1}, out_rms={out_rms:.1}"
        );
    }

    #[test]
    fn voiced_harmonic_signal_is_preserved() {
        let mut denoiser = VoiceUplinkDenoiser::new();
        let speech = voiced_harmonic_pcm(SAMPLE_RATE_16K + SAMPLE_RATE_16K / 2, 6_000.0);
        let mut denoised = Vec::new();
        denoiser.process_pcm(&speech, &mut denoised);

        let tail_start = SAMPLE_RATE_16K * 2;
        let in_rms = pcm_rms(&speech[tail_start..]);
        let out_rms = pcm_rms(&denoised[tail_start..]);
        assert!(
            out_rms > in_rms * 0.50,
            "清晰谐波语音必须保留主能量: in_rms={in_rms:.1}, out_rms={out_rms:.1}"
        );
    }

    #[test]
    fn arbitrary_chunks_and_flush_preserve_exact_length() {
        let mut denoiser = VoiceUplinkDenoiser::new();
        // 非 320 B 整数倍长度，覆盖非整帧尾片在 flush_remainder 前后的精确字节守恒。
        let input = voiced_harmonic_pcm(SAMPLE_RATE_16K / 2 + 53, 4_000.0);
        let mut out = Vec::new();
        let mut offset = 0usize;
        let pattern = [77usize, 500, 3_200, 129, 319, 640];
        let mut step = 0usize;
        while offset < input.len() {
            let take = pattern[step % pattern.len()].min(input.len() - offset);
            denoiser.process_pcm(&input[offset..offset + take], &mut out);
            offset += take;
            step += 1;
        }
        assert!(out.len() < input.len());
        denoiser.flush_remainder(&mut out);
        assert_eq!(out.len(), input.len(), "冲刷后总字节数必须严格守恒");

        // 重置后切到新轮次也不受前一轮零头影响。
        denoiser.process_pcm(&[1u8; 11], &mut out);
        denoiser.reset();
        let mut fresh = Vec::new();
        denoiser.process_pcm(&input[..FRAME_BYTES_16K], &mut fresh);
        assert_eq!(fresh.len(), FRAME_BYTES_16K);
    }

    struct CapturingAsrTransport {
        received_pcm: Arc<Mutex<Vec<u8>>>,
        utterance_ends: Arc<Mutex<Vec<u32>>>,
    }

    impl HostTransport for CapturingAsrTransport {
        fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
            if let Control::UtteranceEnd(end) = control {
                self.utterance_ends.lock().unwrap().push(end.utterance_seq);
            }
            Ok(())
        }

        fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
            if let Frame::AudioIn(samples) = decode_frame(bytes).expect("合法上行帧") {
                self.received_pcm
                    .lock()
                    .unwrap()
                    .extend_from_slice(&samples);
            }
            Ok(())
        }

        fn recv(&mut self, _timeout: Duration) -> Result<Frame, TransportError> {
            Err(TransportError::Timeout)
        }

        fn heartbeat_ok(&self, _now: Instant) -> bool {
            true
        }

        fn alive(&mut self) -> bool {
            true
        }

        fn terminate(&mut self) -> Option<i32> {
            None
        }

        fn shutdown(&mut self) {}
    }

    #[test]
    fn duplex_transport_denoises_and_forwards_all_frames() {
        let received_pcm = Arc::new(Mutex::new(Vec::new()));
        let utterance_ends = Arc::new(Mutex::new(Vec::new()));
        let asr = Box::new(CapturingAsrTransport {
            received_pcm: Arc::clone(&received_pcm),
            utterance_ends: Arc::clone(&utterance_ends),
        });
        let mut duplex = DuplexVoiceTransport::new(asr, None, Arc::new(VoiceMetrics::default()));
        duplex
            .send_control(&Control::SessionStart(SessionStart {
                session_id: "s-denoise".to_owned(),
                mode: "full_duplex".to_owned(),
                lang: "zh".to_owned(),
                hot_words: Vec::new(),
                sample_rate: 16_000,
            }))
            .expect("SessionStart 应成功");

        // 1.5 秒噪声按不均匀片（含 < 320B 小片）上行，验证不做 VAD 拦截且末尾全部转发。
        let noise = white_noise_pcm(SAMPLE_RATE_16K + SAMPLE_RATE_16K / 2, 1_400.0);
        for chunk in noise.chunks(2_500) {
            let frame = encode_audio_in(chunk).expect("AudioIn 编码");
            duplex.send_bytes(&frame).expect("send_bytes 应成功");
        }
        duplex
            .send_control(&Control::UtteranceEnd(UtteranceEnd { utterance_seq: 1 }))
            .expect("UtteranceEnd 应成功");

        let captured = received_pcm.lock().unwrap();
        assert_eq!(
            captured.len(),
            noise.len(),
            "纯降噪路径不做 VAD 丢帧，全部字节均应直达 ASR"
        );
        let tail_start = SAMPLE_RATE_16K * 2;
        assert!(pcm_rms(&captured[tail_start..]) < pcm_rms(&noise[tail_start..]) * 0.30);
        assert_eq!(&*utterance_ends.lock().unwrap(), &[1]);
    }
}

//! 24 kHz -> 16 kHz 流式降采样器（3:2 精确比率、跨分片零接缝、缓冲区复用）。
//!
//! 火山引擎与阿里百炼流式 TTS 均输出 24 kHz 单声道 16-bit PCM，而 Axon 下行协议
//! `0x02` 与前端 `streamPlayer` 固定消费 16 kHz。本模块在热路径上直接复用调用方
//! 缓冲区（零堆分配），并跨音频分片保留奇数残余字节与 3 样本窗口余量（§4.8 P1/P5）。

/// 3:2 降采样输出到调用方缓冲（每 3 个 24 kHz 样本产出 2 个 16 kHz 样本）。
#[derive(Debug)]
pub(super) struct Resampler24kTo16k {
    /// 上一分片尾部残留的半个样本字节。
    pending_byte: Option<u8>,
    /// 尚未凑满 3 个输入样本的滑窗。
    pending_samples: [i16; 3],
    /// `pending_samples` 中当前有效样本数（`0..=2`）。
    pending_len: usize,
    /// 流首分片是否需要检查并剥离 44 字节 RIFF/WAVE 头。
    strip_riff_pending: bool,
}

impl Default for Resampler24kTo16k {
    fn default() -> Self {
        Self::new()
    }
}

impl Resampler24kTo16k {
    /// 创建处于初始态的流式重采样器。
    pub(super) const fn new() -> Self {
        Self {
            pending_byte: None,
            pending_samples: [0; 3],
            pending_len: 0,
            strip_riff_pending: true,
        }
    }

    /// 重置内部状态以便下一轮复用。
    pub(super) fn reset(&mut self) {
        self.pending_byte = None;
        self.pending_samples = [0; 3];
        self.pending_len = 0;
        self.strip_riff_pending = true;
    }

    /// 推入一块 24 kHz s16le 字节并把重采样后的 16 kHz s16le 写入 `out`。
    ///
    /// 调用前会清空 `out`，只要 `out` 已预分配足够容量便不会产生堆分配。
    pub(super) fn push_into(&mut self, input_s16le: &[u8], out: &mut Vec<u8>) {
        out.clear();
        if input_s16le.is_empty() {
            return;
        }
        let mut data = input_s16le;
        if self.strip_riff_pending {
            self.strip_riff_pending = false;
            if data.len() >= 44 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
                data = &data[44..];
            }
        }
        if data.is_empty() {
            return;
        }
        if let Some(first) = self.pending_byte.take() {
            let sample = i16::from_le_bytes([first, data[0]]);
            self.push_sample(sample, out);
            data = &data[1..];
        }
        let (pairs, remainder) = data.as_chunks::<2>();
        for &[lo, hi] in pairs {
            self.push_sample(i16::from_le_bytes([lo, hi]), out);
        }
        if let &[rem] = remainder {
            self.pending_byte = Some(rem);
        }
    }

    /// 流结束时冲刷残留不足 3 个的 24 kHz 样本并重置状态。
    pub(super) fn flush_into(&mut self, out: &mut Vec<u8>) {
        out.clear();
        self.pending_byte = None;
        if self.pending_len == 1 {
            out.extend_from_slice(&self.pending_samples[0].to_le_bytes());
        } else if self.pending_len == 2 {
            let s0 = self.pending_samples[0];
            let s1 = self.pending_samples[1];
            let avg = ((i32::from(s0) + i32::from(s1)) / 2) as i16;
            out.extend_from_slice(&s0.to_le_bytes());
            out.extend_from_slice(&avg.to_le_bytes());
        }
        self.pending_len = 0;
        self.strip_riff_pending = true;
    }

    #[inline]
    fn push_sample(&mut self, sample: i16, out: &mut Vec<u8>) {
        self.pending_samples[self.pending_len] = sample;
        self.pending_len += 1;
        if self.pending_len == 3 {
            let s0 = self.pending_samples[0];
            let s1 = self.pending_samples[1];
            let s2 = self.pending_samples[2];
            let avg = ((i32::from(s1) + i32::from(s2)) / 2) as i16;
            out.extend_from_slice(&s0.to_le_bytes());
            out.extend_from_slice(&avg.to_le_bytes());
            self.pending_len = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Resampler24kTo16k;

    fn encode_samples(samples: &[i16]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for &sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn converts_24k_one_second_to_exact_16k_samples() {
        let input: Vec<i16> = (0..24_000)
            .map(|idx| ((idx * 37) % 10_000) as i16)
            .collect();
        let raw = encode_samples(&input);
        let mut resampler = Resampler24kTo16k::new();
        let mut out = Vec::with_capacity(32_000);
        resampler.push_into(&raw, &mut out);
        assert_eq!(out.len(), 16_000 * 2);
        let mut tail = Vec::new();
        resampler.flush_into(&mut tail);
        assert!(tail.is_empty(), "整三倍数输入不得留残余");
    }

    #[test]
    fn arbitrary_chunk_splits_match_single_pass_byte_for_byte() {
        let samples: Vec<i16> = (-120..213).map(|v| (v * 100) as i16).collect();
        let raw = encode_samples(&samples);

        let mut whole = Resampler24kTo16k::new();
        let mut expected = Vec::new();
        let mut chunk_out = Vec::new();
        whole.push_into(&raw, &mut chunk_out);
        expected.extend_from_slice(&chunk_out);
        whole.flush_into(&mut chunk_out);
        expected.extend_from_slice(&chunk_out);

        for step in [1usize, 3, 5, 7, 13] {
            let mut streamed = Resampler24kTo16k::new();
            let mut actual = Vec::new();
            for piece in raw.chunks(step) {
                streamed.push_into(piece, &mut chunk_out);
                actual.extend_from_slice(&chunk_out);
            }
            streamed.flush_into(&mut chunk_out);
            actual.extend_from_slice(&chunk_out);
            assert_eq!(
                actual, expected,
                "按 {step} 字节切分必须与整块结果逐字节一致"
            );
        }
    }

    #[test]
    fn strips_leading_riff_wave_header_and_reuses_buffer_capacity() {
        let mut wav = b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec();
        wav.extend_from_slice(&[0u8; 28]); // 补满 44 字节 RIFF/WAVE 头
        let pcm = encode_samples(&[100, 200, 300, 400, 500, 600]);
        wav.extend_from_slice(&pcm);

        let mut resampler = Resampler24kTo16k::new();
        let mut out = Vec::with_capacity(4096);
        let cap = out.capacity();
        resampler.push_into(&wav, &mut out);
        assert_eq!(out, encode_samples(&[100, 250, 400, 550]));

        let stream_piece = encode_samples(&[10, 20, 30, 40, 50, 60]);
        for _ in 0..1_000 {
            resampler.push_into(&stream_piece, &mut out);
        }
        assert_eq!(out.capacity(), cap, "热路径复用缓冲不得发生堆扩容");
    }

    #[test]
    fn empty_leading_chunk_does_not_disarm_riff_header_stripping() {
        let mut wav = b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec();
        wav.extend_from_slice(&[0u8; 28]);
        wav.extend_from_slice(&encode_samples(&[100, 200, 300]));

        let mut resampler = Resampler24kTo16k::new();
        let mut out = Vec::new();
        resampler.push_into(&[], &mut out);
        assert!(out.is_empty());
        resampler.push_into(&wav, &mut out);
        assert_eq!(out, encode_samples(&[100, 250]));
    }
}

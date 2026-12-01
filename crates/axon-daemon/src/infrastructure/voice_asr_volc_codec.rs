//! 火山流式识别二进制帧编解码与结果辅助。

use std::io::Read as _;
use std::io::Write as _;

use axon_voice_bridge::TransportError;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

/// 协议版本 1。
pub(super) const PROTOCOL_VERSION: u8 = 0b0001;
/// 固定 4 字节头。
pub(super) const HEADER_SIZE: u8 = 0b0001;
/// 完整客户端请求。
pub(super) const MT_FULL_REQUEST: u8 = 0b0001;
/// 仅音频请求。
pub(super) const MT_AUDIO_ONLY: u8 = 0b0010;
/// 服务端完整响应。
pub(super) const MT_SERVER_RESPONSE: u8 = 0b1001;
/// 服务端确认。
pub(super) const MT_SERVER_ACK: u8 = 0b1011;
/// 服务端错误。
pub(super) const MT_SERVER_ERROR: u8 = 0b1111;
/// 带正序号。
pub(super) const FLAG_POSITIVE_SEQ: u8 = 0b0001;
/// 末帧且不带序号。
pub(super) const FLAG_LAST_NO_SEQ: u8 = 0b0010;
/// 末帧且带序号。
pub(super) const FLAG_LAST_WITH_SEQ: u8 = 0b0011;
/// JSON 序列化。
pub(super) const SERIALIZATION_JSON: u8 = 0b0001;
/// 不序列化（音频体）。
pub(super) const SERIALIZATION_NONE: u8 = 0b0000;
/// gzip 压缩。
pub(super) const COMPRESSION_GZIP: u8 = 0b0001;
/// 不压缩。
pub(super) const COMPRESSION_NONE: u8 = 0b0000;

/// 构造 4 字节协议头。
pub(super) fn header(message_type: u8, flags: u8, serialization: u8, compression: u8) -> Vec<u8> {
    vec![
        (PROTOCOL_VERSION << 4) | HEADER_SIZE,
        (message_type << 4) | flags,
        (serialization << 4) | compression,
        0x00,
    ]
}

pub(super) fn audio_frame_into(
    frame: &mut Vec<u8>,
    pcm: &[u8],
    seq: i32,
    last: bool,
) -> Result<(), TransportError> {
    frame.clear();
    let (body, compression) = if pcm.is_empty() {
        (Vec::new(), COMPRESSION_NONE)
    } else {
        (gzip(pcm)?, COMPRESSION_GZIP)
    };
    let flags = if last {
        FLAG_LAST_WITH_SEQ
    } else {
        FLAG_POSITIVE_SEQ
    };
    frame.extend_from_slice(&header(
        MT_AUDIO_ONLY,
        flags,
        SERIALIZATION_NONE,
        compression,
    ));
    frame.extend_from_slice(&seq.to_be_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(())
}

/// 组装一片上行音频帧。
///
/// 空载荷不能标 gzip：服务端会按标志去解压空 body，报 `ungzip payload: EOF`
/// （`asr_45000000`）并拒绝整条请求。
#[cfg(test)]
pub(super) fn audio_frame(pcm: &[u8], seq: i32, last: bool) -> Result<Vec<u8>, TransportError> {
    let mut frame = Vec::with_capacity(pcm.len() + 16);
    audio_frame_into(&mut frame, pcm, seq, last)?;
    Ok(frame)
}

pub(super) fn result_text(value: &serde_json::Value) -> String {
    value
        .get("result")
        .and_then(|result| result.get("text"))
        .and_then(|text| text.as_str())
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

/// gzip 压缩。
pub(super) fn gzip(bytes: &[u8]) -> Result<Vec<u8>, TransportError> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(bytes)
        .map_err(|error| TransportError::Write(format!("识别压缩失败：{error}")))?;
    encoder
        .finish()
        .map_err(|error| TransportError::Write(format!("识别压缩收尾失败：{error}")))
}

pub(super) fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 单帧服务端响应允许解压出的最大字节数（1 MiB），防止恶意畸形帧造成内存膨胀。
pub(super) const MAX_DECOMPRESSED_BYTES: usize = 1024 * 1024;

/// 读错误码与说明，尽力而为：解压失败时退回原始字节。
pub(super) fn read_error(bytes: &[u8], offset: usize, compression: u8) -> (u32, String) {
    let Some(code) = read_u32(bytes, offset) else {
        return (0, String::new());
    };
    let Some(size_offset) = offset.checked_add(4) else {
        return (code, String::new());
    };
    let Some(size) = read_u32(bytes, size_offset) else {
        return (code, String::new());
    };
    let Some(start) = offset.checked_add(8) else {
        return (code, String::new());
    };
    let Some(end) = start.checked_add(size as usize) else {
        return (code, String::new());
    };
    let Some(body) = bytes.get(start..end) else {
        return (code, String::new());
    };
    let raw = if compression == COMPRESSION_GZIP && !body.is_empty() {
        decompress_gzip_limited(body).unwrap_or_else(|_| body.to_vec())
    } else {
        body.to_vec()
    };
    (code, String::from_utf8_lossy(&raw).into_owned())
}

/// 有限容量的 gzip 解压，超出 `MAX_DECOMPRESSED_BYTES` 时显式拒绝。
pub(super) fn decompress_gzip_limited(body: &[u8]) -> Result<Vec<u8>, TransportError> {
    let mut decoder = GzDecoder::new(body).take(MAX_DECOMPRESSED_BYTES as u64 + 1);
    let mut out = Vec::with_capacity(body.len().min(MAX_DECOMPRESSED_BYTES));
    decoder
        .read_to_end(&mut out)
        .map_err(|error| TransportError::Read(format!("识别结果解压失败：{error}")))?;
    if out.len() > MAX_DECOMPRESSED_BYTES {
        return Err(TransportError::Read("识别结果解压体积超限".to_owned()));
    }
    Ok(out)
}

/// 取首句起点与末句终点；缺失时为 0。
pub(super) fn utterance_span(value: &serde_json::Value) -> (u64, u64) {
    let Some(items) = value
        .get("result")
        .and_then(|result| result.get("utterances"))
        .and_then(|items| items.as_array())
    else {
        return (0, 0);
    };
    let start = items
        .first()
        .and_then(|item| item.get("start_time"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let end = items
        .iter()
        .rev()
        .find_map(|item| item.get("end_time").and_then(serde_json::Value::as_u64))
        .unwrap_or(start);
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::{MAX_DECOMPRESSED_BYTES, decompress_gzip_limited, gzip};

    #[test]
    fn gzip_decompression_enforces_size_limit() {
        let ok_compressed = gzip(b"{\"result\":{\"text\":\"ok\"}}").expect("压缩应成功");
        let ok = decompress_gzip_limited(&ok_compressed).expect("正常大小应解压成功");
        assert_eq!(ok, b"{\"result\":{\"text\":\"ok\"}}");

        let oversized = vec![b'a'; MAX_DECOMPRESSED_BYTES + 64];
        let bomb = gzip(&oversized).expect("压缩应成功");
        assert!(
            decompress_gzip_limited(&bomb).is_err(),
            "超过 MAX_DECOMPRESSED_BYTES 必须拒绝"
        );
    }
}

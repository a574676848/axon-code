//! 隧道内层多路复用帧协议、四级优先级调度器与单流窗口背压控制。
//!
//! 帧线格式（定长 16 字节帧头 + 载荷）：
//! - `[0..2]`   magic (`0x4158`, `"AX"`)
//! - `[2]`      version (`1`)
//! - `[3]`      kind ([`FrameKind`])
//! - `[4]`      priority ([`StreamPriority`])
//! - `[5]`      flags (u8)
//! - `[6..8]`   reserved (`0`)
//! - `[8..12]`  stream_id (`u32`, big-endian)
//! - `[12..16]` payload_len (`u32`, big-endian)

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::error::ProtocolError;

/// 多路复用帧魔数 `"AX"`。
pub const MUX_MAGIC: [u8; 2] = *b"AX";
/// 当前多路复用协议版本号。
pub const MUX_VERSION: u8 = 1;
/// 帧头固定字节数。
pub const MUX_HEADER_LEN: usize = 16;
/// 单帧最大载荷上限（64 KiB），大文件或消息体由上层自动分片发送。
pub const MAX_MUX_PAYLOAD_LEN: usize = 64 * 1024;
/// 单条流初始流控窗口大小（256 KiB）。
pub const DEFAULT_STREAM_WINDOW: u32 = 256 * 1024;
/// 调度器总排队载荷上限（16 MiB），触发背压。
pub const DEFAULT_SCHEDULER_MAX_QUEUED_BYTES: usize = 16 * 1024 * 1024;
/// WebSocket 分片标志：二进制帧（否则为 UTF-8 文本帧）。
pub const WS_FLAG_BINARY: u8 = 0x01;
/// WebSocket 分片标志：消息结束片（FIN）。
pub const WS_FLAG_FIN: u8 = 0x80;
/// 控制优先级队列允许排队的最大帧数，防止控制面消息无界膨胀。
const MAX_CONTROL_QUEUE_FRAMES: usize = 4096;
/// 调度器允许跟踪的最大逻辑流窗口数。
const MAX_TRACKED_WINDOWS: usize = 1024;

/// 隧道逻辑流优先级：控制信令与实时语音高于交互请求与大附件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum StreamPriority {
    /// 最高优先级：心跳、窗口更新、路径切换确认与流重置。
    Control = 0,
    /// 高优先级：`/api/v1/voice` 实时双工语音帧。
    Voice = 1,
    /// 中优先级：常规 HTTP REST 与 `/gateway/v1/ws` 会话订阅帧。
    Interactive = 2,
    /// 低优先级：大文件/附件上传与历史批量分页。
    Bulk = 3,
}

impl StreamPriority {
    fn from_byte(byte: u8) -> Result<Self, ProtocolError> {
        match byte {
            0 => Ok(Self::Control),
            1 => Ok(Self::Voice),
            2 => Ok(Self::Interactive),
            3 => Ok(Self::Bulk),
            _ => Err(ProtocolError::InvalidFormat(format!("未知优先级：{byte}"))),
        }
    }
}

/// 多路复用帧类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum FrameKind {
    /// 打开一条新的逻辑流（载荷为 JSON [`StreamOpenRequest`]）。
    OpenStream = 1,
    /// 传输流数据分片（或 WebSocket/语音帧封装）。
    StreamData = 2,
    /// 半关闭流写端（EOF）。
    StreamClose = 3,
    /// 异常终止流。
    StreamReset = 4,
    /// 流控窗口补充（载荷为大端序 `u32` 增量字节数）。
    WindowUpdate = 5,
    /// 隧道保活 Ping。
    Ping = 6,
    /// 隧道保活 Pong。
    Pong = 7,
    /// UDP P2P 路径探测 / 切换通告。
    PathSwitch = 8,
    /// UDP P2P 路径切换确认。
    PathAck = 9,
}

impl FrameKind {
    fn from_byte(byte: u8) -> Result<Self, ProtocolError> {
        match byte {
            1 => Ok(Self::OpenStream),
            2 => Ok(Self::StreamData),
            3 => Ok(Self::StreamClose),
            4 => Ok(Self::StreamReset),
            5 => Ok(Self::WindowUpdate),
            6 => Ok(Self::Ping),
            7 => Ok(Self::Pong),
            8 => Ok(Self::PathSwitch),
            9 => Ok(Self::PathAck),
            _ => Err(ProtocolError::InvalidFormat(format!("未知帧类型：{byte}"))),
        }
    }
}

/// 逻辑流承载的上层协议类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamKind {
    /// HTTP/1.1 请求与响应（流结束后自动关闭）。
    Http,
    /// `/gateway/v1/ws` 双向 WebSocket 消息流。
    WebSocket,
    /// `/api/v1/voice` 高优先级语音双工流。
    Voice,
}

/// 打开逻辑流携带的元数据（在 AEAD 密文内部传递，中继完全不可见）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamOpenRequest {
    /// 协议类型。
    pub kind: StreamKind,
    /// HTTP 方法（WebSocket / Voice 填 `"GET"`）。
    pub method: String,
    /// 请求路径与查询串，例如 `"/api/v1/meta"`。
    pub path: String,
    /// 透传请求头（包含客户持有之普通 Key `Authorization: Bearer ...`）。
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

/// 逻辑流应答元数据（HTTP 响应状态码与响应头，或 WebSocket 101 建连确认）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamHttpResponseHead {
    /// HTTP 状态码（WebSocket 成功升级为 `101`）。
    pub status: u16,
    /// 响应头键值对列表。
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

/// 解码后的一条多路复用帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxFrame {
    /// 帧类型。
    pub kind: FrameKind,
    /// 调度优先级。
    pub priority: StreamPriority,
    /// 控制标志位（对 WebSocket 分帧可用于 `0 = Text`, `1 = Binary`, `2 = Close`）。
    pub flags: u8,
    /// 逻辑流标识；控制级帧用 `0`。
    pub stream_id: u32,
    /// 帧载荷。
    pub payload: Vec<u8>,
}

impl MuxFrame {
    /// 构造并序列化一条多路复用帧为字节。
    ///
    /// # Errors
    ///
    /// 载荷超过 [`MAX_MUX_PAYLOAD_LEN`] 时返回错误。
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        if self.payload.len() > MAX_MUX_PAYLOAD_LEN {
            return Err(ProtocolError::InvalidFormat(format!(
                "多路复用载荷超过上限：{} > {MAX_MUX_PAYLOAD_LEN}",
                self.payload.len()
            )));
        }
        let len_u32 = u32::try_from(self.payload.len())
            .map_err(|_| ProtocolError::InvalidFormat("载荷长度溢出".to_owned()))?;
        let mut out = Vec::with_capacity(MUX_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&MUX_MAGIC);
        out.push(MUX_VERSION);
        out.push(self.kind as u8);
        out.push(self.priority as u8);
        out.push(self.flags);
        out.extend_from_slice(&0_u16.to_be_bytes());
        out.extend_from_slice(&self.stream_id.to_be_bytes());
        out.extend_from_slice(&len_u32.to_be_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    /// 从精确字节切片解码单条多路复用帧。
    ///
    /// # Errors
    ///
    /// 魔数、版本、帧头长度或载荷长度不匹配时返回错误。
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() < MUX_HEADER_LEN {
            return Err(ProtocolError::InvalidFormat(
                "多路复用帧头不足 16 字节".to_owned(),
            ));
        }
        if bytes[..2] != MUX_MAGIC {
            return Err(ProtocolError::InvalidFormat(
                "多路复用帧魔数错误".to_owned(),
            ));
        }
        if bytes[2] != MUX_VERSION {
            return Err(ProtocolError::InvalidFormat(format!(
                "不支持的多路复用版本：{}",
                bytes[2]
            )));
        }
        let kind = FrameKind::from_byte(bytes[3])?;
        let priority = StreamPriority::from_byte(bytes[4])?;
        let flags = bytes[5];
        let stream_id = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let payload_len = usize::try_from(u32::from_be_bytes([
            bytes[12], bytes[13], bytes[14], bytes[15],
        ]))
        .map_err(|_| ProtocolError::InvalidFormat("帧长转换溢出".to_owned()))?;
        if payload_len > MAX_MUX_PAYLOAD_LEN {
            return Err(ProtocolError::InvalidFormat("帧载荷超限".to_owned()));
        }
        if bytes.len() != MUX_HEADER_LEN + payload_len {
            return Err(ProtocolError::InvalidFormat(
                "多路复用帧长度不完整".to_owned(),
            ));
        }
        Ok(Self {
            kind,
            priority,
            flags,
            stream_id,
            payload: bytes[MUX_HEADER_LEN..].to_vec(),
        })
    }

    /// 构造打开流控制帧，并依请求大小/路径自动分配默认优先级。
    ///
    /// # Errors
    ///
    /// JSON 序列化超限或格式错误时返回错误。
    pub fn open_stream(stream_id: u32, request: &StreamOpenRequest) -> Result<Self, ProtocolError> {
        let priority = match request.kind {
            StreamKind::Voice => StreamPriority::Voice,
            StreamKind::WebSocket => StreamPriority::Interactive,
            StreamKind::Http if request.path.starts_with("/api/v1/attachments") => {
                StreamPriority::Bulk
            }
            StreamKind::Http => StreamPriority::Interactive,
        };
        let payload = serde_json::to_vec(request).map_err(|error| {
            ProtocolError::InvalidFormat(format!("编码 OpenStream 失败：{error}"))
        })?;
        if payload.len() > MAX_MUX_PAYLOAD_LEN {
            return Err(ProtocolError::InvalidFormat(format!(
                "OpenStream 元数据超过上限：{} > {MAX_MUX_PAYLOAD_LEN}",
                payload.len()
            )));
        }
        Ok(Self {
            kind: FrameKind::OpenStream,
            priority,
            flags: 0,
            stream_id,
            payload,
        })
    }

    /// 构造 `WindowUpdate` 帧。
    #[must_use]
    pub fn window_update(stream_id: u32, delta: u32) -> Self {
        Self {
            kind: FrameKind::WindowUpdate,
            priority: StreamPriority::Control,
            flags: 0,
            stream_id,
            payload: delta.to_be_bytes().to_vec(),
        }
    }

    /// 解析 `WindowUpdate` 字节增量。
    ///
    /// # Errors
    ///
    /// 载荷不为 4 字节大端无符号整数时返回错误。
    pub fn parse_window_update(&self) -> Result<u32, ProtocolError> {
        if self.kind != FrameKind::WindowUpdate || self.payload.len() != 4 {
            return Err(ProtocolError::InvalidFormat(
                "WindowUpdate 载荷无效".to_owned(),
            ));
        }
        Ok(u32::from_be_bytes([
            self.payload[0],
            self.payload[1],
            self.payload[2],
            self.payload[3],
        ]))
    }

    /// 按 `MAX_MUX_PAYLOAD_LEN` 将大块数据切分为多个 [`FrameKind::StreamData`] 帧。
    #[must_use]
    pub fn chunk_stream_data(
        stream_id: u32,
        priority: StreamPriority,
        flags: u8,
        data: &[u8],
    ) -> Vec<Self> {
        if data.is_empty() {
            return vec![Self {
                kind: FrameKind::StreamData,
                priority,
                flags,
                stream_id,
                payload: Vec::new(),
            }];
        }
        data.chunks(MAX_MUX_PAYLOAD_LEN)
            .map(|slice| Self {
                kind: FrameKind::StreamData,
                priority,
                flags,
                stream_id,
                payload: slice.to_vec(),
            })
            .collect()
    }

    /// 按 `MAX_MUX_PAYLOAD_LEN` 切分 WebSocket 消息并只在最后一个分片设置 `WS_FLAG_FIN`。
    #[must_use]
    pub fn chunk_ws_message(
        stream_id: u32,
        priority: StreamPriority,
        is_binary: bool,
        data: &[u8],
    ) -> Vec<Self> {
        let base_flag = if is_binary { WS_FLAG_BINARY } else { 0 };
        if data.is_empty() {
            return vec![Self {
                kind: FrameKind::StreamData,
                priority,
                flags: base_flag | WS_FLAG_FIN,
                stream_id,
                payload: Vec::new(),
            }];
        }
        let chunks: Vec<&[u8]> = data.chunks(MAX_MUX_PAYLOAD_LEN).collect();
        let last_idx = chunks.len().saturating_sub(1);
        chunks
            .into_iter()
            .enumerate()
            .map(|(idx, slice)| Self {
                kind: FrameKind::StreamData,
                priority,
                flags: if idx == last_idx {
                    base_flag | WS_FLAG_FIN
                } else {
                    base_flag
                },
                stream_id,
                payload: slice.to_vec(),
            })
            .collect()
    }
}

/// 单流双向滑动窗口：记录对端可接收信用额度与本端已消费增量。
#[derive(Debug, Clone)]
pub struct FlowControlWindow {
    initial_window: u32,
    send_credit: u32,
    consumed_since_ack: u32,
}

impl FlowControlWindow {
    /// 以指定初始窗口大小初始化流控计数器。
    #[must_use]
    pub fn new(initial_window: u32) -> Self {
        let win = initial_window.max(MAX_MUX_PAYLOAD_LEN as u32);
        Self {
            initial_window: win,
            send_credit: win,
            consumed_since_ack: 0,
        }
    }

    /// 尝试扣除发送信用；信用不足返回 `false`，提示暂停入队并等待 `WindowUpdate`。
    pub fn try_consume_send(&mut self, bytes: usize) -> bool {
        let Ok(amount) = u32::try_from(bytes) else {
            return false;
        };
        if self.send_credit < amount {
            return false;
        }
        self.send_credit -= amount;
        true
    }

    /// 收到对端 `WindowUpdate` 时增加发送信用（防止 u32 溢出）。
    pub fn grant_send(&mut self, delta: u32) {
        self.send_credit = self.send_credit.saturating_add(delta);
    }

    /// 记录本端已消费的数据字节；达到初始窗口 50% 时返回建议发送的增量，并清零待确认计数。
    pub fn record_recv_consumed(&mut self, bytes: usize) -> Option<u32> {
        let amount = u32::try_from(bytes).unwrap_or(u32::MAX);
        self.consumed_since_ack = self.consumed_since_ack.saturating_add(amount);
        if self.consumed_since_ack >= self.initial_window / 2 {
            let ack = self.consumed_since_ack;
            self.consumed_since_ack = 0;
            Some(ack)
        } else {
            None
        }
    }

    /// 返回剩余发送信用字节数。
    #[must_use]
    pub fn available_send(&self) -> u32 {
        self.send_credit
    }
}

impl Default for FlowControlWindow {
    fn default() -> Self {
        Self::new(DEFAULT_STREAM_WINDOW)
    }
}

/// 四级严格优先级出队调度器：高优先级控制帧与语音帧永远优先出队。
#[derive(Debug)]
pub struct PriorityScheduler {
    queues: [VecDeque<MuxFrame>; 4],
    queued_bytes: usize,
    max_queued_bytes: usize,
    windows: HashMap<u32, FlowControlWindow>,
    default_window: u32,
}

impl PriorityScheduler {
    /// 构造默认配额的调度器。
    #[must_use]
    pub fn new(max_queued_bytes: usize, default_window: u32) -> Self {
        Self {
            queues: [
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
            ],
            queued_bytes: 0,
            max_queued_bytes: max_queued_bytes.max(MAX_MUX_PAYLOAD_LEN * 2),
            windows: HashMap::new(),
            default_window,
        }
    }

    /// 登记一条新流的发送窗口。
    pub fn register_stream(&mut self, stream_id: u32) {
        if !self.windows.contains_key(&stream_id) && self.windows.len() >= MAX_TRACKED_WINDOWS {
            return;
        }
        self.windows
            .entry(stream_id)
            .or_insert_with(|| FlowControlWindow::new(self.default_window));
    }

    /// 注销已关闭的流窗口。
    pub fn remove_stream(&mut self, stream_id: u32) {
        self.windows.remove(&stream_id);
    }

    /// 为已登记的活跃流补充发送信用（忽略未登记或已关闭流的迟到更新，避免分配脏条目）。
    pub fn credit_stream(&mut self, stream_id: u32, delta: u32) {
        if let Some(win) = self.windows.get_mut(&stream_id) {
            win.grant_send(delta);
        }
    }

    /// 尝试入队一帧，检查总缓冲区与对应流流控窗口背压。
    ///
    /// # Errors
    ///
    /// 总排队字节、控制队列上限或该流发送信用不足时返回 [`ProtocolError::BackpressureExceeded`]。
    pub fn enqueue(&mut self, frame: MuxFrame) -> Result<(), ProtocolError> {
        let frame_bytes = MUX_HEADER_LEN + frame.payload.len();
        if frame.priority == StreamPriority::Control {
            if self.queues[0].len() >= MAX_CONTROL_QUEUE_FRAMES {
                return Err(ProtocolError::BackpressureExceeded);
            }
        } else if self.queued_bytes.saturating_add(frame_bytes) > self.max_queued_bytes {
            return Err(ProtocolError::BackpressureExceeded);
        }
        if frame.kind == FrameKind::StreamData {
            if !self.windows.contains_key(&frame.stream_id)
                && self.windows.len() >= MAX_TRACKED_WINDOWS
            {
                return Err(ProtocolError::BackpressureExceeded);
            }
            let win = self
                .windows
                .entry(frame.stream_id)
                .or_insert_with(|| FlowControlWindow::new(self.default_window));
            if !win.try_consume_send(frame.payload.len()) {
                return Err(ProtocolError::BackpressureExceeded);
            }
        }
        let idx = frame.priority as usize;
        self.queued_bytes = self.queued_bytes.saturating_add(frame_bytes);
        self.queues[idx].push_back(frame);
        Ok(())
    }

    /// 是否存在尚未出队的待发帧。
    #[must_use]
    pub fn has_pending_frames(&self) -> bool {
        self.queues.iter().any(|queue| !queue.is_empty())
    }

    /// 按 `Control > Voice > Interactive > Bulk` 顺序取出下一待发帧。
    pub fn pop_next(&mut self) -> Option<MuxFrame> {
        for queue in &mut self.queues {
            if let Some(frame) = queue.pop_front() {
                let frame_bytes = MUX_HEADER_LEN + frame.payload.len();
                self.queued_bytes = self.queued_bytes.saturating_sub(frame_bytes);
                return Some(frame);
            }
        }
        None
    }

    /// 当前待发队列累计字节数。
    #[must_use]
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    /// 查询某流剩余可用发送窗口。
    #[must_use]
    pub fn stream_available_window(&self, stream_id: u32) -> Option<u32> {
        self.windows
            .get(&stream_id)
            .map(FlowControlWindow::available_send)
    }
}

impl Default for PriorityScheduler {
    fn default() -> Self {
        Self::new(DEFAULT_SCHEDULER_MAX_QUEUED_BYTES, DEFAULT_STREAM_WINDOW)
    }
}

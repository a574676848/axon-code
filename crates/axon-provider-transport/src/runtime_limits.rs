//! Provider transport 内部运行限制。

/// Provider 流式响应默认空闲超时：两个流事件之间允许的最长静默。
///
/// 该值只覆盖「响应流已经开始」之后的间隔；等响应头/首字节那一段由
/// [`PROVIDER_CALL_TTFT_TIMEOUT_MS`] 收口。
pub const PROVIDER_STREAM_IDLE_TIMEOUT_MS: u64 = 120_000;
/// Provider 调用等待响应首字节（TTFT）的上限。
///
/// 覆盖「请求已发出 → 收到响应头」这段：默认 300s 流空闲超时管不到这一段，
/// 上游零字节静默时调用会一直卡住。
pub const PROVIDER_CALL_TTFT_TIMEOUT_MS: u64 = 90_000;
/// Provider 调用上传阶段的上限：请求体交给传输层的时间预算。
pub const PROVIDER_CALL_UPLOAD_TIMEOUT_MS: u64 = 60_000;
/// Provider 调用进度回调的节拍。
pub const PROVIDER_CALL_PROGRESS_TICK_MS: u64 = 250;
/// Provider HTTP 建连超时时间。
pub const PROVIDER_HTTP_CONNECT_TIMEOUT_MS: u64 = 10_000;
/// Provider HTTP 空闲连接在池中的保留时间。
pub const PROVIDER_HTTP_POOL_IDLE_TIMEOUT_MS: u64 = 1_800_000;
/// Provider HTTP TCP keepalive 探测间隔。
pub const PROVIDER_HTTP_TCP_KEEPALIVE_MS: u64 = 60_000;
/// Provider WebSocket 建连超时时间，对齐 Codex。
pub const PROVIDER_WEBSOCKET_CONNECT_TIMEOUT_MS: u64 = 15_000;
/// Provider WebSocket 逻辑会话空闲保留时间。
pub const PROVIDER_WEBSOCKET_SESSION_IDLE_TIMEOUT_MS: u64 = 1_800_000;
/// Provider 限流桶的空闲回收周期。
pub const PROVIDER_RATE_BUCKET_IDLE_TIMEOUT_MS: u64 = 1_800_000;
/// Provider WebSocket 单条物理连接的最大复用寿命。
pub const PROVIDER_WEBSOCKET_CONNECTION_MAX_AGE_MS: u64 = 3_300_000;
/// Provider transport 取消轮询间隔。
/// Provider HTTP non-stream fallback 最大超时时间。
pub const PROVIDER_HTTP_NON_STREAM_FALLBACK_TIMEOUT_MS: u64 = 30_000;

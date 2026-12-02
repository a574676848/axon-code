//! Axon 零配置内网穿透协议库（纯 MIT 实现，零 `unsafe`）。
//!
//! 提供三块能力：
//! - [`crypto`] & [`noise`]：`Noise_IK_25519_ChaChaPoly_SHA256` 握手与传输/数据报防重放；
//! - [`mux`]：四级优先级多路复用流（HTTP/WebSocket/语音）与单流滑动窗口背压；
//! - [`relay_wire`]：无状态 Relay 信令、盲转发二进制帧与轻量 UDP 反射协议。

pub mod crypto;
pub mod error;
pub mod mux;
pub mod noise;
pub mod relay_wire;

pub use crypto::{
    FINGERPRINT_PREFIX, StaticKeypair, compute_register_host_proof, constant_time_equal,
    decode_public_key_b64, fingerprint_of_public_key, node_id_of_public_key,
    short_fingerprint_of_public_key, verify_fingerprint,
};
pub use error::ProtocolError;
pub use mux::{
    DEFAULT_SCHEDULER_MAX_QUEUED_BYTES, DEFAULT_STREAM_WINDOW, FlowControlWindow, FrameKind,
    MAX_MUX_PAYLOAD_LEN, MuxFrame, PriorityScheduler, StreamHttpResponseHead, StreamKind,
    StreamOpenRequest, StreamPriority, WS_FLAG_BINARY, WS_FLAG_FIN,
};
pub use noise::{
    CipherState, DatagramCipherState, InitiatorHandshake, NOISE_IK_PROTOCOL_NAME, NoiseTransport,
    ReplayWindow, ResponderHandshake, SeenEphemeralFilter,
};
pub use relay_wire::{
    MAX_RELAY_PACKET_LEN, RELAY_DATA_FRAME_HEADER_LEN, RelayControlMessage, TunnelPairingInfo,
    UdpCandidate, decode_relay_data_frame, decode_udp_reflect_request, decode_udp_reflect_response,
    encode_relay_data_frame, encode_udp_reflect_request, encode_udp_reflect_response,
};

#[cfg(test)]
#[path = "mux_tests.rs"]
mod mux_tests;
#[cfg(test)]
#[path = "noise_tests.rs"]
mod noise_tests;

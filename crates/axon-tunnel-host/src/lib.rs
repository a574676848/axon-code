//! Daemon 侧零配置内网穿透宿主机组件。
//!
//! 职责：
//! - 管理本机静态 X25519 公私钥身份与指纹（`<axon_root>/data/gateway/tunnel-identity.json`）；
//! - 实现 [`axon_daemon::GatewayAdapter`]，出站维护与 `axon-relay` 的长连接，完成 `Noise_IK`
//!   握手与双向认证、P2P UDP 打洞升级及加密流到本机 Gateway 回环端口的透明转发；
//! - 输出只读运行态快照供 `/api/v1/tunnel/status` 与配对二维码使用。

pub mod adapter;
pub mod identity;
pub mod local_proxy;
pub mod p2p;
pub mod session_mux;
pub mod status;

pub use adapter::{TunnelHostAdapter, TunnelHostConfig};
pub use identity::{
    load_or_create_tunnel_identity, load_tunnel_identity_if_present, pairing_info_from_identity,
    parse_relay_urls, tunnel_identity_path,
};
pub use status::{TunnelConnectionState, TunnelHostStatusHandle, TunnelHostStatusSnapshot};

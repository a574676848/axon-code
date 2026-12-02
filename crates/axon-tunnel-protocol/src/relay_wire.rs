//! `axon-relay` 无状态盲转发信令、数据帧封包及 UDP 反射协议。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::error::ProtocolError;

/// Relay 二进制密文帧头长度（`[1B kind=0x01][16B session_id]`）。
pub const RELAY_DATA_FRAME_HEADER_LEN: usize = 17;
/// Relay 二进制包最大允许长度（128 KiB）。
pub const MAX_RELAY_PACKET_LEN: usize = 128 * 1024;
/// UDP 反射探针魔数。
pub const UDP_REFLECT_MAGIC: [u8; 8] = *b"AXREFLEC";
/// UDP 反射请求类型字节。
pub const UDP_REFLECT_REQ: u8 = 1;
/// UDP 反射应答类型字节。
pub const UDP_REFLECT_RESP: u8 = 2;

/// 写入配对二维码、CLI 与客户端档案的隧道接入信息（不含任何明文凭据）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelPairingInfo {
    /// 可用的 `axon-relay` WebSocket 地址列表。
    pub relay_urls: Vec<String>,
    /// Daemon 稳定节点标识。
    pub node_id: String,
    /// Daemon 静态 X25519 公钥（标准 Base64）。
    pub host_public_key: String,
    /// 公钥完整 SHA-256 指纹（`sha256:...`），用于 TOFU 绑定。
    pub fingerprint: String,
}

/// 节点交换给 Relay / 对端的 ICE-like UDP 候选描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UdpCandidate {
    /// 候选类型（`"host"` 或 `"srflx"`）。
    pub kind: String,
    /// 候选 `IP:Port` 字符串。
    pub addr: String,
}

/// Relay 与 Host / Client 之间在文本 WebSocket 帧上传递的控制信令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RelayControlMessage {
    /// Daemon Host 上线登记（由 Relay 核对 `nodeId` 与 `publicKey` 一致性）。
    RegisterHost {
        /// 节点 ID（必须等于 `node_id_of_public_key(publicKey)`）。
        node_id: String,
        /// 标准 Base64 编码的 Host 静态 X25519 公钥。
        public_key: String,
        /// 重连秘钥（仅当此前同节点尚存陈旧连接时用于安全接管）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reconnect_secret: Option<String>,
    },
    /// Relay 下发的宿主机私钥持有证明（PoP）挑战。
    RegisterChallenge {
        /// 待证明的节点 ID。
        node_id: String,
        /// Relay 临时 X25519 公钥（标准 Base64）。
        relay_public_key: String,
        /// 本次挑战一次性随机串。
        nonce: String,
    },
    /// Host 返回给 Relay 的私钥持有证明应答。
    RegisterProof {
        /// 节点 ID。
        node_id: String,
        /// 基于宿主机静态私钥与 Relay 临时公钥计算的十六进制 HMAC-SHA256 证明。
        proof: String,
    },
    /// Relay 确认 Host 登记成功。
    HostRegistered {
        /// 已登记的节点 ID。
        node_id: String,
        /// 本期注册对应的重连秘钥。
        reconnect_secret: String,
    },
    /// Client 请求接入指定 Host。
    Connect {
        /// 目标节点 ID。
        target_node_id: String,
    },
    /// Relay 通知 Host 新客户端会话已创建。
    IncomingClient {
        /// 中继分配的 16 字节会话 ID（32 位 hex）。
        session_id: String,
    },
    /// Relay 通知 Client 绑定就绪。
    Connected {
        /// 中继分配的 16 字节会话 ID（32 位 hex）。
        session_id: String,
        /// 宿主静态 X25519 公钥（Client 仍须与二维码内 TOFU 指纹校验）。
        host_public_key: String,
    },
    /// 双方经 Relay 透传 UDP 候选地址以便尝试 P2P 直连。
    IceCandidate {
        /// 所属中继会话 ID（32 位 hex）。
        session_id: String,
        /// 候选地址集合。
        candidates: Vec<UdpCandidate>,
    },
    /// 对端断开，通知另一侧清理会话。
    PeerDisconnect {
        /// 所属中继会话 ID（32 位 hex）。
        session_id: String,
        /// 中文断开说明。
        reason: String,
    },
    /// 中继控制面错误。
    RelayError {
        /// 稳定错误码。
        code: String,
        /// 中文错误说明。
        message: String,
    },
}

/// 编码 Relay 二进制密文盲转发帧：`[0x01][16字节 session_id][Noise 密文载荷]`。
///
/// # Errors
///
/// 会话 ID 格式或总包长超限时返回错误。
pub fn encode_relay_data_frame(
    session_id_hex: &str,
    ciphertext: &[u8],
) -> Result<Vec<u8>, ProtocolError> {
    let session_bytes = parse_session_id_hex(session_id_hex)?;
    if RELAY_DATA_FRAME_HEADER_LEN + ciphertext.len() > MAX_RELAY_PACKET_LEN {
        return Err(ProtocolError::InvalidFormat(
            "Relay 数据帧超过上限".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(RELAY_DATA_FRAME_HEADER_LEN + ciphertext.len());
    out.push(0x01);
    out.extend_from_slice(&session_bytes);
    out.extend_from_slice(ciphertext);
    Ok(out)
}

/// 解码 Relay 二进制盲转发帧，返回 `(session_id_hex, ciphertext)`。
///
/// # Errors
///
/// 长度、帧类型标识非法时返回错误。
pub fn decode_relay_data_frame(packet: &[u8]) -> Result<(String, &[u8]), ProtocolError> {
    if packet.len() < RELAY_DATA_FRAME_HEADER_LEN || packet.len() > MAX_RELAY_PACKET_LEN {
        return Err(ProtocolError::InvalidFormat(
            "Relay 数据帧长度非法".to_owned(),
        ));
    }
    if packet[0] != 0x01 {
        return Err(ProtocolError::InvalidFormat(
            "Relay 数据帧标识字节无效".to_owned(),
        ));
    }
    let session_id = hex::encode(&packet[1..17]);
    Ok((session_id, &packet[17..]))
}

/// 解析 32 位十六进制中继会话 ID 为定长 16 字节。
///
/// # Errors
///
/// 字符串不是 32 位十六进制时返回错误。
pub fn parse_session_id_hex(session_id_hex: &str) -> Result<[u8; 16], ProtocolError> {
    let raw = hex::decode(session_id_hex.trim())
        .map_err(|_| ProtocolError::InvalidFormat("session_id 必须为十六进制".to_owned()))?;
    raw.try_into()
        .map_err(|_| ProtocolError::InvalidFormat("session_id 长度必须为 16 字节".to_owned()))
}

/// 编码 UDP 反射请求包：`[8B MAGIC][0x01][8B nonce]`。
#[must_use]
pub fn encode_udp_reflect_request(nonce: [u8; 8]) -> [u8; 17] {
    let mut out = [0_u8; 17];
    out[..8].copy_from_slice(&UDP_REFLECT_MAGIC);
    out[8] = UDP_REFLECT_REQ;
    out[9..17].copy_from_slice(&nonce);
    out
}

/// 解码 UDP 反射请求包，成功返回 8 字节 nonce。
#[must_use]
pub fn decode_udp_reflect_request(packet: &[u8]) -> Option<[u8; 8]> {
    if packet.len() != 17 || packet[..8] != UDP_REFLECT_MAGIC || packet[8] != UDP_REFLECT_REQ {
        return None;
    }
    let mut nonce = [0_u8; 8];
    nonce.copy_from_slice(&packet[9..17]);
    Some(nonce)
}

/// 编码 UDP 反射响应包：`[8B MAGIC][0x02][8B nonce][1B family(4|6)][2B port BE][4B or 16B IP]`。
#[must_use]
pub fn encode_udp_reflect_response(nonce: [u8; 8], observed: SocketAddr) -> Vec<u8> {
    let mut out = Vec::with_capacity(36);
    out.extend_from_slice(&UDP_REFLECT_MAGIC);
    out.push(UDP_REFLECT_RESP);
    out.extend_from_slice(&nonce);
    match observed.ip() {
        IpAddr::V4(v4) => {
            out.push(4);
            out.extend_from_slice(&observed.port().to_be_bytes());
            out.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            out.push(6);
            out.extend_from_slice(&observed.port().to_be_bytes());
            out.extend_from_slice(&v6.octets());
        }
    }
    out
}

/// 解码 UDP 反射响应包并校验 nonce，返回观测到的公网 `SocketAddr`。
#[must_use]
pub fn decode_udp_reflect_response(packet: &[u8], expected_nonce: [u8; 8]) -> Option<SocketAddr> {
    if packet.len() < 24 || packet[..8] != UDP_REFLECT_MAGIC || packet[8] != UDP_REFLECT_RESP {
        return None;
    }
    if packet[9..17] != expected_nonce {
        return None;
    }
    let family = packet[17];
    let port = u16::from_be_bytes([packet[18], packet[19]]);
    match family {
        4 if packet.len() == 24 => {
            let ip = Ipv4Addr::new(packet[20], packet[21], packet[22], packet[23]);
            Some(SocketAddr::from((ip, port)))
        }
        6 if packet.len() == 36 => {
            let mut octets = [0_u8; 16];
            octets.copy_from_slice(&packet[20..36]);
            Some(SocketAddr::from((Ipv6Addr::from(octets), port)))
        }
        _ => None,
    }
}

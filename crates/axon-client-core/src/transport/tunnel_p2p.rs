//! 客户端穿透通道的 UDP P2P 候选收集与路径探测辅助。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axon_tunnel_protocol::{
    DatagramCipherState, FrameKind, MuxFrame, StreamPriority, UdpCandidate,
    decode_udp_reflect_response, encode_udp_reflect_request,
};
use tokio::net::UdpSocket;
use uuid::Uuid;

/// 在客户端启用 P2P 时绑定临时 UDP 套接字并收集候选地址（LAN IP、回环与可选公网反射）。
pub(crate) async fn bind_and_gather_candidates(
    p2p_enabled: bool,
    udp_reflect_addr: Option<&str>,
) -> Option<(Arc<UdpSocket>, Vec<UdpCandidate>)> {
    if !p2p_enabled {
        return None;
    }
    let socket = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
        .await
        .ok()?;
    let bound_port = socket.local_addr().ok()?.port();
    let mut candidates = Vec::new();

    if let Some(lan_ip) = detect_primary_lan_ipv4() {
        candidates.push(UdpCandidate {
            kind: "host".to_owned(),
            addr: SocketAddr::from((IpAddr::V4(lan_ip), bound_port)).to_string(),
        });
    }
    candidates.push(UdpCandidate {
        kind: "host".to_owned(),
        addr: SocketAddr::from((IpAddr::V4(Ipv4Addr::LOCALHOST), bound_port)).to_string(),
    });

    if let Some(reflect_str) = udp_reflect_addr.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(mut resolved) = tokio::net::lookup_host(reflect_str).await
        && let Some(reflect_addr) = resolved.find(SocketAddr::is_ipv4)
        && let Some(srflx) = probe_udp_reflection(&socket, reflect_addr).await
    {
        let srflx_str = srflx.to_string();
        if !candidates.iter().any(|c| c.addr == srflx_str) {
            candidates.insert(
                0,
                UdpCandidate {
                    kind: "srflx".to_owned(),
                    addr: srflx_str,
                },
            );
        }
    }

    Some((Arc::new(socket), candidates))
}

/// 向宿主机发布的所有 UDP 候选地址并发发送加密后的 `PathSwitch` 探测报文。
pub(crate) async fn send_path_probes(
    socket: &UdpSocket,
    dgram_tx: &mut DatagramCipherState,
    candidates: &[UdpCandidate],
    session_id: &str,
) -> Option<Instant> {
    let probe = MuxFrame {
        kind: FrameKind::PathSwitch,
        priority: StreamPriority::Control,
        flags: 0,
        stream_id: 0,
        payload: session_id.as_bytes().to_vec(),
    };
    let encoded = probe.encode().ok()?;
    let mut sent_at = None;
    for candidate in candidates {
        let Ok(addr) = candidate.addr.parse::<SocketAddr>() else {
            continue;
        };
        if let Ok(dgram) = dgram_tx.seal_datagram(&encoded)
            && socket.send_to(&dgram, addr).await.is_ok()
            && sent_at.is_none()
        {
            sent_at = Some(Instant::now());
        }
    }
    sent_at
}

/// 对宿主机发来的 `PathSwitch` 探测立即回送加密 `PathAck`。
pub(crate) async fn reply_path_ack(
    socket: &UdpSocket,
    dgram_tx: &mut DatagramCipherState,
    peer: SocketAddr,
    payload: Vec<u8>,
) {
    let ack = MuxFrame {
        kind: FrameKind::PathAck,
        priority: StreamPriority::Control,
        flags: 0,
        stream_id: 0,
        payload,
    };
    if let Ok(encoded) = ack.encode()
        && let Ok(dgram) = dgram_tx.seal_datagram(&encoded)
    {
        let _ = socket.send_to(&dgram, peer).await;
    }
}

async fn probe_udp_reflection(socket: &UdpSocket, reflect_addr: SocketAddr) -> Option<SocketAddr> {
    let uuid_bytes = *Uuid::new_v4().as_bytes();
    let mut nonce = [0_u8; 8];
    nonce.copy_from_slice(&uuid_bytes[..8]);
    let req = encode_udp_reflect_request(nonce);
    socket.send_to(&req, reflect_addr).await.ok()?;
    let mut buf = [0_u8; 128];
    let recv = tokio::time::timeout(Duration::from_millis(800), socket.recv_from(&mut buf))
        .await
        .ok()?
        .ok()?;
    decode_udp_reflect_response(&buf[..recv.0], nonce)
}

fn detect_primary_lan_ipv4() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    for target in ["192.0.2.1:80", "10.255.255.254:80"] {
        if socket.connect(target).is_ok()
            && let Ok(SocketAddr::V4(local)) = socket.local_addr()
        {
            let ip = *local.ip();
            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() {
                return Some(ip);
            }
        }
    }
    None
}

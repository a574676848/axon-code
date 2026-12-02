//! 宿主机侧 UDP 候选采集与加密 P2P NAT 打洞升级。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axon_tunnel_protocol::{UdpCandidate, decode_udp_reflect_response, encode_udp_reflect_request};
use tokio::net::UdpSocket;

/// 绑定用于单一加密会话的 P2P UDP 套接字并收集本机候选地址。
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

async fn probe_udp_reflection(socket: &UdpSocket, reflect_addr: SocketAddr) -> Option<SocketAddr> {
    let mut nonce = [0_u8; 8];
    getrandom::fill(&mut nonce).ok()?;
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

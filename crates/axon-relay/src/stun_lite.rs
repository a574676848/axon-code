//! 轻量无状态 UDP 公网地址反射器（辅助 P2P NAT 打洞收集 `srflx` 候选）。

use std::net::SocketAddr;

use axon_tunnel_protocol::{decode_udp_reflect_request, encode_udp_reflect_response};
use tokio::net::UdpSocket;
use tokio::sync::watch;

/// 在指定地址启动 UDP 反射循环并返回实际监听地址与停机任务句柄。
///
/// # Errors
///
/// UDP 绑定或读取本地监听地址失败时返回错误。
pub async fn spawn_udp_reflector(
    bind_addr: &str,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), String> {
    let socket = UdpSocket::bind(bind_addr)
        .await
        .map_err(|error| format!("绑定 UDP 反射地址 {bind_addr} 失败：{error}"))?;
    let local_addr = socket
        .local_addr()
        .map_err(|error| format!("读取 UDP 反射监听地址失败：{error}"))?;

    let handle = tokio::spawn(async move {
        let mut buf = [0_u8; 9000];
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                recv = socket.recv_from(&mut buf) => {
                    match recv {
                        Ok((len, peer)) => {
                            if let Some(nonce) = decode_udp_reflect_request(&buf[..len]) {
                                let resp = encode_udp_reflect_response(nonce, peer);
                                let _ = socket.send_to(&resp, peer).await;
                            }
                        }
                        Err(error) if is_transient_udp_error(&error) => {}
                        Err(_) => break,
                    }
                }
            }
        }
    });

    Ok((local_addr, handle))
}

fn is_transient_udp_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionAborted
    ) || matches!(error.raw_os_error(), Some(10040 | 10054))
}

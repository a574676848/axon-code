//! 单条加密客户端会话的多路复用驱动（Relay 首连 + 并行 P2P 数据报升级）。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axon_tunnel_protocol::{
    FlowControlWindow, FrameKind, MuxFrame, PriorityScheduler, RelayControlMessage,
    ResponderHandshake, SeenEphemeralFilter, StaticKeypair, StreamKind, StreamOpenRequest,
    StreamPriority, UdpCandidate, encode_relay_data_frame,
};
use tokio::sync::{mpsc, watch};
use tokio::time::interval;

use crate::local_proxy::{handle_http_stream, handle_websocket_stream};
use crate::p2p::bind_and_gather_candidates;
use crate::status::TunnelHostStatusHandle;

/// 来自 Relay 信令通道发往本会话控制循环的消息。
pub(crate) enum SessionRelayInbound {
    Ciphertext(Vec<u8>),
    IceCandidates(Vec<UdpCandidate>),
    Disconnected,
}

enum ActiveStreamSink {
    HttpBody(mpsc::Sender<Vec<u8>>),
    WebSocket(mpsc::Sender<MuxFrame>),
}

/// 运行一条与远程移动客户端端到端加密的隧道会话。
pub(crate) struct SessionRunnerParams {
    pub session_id: String,
    pub keypair: StaticKeypair,
    pub local_http_addr: SocketAddr,
    pub p2p_enabled: bool,
    pub udp_reflect_addr: Option<String>,
    pub replay_filter: Arc<Mutex<SeenEphemeralFilter>>,
    pub status: TunnelHostStatusHandle,
    pub relay_out_tx: mpsc::Sender<RelayOutbound>,
    pub relay_in_rx: mpsc::Receiver<SessionRelayInbound>,
    pub shutdown: watch::Receiver<bool>,
}

/// 发往共享 Relay WS 写任务的出站封包。
pub(crate) enum RelayOutbound {
    Control(RelayControlMessage),
    Ciphertext {
        session_id: String,
        ciphertext: Vec<u8>,
    },
}

pub(crate) async fn run_encrypted_session(mut params: SessionRunnerParams) {
    params.status.adjust_sessions(1);
    let mut p2p_counted = false;

    let outcome = drive_session_inner(&mut params, &mut p2p_counted).await;
    if let Err(reason) = outcome {
        axon_logger::warning(&format!(
            "[tunnel-host] 会话 {} 结束：{}",
            params.session_id, reason
        ));
    }
    if p2p_counted {
        params.status.adjust_p2p_sessions(-1);
    }
    params.status.adjust_sessions(-1);
}

async fn drive_session_inner(
    params: &mut SessionRunnerParams,
    p2p_counted: &mut bool,
) -> Result<(), String> {
    // 1) 等待客户端 Noise_IK Message 1 并回送 Message 2。
    let first_ct = loop {
        tokio::select! {
            _ = params.shutdown.changed() => return Ok(()),
            msg = params.relay_in_rx.recv() => match msg {
                Some(SessionRelayInbound::Ciphertext(bytes)) => break bytes,
                Some(SessionRelayInbound::IceCandidates(_)) => {}
                Some(SessionRelayInbound::Disconnected) | None => return Ok(()),
            }
        }
    };

    let mut responder = ResponderHandshake::new(params.keypair.clone(), b"axon-tunnel-v1")
        .map_err(|error| error.to_string())?;
    {
        let mut filter = params
            .replay_filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        responder
            .read_message_1(&first_ct, Some(&mut filter))
            .map_err(|error| format!("Noise Message 1 校验失败：{error}"))?;
    }
    let (mut noise, msg2) = responder
        .write_message_2(b"axon-daemon-ready")
        .map_err(|error| format!("生成 Noise Message 2 失败：{error}"))?;

    if params
        .relay_out_tx
        .send(RelayOutbound::Ciphertext {
            session_id: params.session_id.clone(),
            ciphertext: msg2,
        })
        .await
        .is_err()
    {
        return Ok(());
    }

    // 2) 并行准备 P2P UDP 套接字并发布 IceCandidate。
    let (mut dgram_tx, mut dgram_rx) = noise
        .derive_datagram_pair()
        .map_err(|error| format!("派生 P2P 数据报密钥失败：{error}"))?;
    let p2p_setup =
        bind_and_gather_candidates(params.p2p_enabled, params.udp_reflect_addr.as_deref()).await;
    let udp_socket = p2p_setup.as_ref().map(|(sock, _)| Arc::clone(sock));
    if let Some((_, candidates)) = p2p_setup
        && !candidates.is_empty()
    {
        let _ = params
            .relay_out_tx
            .send(RelayOutbound::Control(RelayControlMessage::IceCandidate {
                session_id: params.session_id.clone(),
                candidates,
            }))
            .await;
    }

    let (mux_out_tx, mut mux_out_rx) = mpsc::channel::<MuxFrame>(256);
    let mut scheduler = PriorityScheduler::default();
    let mut streams: HashMap<u32, ActiveStreamSink> = HashMap::new();
    let mut recv_windows: HashMap<u32, FlowControlWindow> = HashMap::new();
    let mut active_p2p_peer: Option<SocketAddr> = None;
    let mut flush_tick = interval(Duration::from_millis(5));
    let mut udp_buf = [0_u8; 65_536];

    loop {
        while let Some(frame) = scheduler.pop_next() {
            let encoded = frame.encode().map_err(|e| e.to_string())?;
            if matches!(
                frame.priority,
                StreamPriority::Control | StreamPriority::Voice
            ) && encoded.len() <= 1200
                && let (Some(sock), Some(peer)) = (udp_socket.as_ref(), active_p2p_peer)
            {
                let dgram = dgram_tx
                    .seal_datagram(&encoded)
                    .map_err(|e| e.to_string())?;
                if sock.send_to(&dgram, peer).await.is_ok() {
                    continue;
                }
            }
            let ct = noise
                .tx
                .encrypt_with_ad(&[], &encoded)
                .map_err(|e| format!("加密出站帧失败：{e}"))?;
            // 确保密文不超过单帧限制后发送给 Relay。
            let _ = encode_relay_data_frame(&params.session_id, &ct)
                .map_err(|e| format!("Relay 帧尺寸异常：{e}"))?;
            if params
                .relay_out_tx
                .send(RelayOutbound::Ciphertext {
                    session_id: params.session_id.clone(),
                    ciphertext: ct,
                })
                .await
                .is_err()
            {
                return Ok(());
            }
        }

        tokio::select! {
            _ = params.shutdown.changed() => return Ok(()),
            _ = flush_tick.tick() => {}
            out_frame = mux_out_rx.recv() => {
                match out_frame {
                    Some(frame) => {
                        if matches!(frame.kind, FrameKind::StreamClose | FrameKind::StreamReset) {
                            streams.remove(&frame.stream_id);
                            recv_windows.remove(&frame.stream_id);
                            scheduler.remove_stream(frame.stream_id);
                        }
                        if let Err(error) = scheduler.enqueue(frame) {
                            axon_logger::warning(&format!("[tunnel-host] 出站调度背压：{error}"));
                        }
                    }
                    None => return Ok(()),
                }
            }
            relay_msg = params.relay_in_rx.recv() => {
                match relay_msg {
                    Some(SessionRelayInbound::Ciphertext(ct)) => {
                        let plain = noise
                            .rx
                            .decrypt_with_ad(&[], &ct)
                            .map_err(|e| format!("解密 Relay 载荷失败：{e}"))?;
                        let mux = MuxFrame::decode(&plain).map_err(|e| format!("解码 Mux 帧失败：{e}"))?;
                        dispatch_inbound_mux(
                            mux,
                            params.local_http_addr,
                            &mux_out_tx,
                            &mut scheduler,
                            &mut streams,
                            &mut recv_windows,
                        ).await;
                    }
                    Some(SessionRelayInbound::IceCandidates(candidates)) => {
                        if let Some(sock) = udp_socket.as_ref() {
                            send_p2p_probes(sock, &mut dgram_tx, &candidates, &params.session_id).await;
                        }
                    }
                    Some(SessionRelayInbound::Disconnected) | None => return Ok(()),
                }
            }
            udp_res = async {
                match udp_socket.as_ref() {
                    Some(sock) => sock.recv_from(&mut udp_buf).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok((len, peer)) = udp_res
                    && let Ok(plain) = dgram_rx.open_datagram(&udp_buf[..len])
                    && let Ok(mux) = MuxFrame::decode(&plain)
                {
                    if active_p2p_peer.is_none() && !*p2p_counted {
                        *p2p_counted = true;
                        params.status.adjust_p2p_sessions(1);
                    }
                    active_p2p_peer = Some(peer);
                    if mux.kind == FrameKind::PathSwitch {
                        let ack = MuxFrame {
                            kind: FrameKind::PathAck,
                            priority: StreamPriority::Control,
                            flags: 0,
                            stream_id: 0,
                            payload: mux.payload.clone(),
                        };
                        if let Ok(raw_ack) = ack.encode()
                            && let Ok(dgram) = dgram_tx.seal_datagram(&raw_ack)
                            && let Some(sock) = udp_socket.as_ref()
                        {
                            let _ = sock.send_to(&dgram, peer).await;
                        }
                    } else {
                        dispatch_inbound_mux(
                            mux,
                            params.local_http_addr,
                            &mux_out_tx,
                            &mut scheduler,
                            &mut streams,
                            &mut recv_windows,
                        ).await;
                    }
                }
            }
        }
    }
}

async fn send_p2p_probes(
    sock: &tokio::net::UdpSocket,
    dgram_tx: &mut axon_tunnel_protocol::DatagramCipherState,
    candidates: &[UdpCandidate],
    session_id: &str,
) {
    let probe = MuxFrame {
        kind: FrameKind::PathSwitch,
        priority: StreamPriority::Control,
        flags: 0,
        stream_id: 0,
        payload: session_id.as_bytes().to_vec(),
    };
    let Ok(encoded) = probe.encode() else {
        return;
    };
    for candidate in candidates {
        let Ok(addr) = candidate.addr.parse::<SocketAddr>() else {
            continue;
        };
        if let Ok(dgram) = dgram_tx.seal_datagram(&encoded) {
            let _ = sock.send_to(&dgram, addr).await;
        }
    }
}

async fn dispatch_inbound_mux(
    frame: MuxFrame,
    local_addr: SocketAddr,
    mux_out_tx: &mpsc::Sender<MuxFrame>,
    scheduler: &mut PriorityScheduler,
    streams: &mut HashMap<u32, ActiveStreamSink>,
    recv_windows: &mut HashMap<u32, FlowControlWindow>,
) {
    match frame.kind {
        FrameKind::Ping => {
            let _ = scheduler.enqueue(MuxFrame {
                kind: FrameKind::Pong,
                priority: StreamPriority::Control,
                flags: 0,
                stream_id: 0,
                payload: frame.payload,
            });
        }
        FrameKind::WindowUpdate => {
            if let Ok(delta) = frame.parse_window_update() {
                scheduler.credit_stream(frame.stream_id, delta);
            }
        }
        FrameKind::OpenStream => {
            let Ok(req) = serde_json::from_slice::<StreamOpenRequest>(&frame.payload) else {
                let _ = scheduler.enqueue(MuxFrame {
                    kind: FrameKind::StreamReset,
                    priority: StreamPriority::Control,
                    flags: 0,
                    stream_id: frame.stream_id,
                    payload: Vec::new(),
                });
                return;
            };
            scheduler.register_stream(frame.stream_id);
            recv_windows.insert(frame.stream_id, FlowControlWindow::default());
            match req.kind {
                StreamKind::Http => {
                    let (body_tx, body_rx) = mpsc::channel(64);
                    streams.insert(frame.stream_id, ActiveStreamSink::HttpBody(body_tx));
                    let out = mux_out_tx.clone();
                    tokio::spawn(async move {
                        handle_http_stream(local_addr, frame.stream_id, req, body_rx, out).await;
                    });
                }
                StreamKind::WebSocket | StreamKind::Voice => {
                    let (ws_tx, ws_rx) = mpsc::channel(64);
                    streams.insert(frame.stream_id, ActiveStreamSink::WebSocket(ws_tx));
                    let out = mux_out_tx.clone();
                    tokio::spawn(async move {
                        handle_websocket_stream(local_addr, frame.stream_id, req, ws_rx, out).await;
                    });
                }
            }
        }
        FrameKind::StreamData => {
            let stream_id = frame.stream_id;
            let payload_len = frame.payload.len();
            if let Some(sink) = streams.get(&stream_id) {
                match sink {
                    ActiveStreamSink::HttpBody(tx) => {
                        let _ = tx.send(frame.payload).await;
                    }
                    ActiveStreamSink::WebSocket(tx) => {
                        let _ = tx.send(frame).await;
                    }
                }
            }
            if let Some(win) = recv_windows.get_mut(&stream_id)
                && let Some(delta) = win.record_recv_consumed(payload_len)
            {
                let _ = scheduler.enqueue(MuxFrame::window_update(stream_id, delta));
            }
        }
        FrameKind::StreamClose => {
            let stream_id = frame.stream_id;
            if let Some(sink) = streams.remove(&stream_id) {
                match sink {
                    ActiveStreamSink::HttpBody(tx) => drop(tx),
                    ActiveStreamSink::WebSocket(tx) => {
                        let _ = tx.send(frame).await;
                    }
                }
            }
            recv_windows.remove(&stream_id);
        }
        FrameKind::StreamReset => {
            streams.remove(&frame.stream_id);
            recv_windows.remove(&frame.stream_id);
            scheduler.remove_stream(frame.stream_id);
        }
        FrameKind::Pong | FrameKind::PathSwitch | FrameKind::PathAck => {}
    }
}

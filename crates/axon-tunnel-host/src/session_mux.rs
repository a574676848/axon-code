//! 单条加密客户端会话的多路复用驱动（Relay 首连 + 并行 P2P 数据报升级）。

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axon_tunnel_protocol::{
    FlowControlWindow, FrameKind, MuxFrame, PriorityScheduler, RelayControlMessage,
    ResponderHandshake, SeenEphemeralFilter, StaticKeypair, StreamKind, StreamOpenRequest,
    StreamPriority, UdpCandidate, encode_relay_data_frame,
};
use tokio::sync::{mpsc, watch};
use tokio::time::interval;

use crate::local_proxy::{HttpBodyChunk, handle_http_stream, handle_websocket_stream};
use crate::p2p::bind_and_gather_candidates;
use crate::status::TunnelHostStatusHandle;

const MAX_CONCURRENT_STREAMS: usize = 128;
const P2P_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const P2P_LIVENESS_TIMEOUT: Duration = Duration::from_secs(35);

/// 来自 Relay 信令通道发往本会话控制循环的消息。
pub(crate) enum SessionRelayInbound {
    Ciphertext(Vec<u8>),
    IceCandidates(Vec<UdpCandidate>),
    Disconnected,
}

enum ActiveStreamSink {
    HttpBody(mpsc::Sender<HttpBodyChunk>),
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
    KeepalivePing,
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
    let mut pending_send: HashMap<u32, VecDeque<MuxFrame>> = HashMap::new();
    let mut streams: HashMap<u32, ActiveStreamSink> = HashMap::new();
    let mut recv_windows: HashMap<u32, FlowControlWindow> = HashMap::new();
    let mut active_p2p_peer: Option<SocketAddr> = None;
    let mut last_p2p_rx: Option<Instant> = None;
    let mut p2p_keepalive = interval(P2P_KEEPALIVE_INTERVAL);
    p2p_keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut udp_buf = [0_u8; 65_536];

    loop {
        drain_pending_send(&mut scheduler, &mut pending_send);
        while let Some(frame) = scheduler.pop_next() {
            if matches!(frame.kind, FrameKind::StreamClose | FrameKind::StreamReset)
                && pending_send
                    .get(&frame.stream_id)
                    .is_none_or(VecDeque::is_empty)
            {
                scheduler.remove_stream(frame.stream_id);
            }
            let encoded = frame.encode().map_err(|e| e.to_string())?;
            // 仅把高优先级实时语音 StreamData 走 UDP P2P，确保 StreamClose/Reset/WindowUpdate 与信令严格保序不丢失。
            if frame.kind == FrameKind::StreamData
                && frame.priority == StreamPriority::Voice
                && encoded.len() <= 1200
                && let (Some(sock), Some(peer)) = (udp_socket.as_ref(), active_p2p_peer)
            {
                let dgram = dgram_tx
                    .seal_datagram(&encoded)
                    .map_err(|e| e.to_string())?;
                if sock.send_to(&dgram, peer).await.is_ok() {
                    drain_pending_send(&mut scheduler, &mut pending_send);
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
            drain_pending_send(&mut scheduler, &mut pending_send);
        }

        tokio::select! {
            _ = params.shutdown.changed() => return Ok(()),
            _ = p2p_keepalive.tick(), if active_p2p_peer.is_some() => {
                if let Some(last) = last_p2p_rx
                    && last.elapsed() > P2P_LIVENESS_TIMEOUT
                {
                    active_p2p_peer = None;
                    last_p2p_rx = None;
                    if *p2p_counted {
                        *p2p_counted = false;
                        params.status.adjust_p2p_sessions(-1);
                    }
                } else if let (Some(sock), Some(peer)) = (udp_socket.as_ref(), active_p2p_peer) {
                    send_p2p_keepalive(sock, &mut dgram_tx, peer, &params.session_id).await;
                }
            }
            out_frame = mux_out_rx.recv() => {
                match out_frame {
                    Some(frame) => {
                        if matches!(frame.kind, FrameKind::StreamClose | FrameKind::StreamReset) {
                            streams.remove(&frame.stream_id);
                            recv_windows.remove(&frame.stream_id);
                            if frame.kind == FrameKind::StreamReset {
                                pending_send.remove(&frame.stream_id);
                                scheduler.remove_stream(frame.stream_id);
                            }
                        }
                        enqueue_or_buffer(&mut scheduler, &mut pending_send, frame);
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
                            &mut pending_send,
                            &mut streams,
                            &mut recv_windows,
                        );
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
                    last_p2p_rx = Some(Instant::now());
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
                    } else if mux.kind == FrameKind::StreamData && mux.priority == StreamPriority::Voice {
                        dispatch_inbound_mux(
                            mux,
                            params.local_http_addr,
                            &mux_out_tx,
                            &mut scheduler,
                            &mut pending_send,
                            &mut streams,
                            &mut recv_windows,
                        );
                    }
                }
            }
        }
    }
}

fn enqueue_or_buffer(
    scheduler: &mut PriorityScheduler,
    pending: &mut HashMap<u32, VecDeque<MuxFrame>>,
    frame: MuxFrame,
) {
    let stream_id = frame.stream_id;
    let has_pending = pending.get(&stream_id).is_some_and(|q| !q.is_empty());
    if frame.priority != StreamPriority::Control && has_pending {
        pending.entry(stream_id).or_default().push_back(frame);
        return;
    }
    if scheduler.enqueue(frame.clone()).is_err() {
        if frame.priority != StreamPriority::Control {
            pending.entry(stream_id).or_default().push_back(frame);
        } else {
            axon_logger::warning("[tunnel-host] 控制队列达到背压上限，已丢弃冗余控制帧");
        }
    }
}

fn drain_pending_send(
    scheduler: &mut PriorityScheduler,
    pending: &mut HashMap<u32, VecDeque<MuxFrame>>,
) {
    let mut keys: Vec<u32> = pending.keys().copied().collect();
    keys.sort_unstable();
    for stream_id in keys {
        let Some(queue) = pending.get_mut(&stream_id) else {
            continue;
        };
        while let Some(front) = queue.pop_front() {
            if scheduler.enqueue(front.clone()).is_err() {
                queue.push_front(front);
                break;
            }
        }
        if queue.is_empty() {
            pending.remove(&stream_id);
        }
    }
}

async fn send_p2p_keepalive(
    sock: &tokio::net::UdpSocket,
    dgram_tx: &mut axon_tunnel_protocol::DatagramCipherState,
    peer: SocketAddr,
    session_id: &str,
) {
    let probe = MuxFrame {
        kind: FrameKind::PathSwitch,
        priority: StreamPriority::Control,
        flags: 0,
        stream_id: 0,
        payload: session_id.as_bytes().to_vec(),
    };
    if let Ok(encoded) = probe.encode()
        && let Ok(dgram) = dgram_tx.seal_datagram(&encoded)
    {
        let _ = sock.send_to(&dgram, peer).await;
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

fn dispatch_inbound_mux(
    frame: MuxFrame,
    local_addr: SocketAddr,
    mux_out_tx: &mpsc::Sender<MuxFrame>,
    scheduler: &mut PriorityScheduler,
    pending_send: &mut HashMap<u32, VecDeque<MuxFrame>>,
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
                drain_pending_send(scheduler, pending_send);
            }
        }
        FrameKind::OpenStream => {
            if streams.len() >= MAX_CONCURRENT_STREAMS || streams.contains_key(&frame.stream_id) {
                let _ = scheduler.enqueue(MuxFrame {
                    kind: FrameKind::StreamReset,
                    priority: StreamPriority::Control,
                    flags: 0,
                    stream_id: frame.stream_id,
                    payload: Vec::new(),
                });
                return;
            }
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
                    let (body_tx, body_rx) = mpsc::channel(256);
                    streams.insert(frame.stream_id, ActiveStreamSink::HttpBody(body_tx));
                    let out = mux_out_tx.clone();
                    tokio::spawn(async move {
                        handle_http_stream(local_addr, frame.stream_id, req, body_rx, out).await;
                    });
                }
                StreamKind::WebSocket | StreamKind::Voice => {
                    let (ws_tx, ws_rx) = mpsc::channel(256);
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
            let send_ok = if let Some(sink) = streams.get(&stream_id) {
                match sink {
                    ActiveStreamSink::HttpBody(tx) => {
                        tx.try_send(HttpBodyChunk::Data(frame.payload)).is_ok()
                    }
                    ActiveStreamSink::WebSocket(tx) => tx.try_send(frame).is_ok(),
                }
            } else {
                true
            };
            if !send_ok {
                if let Some(ActiveStreamSink::HttpBody(tx)) = streams.remove(&stream_id) {
                    let _ = tx.try_send(HttpBodyChunk::Reset);
                }
                recv_windows.remove(&stream_id);
                pending_send.remove(&stream_id);
                scheduler.remove_stream(stream_id);
                let _ = scheduler.enqueue(MuxFrame {
                    kind: FrameKind::StreamReset,
                    priority: StreamPriority::Control,
                    flags: 0,
                    stream_id,
                    payload: Vec::new(),
                });
                return;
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
                    ActiveStreamSink::HttpBody(tx) => {
                        let _ = tx.try_send(HttpBodyChunk::Eof);
                    }
                    ActiveStreamSink::WebSocket(tx) => {
                        let _ = tx.try_send(frame);
                    }
                }
            }
            recv_windows.remove(&stream_id);
        }
        FrameKind::StreamReset => {
            if let Some(ActiveStreamSink::HttpBody(tx)) = streams.remove(&frame.stream_id) {
                let _ = tx.try_send(HttpBodyChunk::Reset);
            }
            recv_windows.remove(&frame.stream_id);
            pending_send.remove(&frame.stream_id);
            scheduler.remove_stream(frame.stream_id);
        }
        FrameKind::Pong | FrameKind::PathSwitch | FrameKind::PathAck => {}
    }
}

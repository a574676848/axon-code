//! 隧道逻辑流向本机 Daemon HTTP/WebSocket 回环入口的透明代理。
//!
//! 安全边界：原样透传客户端提供的 `Authorization` 请求头与路径，绝不在代理层注入
//! 超管密钥或豁免鉴权；网关多 Key 与普通 Key 权限裁决完全保留在 Daemon 路由层。

use std::net::SocketAddr;

use axon_tunnel_protocol::{
    FrameKind, MuxFrame, StreamHttpResponseHead, StreamKind, StreamOpenRequest, StreamPriority,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};

/// 执行单条 HTTP 逻辑流代理：收集请求体 -> 请求本机 HTTP 网关 -> 回写响应头与分片体。
pub(crate) async fn handle_http_stream(
    local_addr: SocketAddr,
    stream_id: u32,
    request: StreamOpenRequest,
    mut body_rx: mpsc::Receiver<Vec<u8>>,
    outbound_tx: mpsc::Sender<MuxFrame>,
) {
    let mut body = Vec::new();
    while let Some(chunk) = body_rx.recv().await {
        body.extend_from_slice(&chunk);
    }
    let priority = if request.path.starts_with("/api/v1/attachments") {
        StreamPriority::Bulk
    } else {
        StreamPriority::Interactive
    };
    match forward_http_to_local(local_addr, &request, &body).await {
        Ok((head, resp_body)) => {
            let Ok(head_bytes) = serde_json::to_vec(&head) else {
                send_reset(&outbound_tx, stream_id).await;
                return;
            };
            if outbound_tx
                .send(MuxFrame {
                    kind: FrameKind::OpenStream,
                    priority,
                    flags: 0,
                    stream_id,
                    payload: head_bytes,
                })
                .await
                .is_err()
            {
                return;
            }
            if !resp_body.is_empty() {
                for frame in MuxFrame::chunk_stream_data(stream_id, priority, 0, &resp_body) {
                    if outbound_tx.send(frame).await.is_err() {
                        return;
                    }
                }
            }
            let _ = outbound_tx
                .send(MuxFrame {
                    kind: FrameKind::StreamClose,
                    priority,
                    flags: 0,
                    stream_id,
                    payload: Vec::new(),
                })
                .await;
        }
        Err(message) => {
            let err_head = StreamHttpResponseHead {
                status: 502,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            };
            let body_json = serde_json::json!({
                "error": "local_gateway_unreachable",
                "message": message,
            })
            .to_string();
            if let Ok(head_bytes) = serde_json::to_vec(&err_head) {
                let _ = outbound_tx
                    .send(MuxFrame {
                        kind: FrameKind::OpenStream,
                        priority: StreamPriority::Interactive,
                        flags: 0,
                        stream_id,
                        payload: head_bytes,
                    })
                    .await;
                for frame in MuxFrame::chunk_stream_data(
                    stream_id,
                    StreamPriority::Interactive,
                    0,
                    body_json.as_bytes(),
                ) {
                    let _ = outbound_tx.send(frame).await;
                }
                let _ = outbound_tx
                    .send(MuxFrame {
                        kind: FrameKind::StreamClose,
                        priority: StreamPriority::Interactive,
                        flags: 0,
                        stream_id,
                        payload: Vec::new(),
                    })
                    .await;
            } else {
                send_reset(&outbound_tx, stream_id).await;
            }
        }
    }
}

/// 执行单条 WebSocket 或 Voice 逻辑流双向代理。
pub(crate) async fn handle_websocket_stream(
    local_addr: SocketAddr,
    stream_id: u32,
    request: StreamOpenRequest,
    mut inbound_rx: mpsc::Receiver<MuxFrame>,
    outbound_tx: mpsc::Sender<MuxFrame>,
) {
    let priority = if request.kind == StreamKind::Voice {
        StreamPriority::Voice
    } else {
        StreamPriority::Interactive
    };
    let path = if request.path.starts_with('/') {
        request.path.clone()
    } else {
        format!("/{}", request.path)
    };
    let ws_url = format!("ws://{local_addr}{path}");
    let Ok(mut ws_req) = ws_url.into_client_request() else {
        send_reset(&outbound_tx, stream_id).await;
        return;
    };
    for (name, val) in &request.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "connection" | "upgrade" | "sec-websocket-key" | "sec-websocket-version"
        ) {
            continue;
        }
        if let (Ok(h_name), Ok(h_val)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(val),
        ) {
            ws_req.headers_mut().insert(h_name, h_val);
        }
    }

    let (ws_stream, _) = match tokio_tungstenite::connect_async(ws_req).await {
        Ok(pair) => pair,
        Err(error) => {
            let err_head = StreamHttpResponseHead {
                status: classify_ws_error_status(&error),
                headers: Vec::new(),
            };
            if let Ok(payload) = serde_json::to_vec(&err_head) {
                let _ = outbound_tx
                    .send(MuxFrame {
                        kind: FrameKind::OpenStream,
                        priority,
                        flags: 0,
                        stream_id,
                        payload,
                    })
                    .await;
            }
            send_reset(&outbound_tx, stream_id).await;
            return;
        }
    };

    let ack = StreamHttpResponseHead {
        status: 101,
        headers: Vec::new(),
    };
    let Ok(ack_bytes) = serde_json::to_vec(&ack) else {
        send_reset(&outbound_tx, stream_id).await;
        return;
    };
    if outbound_tx
        .send(MuxFrame {
            kind: FrameKind::OpenStream,
            priority,
            flags: 0,
            stream_id,
            payload: ack_bytes,
        })
        .await
        .is_err()
    {
        return;
    }

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    loop {
        tokio::select! {
            from_mux = inbound_rx.recv() => {
                match from_mux {
                    Some(frame) if frame.kind == FrameKind::StreamData => {
                        let msg = if frame.flags == 1 {
                            WsMessage::Binary(frame.payload.into())
                        } else {
                            let text = String::from_utf8_lossy(&frame.payload).into_owned();
                            WsMessage::Text(text.into())
                        };
                        if ws_tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                    Some(frame) if matches!(frame.kind, FrameKind::StreamClose | FrameKind::StreamReset) => {
                        let _ = ws_tx.close().await;
                        break;
                    }
                    None => {
                        let _ = ws_tx.close().await;
                        break;
                    }
                    Some(_) => {}
                }
            }
            from_ws = ws_rx.next() => {
                match from_ws {
                    Some(Ok(WsMessage::Text(text))) => {
                        for frame in MuxFrame::chunk_stream_data(stream_id, priority, 0, text.as_bytes()) {
                            if outbound_tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        for frame in MuxFrame::chunk_stream_data(stream_id, priority, 1, &bytes) {
                            if outbound_tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
                }
            }
        }
    }

    let _ = outbound_tx
        .send(MuxFrame {
            kind: FrameKind::StreamClose,
            priority,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        })
        .await;
}

fn classify_ws_error_status(error: &tokio_tungstenite::tungstenite::Error) -> u16 {
    if let tokio_tungstenite::tungstenite::Error::Http(resp) = error {
        return resp.status().as_u16();
    }
    502
}

async fn send_reset(tx: &mpsc::Sender<MuxFrame>, stream_id: u32) {
    let _ = tx
        .send(MuxFrame {
            kind: FrameKind::StreamReset,
            priority: StreamPriority::Control,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        })
        .await;
}

async fn forward_http_to_local(
    local_addr: SocketAddr,
    request: &StreamOpenRequest,
    body: &[u8],
) -> Result<(StreamHttpResponseHead, Vec<u8>), String> {
    let mut stream = TcpStream::connect(local_addr)
        .await
        .map_err(|error| format!("连接本机 Gateway HTTP {local_addr} 失败：{error}"))?;
    let path = if request.path.starts_with('/') {
        request.path.as_str()
    } else {
        "/"
    };

    let mut raw_req = format!(
        "{} {path} HTTP/1.1\r\nHost: {local_addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        request.method.trim(),
        body.len()
    );
    for (name, val) in &request.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding"
        ) {
            continue;
        }
        let clean_name = name.replace(['\r', '\n'], "");
        let clean_val = val.replace(['\r', '\n'], "");
        raw_req.push_str(&format!("{clean_name}: {clean_val}\r\n"));
    }
    raw_req.push_str("\r\n");

    stream
        .write_all(raw_req.as_bytes())
        .await
        .map_err(|error| format!("写入本机 HTTP 请求头失败：{error}"))?;
    if !body.is_empty() {
        stream
            .write_all(body)
            .await
            .map_err(|error| format!("写入本机 HTTP 请求体失败：{error}"))?;
    }
    stream
        .flush()
        .await
        .map_err(|error| format!("刷新本机 HTTP 请求失败：{error}"))?;

    let mut raw_resp = Vec::with_capacity(4096);
    stream
        .read_to_end(&mut raw_resp)
        .await
        .map_err(|error| format!("读取本机 HTTP 响应失败：{error}"))?;
    parse_http_response(&raw_resp)
}

fn parse_http_response(raw: &[u8]) -> Result<(StreamHttpResponseHead, Vec<u8>), String> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "本机 HTTP 响应缺少头结束符".to_owned())?;
    let head_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "本机 HTTP 响应缺少状态行".to_owned())?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("本机 HTTP 状态行非法：{status_line}"))?;

    let mut headers = Vec::new();
    let mut is_chunked = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let trimmed_name = name.trim().to_owned();
            let trimmed_val = val.trim().to_owned();
            if trimmed_name.eq_ignore_ascii_case("transfer-encoding")
                && trimmed_val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
                continue;
            }
            if !trimmed_name.eq_ignore_ascii_case("connection") {
                headers.push((trimmed_name, trimmed_val));
            }
        }
    }

    let body_slice = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_slice)?
    } else {
        body_slice.to_vec()
    };
    Ok((StreamHttpResponseHead { status, headers }, body))
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < raw.len() {
        let Some(rel_end) = raw[cursor..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[cursor..cursor + rel_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("Chunked 长度非法：{size_hex}"))?;
        cursor += rel_end + 2;
        if chunk_len == 0 {
            break;
        }
        let end = cursor
            .checked_add(chunk_len)
            .ok_or_else(|| "Chunked 长度溢出".to_owned())?;
        if end > raw.len() {
            return Err("Chunked 响应体被截断".to_owned());
        }
        out.extend_from_slice(&raw[cursor..end]);
        cursor = end.saturating_add(2);
    }
    Ok(out)
}

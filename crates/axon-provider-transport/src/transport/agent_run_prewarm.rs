//! Provider 连接与会话链共享预热入口，供主链路与语音前脑共同复用。

use std::time::Duration;

use axon_agent_runtime::ProviderStreamProtocol;
use axon_domain::AxonResult;

use crate::agent_run_transport::endpoint_has_websocket_fallback;
use crate::agent_run_transport::helpers::websocket_protocol_supported;
use crate::{
    ProviderHttpTransportInput, ProviderHttpTransportRuntime, ProviderStreamingHttpRequestPlan,
    ProviderStreamingWireTransport, ProviderWebSocketTransportInput,
    ProviderWebSocketTransportRuntime,
};

/// 通用 Provider 连接与状态预热输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRunProviderPrewarmInput {
    /// Provider 流式协议。
    pub protocol: ProviderStreamProtocol,
    /// 首选传输方式（HTTP 或 WebSocket）。
    pub wire_transport: ProviderStreamingWireTransport,
    /// 通过共享规划器生成的流式请求计划。
    pub request_plan: ProviderStreamingHttpRequestPlan,
    /// 可选覆盖 WebSocket URL。
    pub websocket_url: Option<String>,
    /// 是否启用 zstd 请求体压缩。
    pub enable_request_compression: bool,
    /// 预热超时上限。
    pub timeout: Duration,
}

/// 统一预热 Provider 连接（DNS/TCP/TLS/HTTP 连接池，以及 OpenAI Responses WS `generate=false` 会话链）。
///
/// WebSocket 预热失败时自动回退到 HTTP 连接预热，不把预热降级升级为运行故障。
pub fn agent_run_prewarm_provider_transport(
    input: AgentRunProviderPrewarmInput,
) -> AxonResult<ProviderStreamingWireTransport> {
    axon_rustls_provider::ensure_rustls_crypto_provider();
    let timeout_ms = u64::try_from(input.timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);

    if input.wire_transport == ProviderStreamingWireTransport::WebSocket
        && websocket_protocol_supported(input.protocol)
        && !endpoint_has_websocket_fallback(&input.request_plan.url)
    {
        let ws_input = ProviderWebSocketTransportInput {
            request_plan: input.request_plan.clone(),
            timeout_ms,
            websocket_url: input.websocket_url,
            logical_session: None,
        };
        if ProviderWebSocketTransportRuntime.prewarm(&ws_input).is_ok() {
            return Ok(ProviderStreamingWireTransport::WebSocket);
        }
    }

    let http_input = ProviderHttpTransportInput {
        request_plan: input.request_plan,
        timeout_ms,
        enable_request_compression: input.enable_request_compression,
    };
    ProviderHttpTransportRuntime.prewarm(&http_input)?;
    Ok(ProviderStreamingWireTransport::Http)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn read_http_head_request(stream: &mut std::net::TcpStream) -> String {
        let mut buf = [0_u8; 1024];
        let mut req = Vec::new();
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
            if req.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&req).into_owned()
    }

    fn plan(url: String) -> ProviderStreamingHttpRequestPlan {
        ProviderStreamingHttpRequestPlan {
            method: "POST",
            url,
            headers: Vec::new(),
            auth_header: None,
            body_text: "{}".to_owned(),
            server_conversation_state_allowed: false,
            remote_request_body_allowed: false,
            reasons: Vec::new(),
        }
    }

    #[test]
    fn http_prewarm_returns_http_and_hits_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_head_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            tx.send(req).unwrap();
        });

        let effective = agent_run_prewarm_provider_transport(AgentRunProviderPrewarmInput {
            protocol: ProviderStreamProtocol::OpenAiCompatible,
            wire_transport: ProviderStreamingWireTransport::Http,
            request_plan: plan(format!("http://{addr}/v1/chat/completions")),
            websocket_url: None,
            enable_request_compression: false,
            timeout: Duration::from_secs(2),
        })
        .unwrap();

        let captured = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        server.join().unwrap();
        assert_eq!(effective, ProviderStreamingWireTransport::Http);
        assert!(captured.starts_with("HEAD /v1/chat/completions HTTP/1.1"));
    }

    #[test]
    fn websocket_prewarm_failure_falls_back_to_http_prewarm() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut ws_stream, _) = listener.accept().unwrap();
            let _ = read_http_head_request(&mut ws_stream);
            ws_stream
                .write_all(b"HTTP/1.1 426 Upgrade Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();

            let (mut http_stream, _) = listener.accept().unwrap();
            let req = read_http_head_request(&mut http_stream);
            http_stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            tx.send(req).unwrap();
        });

        let url = format!("http://{addr}/v1/responses");
        let effective = agent_run_prewarm_provider_transport(AgentRunProviderPrewarmInput {
            protocol: ProviderStreamProtocol::OpenAiResponses,
            wire_transport: ProviderStreamingWireTransport::WebSocket,
            request_plan: plan(url.clone()),
            websocket_url: Some(format!("ws://{addr}/v1/responses")),
            enable_request_compression: false,
            timeout: Duration::from_secs(2),
        })
        .unwrap();

        let captured = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        server.join().unwrap();
        assert_eq!(effective, ProviderStreamingWireTransport::Http);
        assert!(captured.starts_with("HEAD /v1/responses HTTP/1.1"));
        assert!(endpoint_has_websocket_fallback(&url));
    }
}

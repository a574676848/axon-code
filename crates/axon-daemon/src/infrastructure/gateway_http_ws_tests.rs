//! 单端口 HTTP Router 挂载 `/gateway/v1/ws` 的契约测试。
//!
//! 仅启动 `HttpGatewayAdapter`（不启动独立 `WebSocketGatewayAdapter`），验证同口上的
//! HTTP 事件提交、`/gateway/v1/ws` 鉴权/订阅/续读/取消订阅与 `/api/v1/voice` 共存。

use super::test_support::{
    RecordingIngress, ScriptedEgress, TEST_AUTH_TOKEN, TEST_CONNECTION_LIMIT, post,
};
use super::*;
use crate::infrastructure::gateway_auth::{GatewayAuth, GatewayKeyStore};
use crate::infrastructure::gateway_kernel::{GatewayEvent, GatewayKernel};
use futures_util::{SinkExt, StreamExt};
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("创建单线程测试 runtime")
}

async fn connect_ws(
    address: SocketAddr,
    path: &str,
    token: Option<&str>,
) -> Result<WsStream, String> {
    let url = format!("ws://{address}{path}");
    let mut req = url.into_client_request().expect("合法 ws 请求");
    if let Some(token) = token {
        req.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).expect("合法 Bearer 头"),
        );
    }
    let (stream, _) = connect_async(req)
        .await
        .map_err(|error| error.to_string())?;
    Ok(stream)
}

async fn recv_json(socket: &mut WsStream) -> serde_json::Value {
    let frame = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .expect("等待 WS 帧超时")
        .expect("WS 流意外结束")
        .expect("WS 读取错误");
    let Message::Text(text) = frame else {
        panic!("期望文本帧，实际：{frame:?}");
    };
    serde_json::from_str(&text).expect("帧体必须是 JSON")
}

fn plain_get_status(address: SocketAddr, path: &str, token: Option<&str>) -> u16 {
    let raw = match token {
        Some(token) => format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
        None => format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    };
    let mut stream = TcpStream::connect(address).expect("连接单口 HTTP");
    stream.write_all(raw.as_bytes()).expect("发送 HTTP 请求");
    let mut buf = [0_u8; 256];
    let n = stream.read(&mut buf).expect("读取状态行");
    String::from_utf8_lossy(&buf[..n])
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0)
}

#[test]
fn single_port_http_router_serves_events_ws_and_voice_coexistently() {
    let rt = runtime();
    let ingress = RecordingIngress::idle();
    let egress = ScriptedEgress::new();
    let kernel = GatewayKernel::new_with_auth(
        ingress.clone(),
        egress.clone(),
        TEST_CONNECTION_LIMIT,
        Some(Arc::new(
            GatewayAuth::from_token(TEST_AUTH_TOKEN).expect("测试 token"),
        )),
    );
    kernel.start().expect("启动内核");
    let provider_dir = axon_test_support::test_temp_path("gateway-http-ws-providers");
    let adapter = HttpGatewayAdapter::new(
        "127.0.0.1:0",
        Arc::new(EventProviderRegistry::new(provider_dir)),
    );
    adapter
        .start(kernel.context().expect("运行态上下文"))
        .expect("启动单端口 HTTP Gateway");
    let address = adapter.local_addr().expect("监听地址");

    // 1. 同一端口上的 HTTP 事件提交（/gateway/v1/events）正常工作。
    let raw_http_req = post(
        "/gateway/v1/events",
        Some(TEST_AUTH_TOKEN),
        Some("application/json"),
        r#"{"sourceChannel":"app","eventId":"app-single-port-1","observedAtMs":100,"expiresAtMs":200,"content":"hi","replyChannel":"app","replyDestination":"d-1"}"#,
    );
    let mut http_stream = TcpStream::connect(address).expect("连接单口 HTTP 提交事件");
    http_stream
        .write_all(raw_http_req.as_bytes())
        .expect("发送事件提交请求");
    let mut http_buf = String::new();
    http_stream
        .read_to_string(&mut http_buf)
        .expect("读取事件提交响应");
    assert!(http_buf.starts_with("HTTP/1.1 202"), "{http_buf}");
    assert_eq!(ingress.submitted_count(), 1);

    // 2. 同端口未鉴权访问 /gateway/v1/ws 与 /api/v1/voice 均返回 401；
    //    带鉴权但不带升级头访问 /gateway/v1/ws 不返回 404（供探活识别）。
    let err = rt
        .block_on(connect_ws(address, "/gateway/v1/ws", None))
        .expect_err("未带凭据不得建立 WS 连接");
    assert!(err.contains("401"), "未鉴权必须回 401，实际：{err}");
    assert_eq!(plain_get_status(address, "/gateway/v1/ws", None), 401);
    assert_ne!(
        plain_get_status(address, "/gateway/v1/ws", Some(TEST_AUTH_TOKEN)),
        404
    );

    let voice_err = rt
        .block_on(connect_ws(address, "/api/v1/voice", None))
        .expect_err("未带凭据不得建立语音 WS");
    assert!(
        voice_err.contains("401"),
        "语音 WS 未鉴权必须回 401：{voice_err}"
    );

    // 3. 鉴权通过后，同端口 /gateway/v1/ws 与 /api/v1/voice 均可用。
    rt.block_on(async {
        let mut ws = connect_ws(address, "/gateway/v1/ws", Some(TEST_AUTH_TOKEN))
            .await
            .expect("带合法 Bearer token 应在同口成功握手 /gateway/v1/ws");

        ws.send(Message::Text(r#"{"type":"ping"}"#.into()))
            .await
            .expect("发送 ping");
        let pong = recv_json(&mut ws).await;
        assert_eq!(pong["type"], "pong");

        ws.send(Message::Text(
            serde_json::json!({
                "type": "subscribe",
                "subscribeId": "interaction:app-1",
                "workspaceId": "workspace-a",
                "interactionId": "interaction-1",
                "resumeCursor": "{\"sequence\":1}"
            })
            .to_string()
            .into(),
        ))
        .await
        .expect("发送 subscribe");
        let receipt = recv_json(&mut ws).await;
        assert_eq!(receipt["type"], "subscribed");
        assert_eq!(receipt["subscribeId"], "interaction:app-1");

        let deadline = Instant::now() + Duration::from_secs(2);
        while egress.subscriber_count() == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(egress.subscriber_count(), 1);

        egress.push(GatewayEvent {
            event_type: "turn_delta".to_owned(),
            payload_json: r#"{"delta":"来自单端口WS"}"#.to_owned(),
            cursor: Some(r#"{"sequence":2}"#.to_owned()),
            replay: false,
        });
        let pushed = recv_json(&mut ws).await;
        assert_eq!(pushed["type"], "event");
        assert_eq!(pushed["subscribeId"], "interaction:app-1");
        assert_eq!(pushed["payload"]["delta"], "来自单端口WS");

        ws.send(Message::Text(
            r#"{"type":"unsubscribe","subscribeId":"interaction:app-1"}"#.into(),
        ))
        .await
        .expect("发送 unsubscribe");
        let unsubscribed = recv_json(&mut ws).await;
        assert_eq!(unsubscribed["type"], "unsubscribed");
        let _ = ws.close(None).await;

        let mut voice_ws = connect_ws(address, "/api/v1/voice", Some(TEST_AUTH_TOKEN))
            .await
            .expect("带合法 Bearer token 应在同口成功握手 /api/v1/voice");
        let ready = recv_json(&mut voice_ws).await;
        assert_eq!(ready["type"], "ready");
        let _ = voice_ws.close(None).await;
    });

    adapter.stop();
}

#[test]
fn ws_handshake_accepts_key_issued_by_another_process() {
    let rt = runtime();
    let root = axon_test_support::test_temp_path("gateway-ws-foreign-key");
    // 守护进程侧：启动时打开存储，此刻库里还没有任何 Key。
    let daemon_store = GatewayKeyStore::open(&root).expect("打开 Key 存储");
    let kernel = GatewayKernel::new_with_auth(
        RecordingIngress::idle(),
        ScriptedEgress::new(),
        TEST_CONNECTION_LIMIT,
        Some(Arc::new(
            GatewayAuth::from_token(TEST_AUTH_TOKEN)
                .expect("测试 token")
                .with_key_store(Arc::clone(&daemon_store)),
        )),
    );
    kernel.start().expect("启动内核");
    let adapter = HttpGatewayAdapter::new(
        "127.0.0.1:0",
        Arc::new(EventProviderRegistry::new(root.join("events"))),
    );
    adapter
        .start(kernel.context().expect("运行态上下文"))
        .expect("启动单端口 HTTP Gateway");
    let address = adapter.local_addr().expect("监听地址");

    // CLI 侧：另一个句柄签发；守护进程不重启，也不重新构造鉴权器。
    let issued = GatewayKeyStore::open(&root)
        .expect("第二份存储句柄")
        .create("手机直连")
        .expect("签发");

    // 1. 错误凭据仍然 401。
    let err = rt
        .block_on(connect_ws(address, "/gateway/v1/ws", Some("错误的凭据")))
        .expect_err("错误凭据不得建立 WS 连接");
    assert!(err.contains("401"), "错误凭据必须 401：{err}");

    // 2. 别进程签发的普通 Key 必须能完成 `/gateway/v1/ws` 握手并收到响应。
    rt.block_on(async {
        let mut ws = connect_ws(address, "/gateway/v1/ws", Some(&issued.plaintext))
            .await
            .expect("普通 Key 应能完成 WS 握手");
        ws.send(Message::Text(r#"{"type":"ping"}"#.into()))
            .await
            .expect("发送 ping");
        let pong = recv_json(&mut ws).await;
        assert_eq!(pong["type"], "pong");
        let _ = ws.close(None).await;
    });

    // 3. 同一把 Key 打管理面仍是 403：普通 Key 只拿到业务面。
    assert_eq!(
        plain_get_status(address, "/api/v1/keys", Some(&issued.plaintext)),
        403,
        "普通 Key 访问管理面必须 403"
    );

    adapter.stop();
}

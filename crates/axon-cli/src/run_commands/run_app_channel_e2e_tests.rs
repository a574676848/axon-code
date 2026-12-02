//! `app` 渠道端到端集成测试：串联入站来源、Daemon transportContext 与上游 HTTP 真实抓包 User-Agent。

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;

use axon_agent_runtime::{
    AgentModelMessage, PromptCacheProviderWireFormat, ProviderPromptCachePlanInput,
    ProviderPromptCachePlanRuntime, ProviderStreamProtocol, ProviderStreamingHttpRequestInput,
    ProviderStreamingHttpRequestRuntime, ProviderStreamingTransportOutcome, RunCancelToken,
};
use axon_client_identity::{ClientChannel, user_agent};
use axon_config::ProviderCapabilities;
use axon_domain::{
    AudienceContext, AudienceKind, DaemonSessionId, DisclosurePolicy, InteractionId,
    InteractionRecord, InteractionSource, ReplyRoute, ScopeRef,
};
use axon_provider_transport::{ProviderHttpTransportInput, ProviderHttpTransportRuntime};

use super::client_channel_of;

fn capture_upstream_once() -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("应能绑定本地回环端口");
    let address = listener.local_addr().expect("应能取得绑定地址");
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("应收到一次上游请求");
        let mut reader = BufReader::new(stream.try_clone().expect("克隆 TcpStream"));
        let mut head_lines = Vec::new();
        let mut content_length = 0_usize;
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).expect("读取请求头行");
            if read == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse::<usize>().unwrap_or(0);
            }
            head_lines.push(line);
        }
        if content_length > 0 {
            let mut body = vec![0_u8; content_length];
            let _ = reader.read_exact(&mut body);
        }
        let _ = sender.send(head_lines.concat());
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        stream
            .write_all(response.as_bytes())
            .expect("写入 SSE 响应");
        let _ = stream.flush();
    });
    (format!("http://{address}/v1"), receiver, handle)
}

#[test]
fn app_channel_turn_sends_axon_app_user_agent_to_upstream_provider() {
    // 1. 构造「桌面会话由移动端 App 续聊」的入站 Interaction，校验 origin_channel 为 app。
    let source = InteractionSource::new("desktop", "app-e2e-1")
        .and_then(|source| source.with_client("app"))
        .expect("合法 app 来源");
    let record = InteractionRecord::new(
        DaemonSessionId::new("01J8XQ7K3M4N5P6Q7R8S9T0V1W").expect("合法会话 ID"),
        InteractionId::new("interaction-app-e2e").expect("合法交互 ID"),
        source,
        ScopeRef::workspace("workspace-a").expect("合法作用域"),
        AudienceContext::new(AudienceKind::Private, DisclosurePolicy::PrivateOnly),
        ReplyRoute::new("app", "desktop-session-1").expect("合法路由"),
        "从手机继续这条会话",
        1,
    )
    .expect("应成功构造 Interaction");

    let transport_context = serde_json::json!({
        "channel": record.source.channel(),
        "originChannel": record.source.origin_channel(),
    });
    assert_eq!(record.source.origin_channel(), "app");

    // 2. 经入口通道解析函数得到 ClientChannel::App，规划上游 HTTP 请求并真实发往本地抓包服务端。
    let resolved_channel = client_channel_of(Some(&transport_context));
    assert_eq!(resolved_channel, ClientChannel::App);

    let (base_url, header_rx, server_handle) = capture_upstream_once();
    let messages = vec![AgentModelMessage::text("user", "ping from app")];
    let prompt_cache_plan = ProviderPromptCachePlanRuntime
        .plan(ProviderPromptCachePlanInput {
            provider_name: "local-capture".to_owned(),
            capabilities: ProviderCapabilities::stateless(),
            format: PromptCacheProviderWireFormat::OpenAiCompatibleChat,
            model_id: "test-model".to_owned(),
            context_window: 8_192,
            supports_tools: true,
            supports_vision: false,
            messages: messages.clone().into(),
            model_tools: Vec::new(),
            context_section_count: 1,
        })
        .expect("cache plan");

    let request_plan = ProviderStreamingHttpRequestRuntime
        .plan_with_channel(
            ProviderStreamingHttpRequestInput {
                provider_name: "local-capture".to_owned(),
                capabilities: ProviderCapabilities::stateless(),
                supports_vision: false,
                protocol: ProviderStreamProtocol::OpenAiCompatible,
                base_url,
                model_id: "test-model".to_owned(),
                messages: messages.into(),
                attachment_archive_root: None,
                model_tools: Vec::new(),
                prompt_cache_plan,
                api_key_env: None,
                api_key: Some("local-test-credential".to_owned()),
                service_tier: None,
                reasoning_effort: None,
                reasoning_summary: None,
                structured_output: None,
                server_conversation_state_ref: None,
                anthropic_max_tokens: 1_024,
            },
            resolved_channel,
        )
        .expect("HTTP 请求计划");

    let mut sse_lines = Vec::new();
    let outcome = ProviderHttpTransportRuntime
        .send_with_line_callback(
            ProviderHttpTransportInput {
                request_plan,
                timeout_ms: 5_000,
                enable_request_compression: false,
            },
            &RunCancelToken::default(),
            |line| sse_lines.push(line.to_owned()),
        )
        .expect("本地抓包传输应成功");
    assert!(
        matches!(
            outcome,
            ProviderStreamingTransportOutcome::StreamCompleted { http_status: 200 }
                | ProviderStreamingTransportOutcome::AggregatedStream {
                    http_status: 200,
                    ..
                }
        ),
        "上游 HTTP 抓包应返回 200 完成态，实际：{outcome:?}"
    );
    assert!(!sse_lines.is_empty(), "应收到 SSE 增量或完成行");

    let captured_headers = header_rx.recv().expect("应收到抓包请求头");
    server_handle.join().expect("本地抓包服务线程正常收口");

    let expected_ua = user_agent(ClientChannel::App);
    assert!(expected_ua.starts_with("axon-app/"));
    let captured_ua = captured_headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("user-agent")
                .then(|| value.trim().to_owned())
        })
        .expect("上游请求必须包含 User-Agent 头");
    assert_eq!(captured_ua, expected_ua);
}

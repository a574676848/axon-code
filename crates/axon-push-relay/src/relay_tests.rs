//! `axon-push-relay` 路由、鉴权、限流与上游转发集成测试。

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::{PushRelayConfig, start_push_relay_server};

#[derive(Clone, Default)]
struct UpstreamCapture {
    requests: Arc<Mutex<Vec<CapturedUpstreamRequest>>>,
}

#[derive(Clone)]
struct CapturedUpstreamRequest {
    path: String,
    auth: Option<String>,
    topic: Option<String>,
    collapse_id: Option<String>,
    body: Value,
}

async fn start_upstream_probe(status: StatusCode) -> (String, UpstreamCapture) {
    let capture = UpstreamCapture::default();
    let state = (capture.clone(), status);
    let app = Router::new()
        .route(
            "/3/device/{token}",
            post(
                |State((cap, code)): State<(UpstreamCapture, StatusCode)>,
                 axum::extract::Path(token): axum::extract::Path<String>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                    cap.requests.lock().unwrap().push(CapturedUpstreamRequest {
                        path: format!("/3/device/{token}"),
                        auth: headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned),
                        topic: headers
                            .get("apns-topic")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned),
                        collapse_id: headers
                            .get("apns-collapse-id")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned),
                        body: parsed,
                    });
                    (code, "upstream-ok")
                },
            ),
        )
        .route(
            "/v1/projects/{project}/messages:send",
            post(
                |State((cap, code)): State<(UpstreamCapture, StatusCode)>,
                 axum::extract::Path(project): axum::extract::Path<String>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let parsed = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                    cap.requests.lock().unwrap().push(CapturedUpstreamRequest {
                        path: format!("/v1/projects/{project}/messages:send"),
                        auth: headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned),
                        topic: None,
                        collapse_id: None,
                        body: parsed,
                    });
                    (code, "{\"name\":\"projects/demo/messages/1\"}")
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), capture)
}

async fn post_json(
    client: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
    payload: &Value,
) -> reqwest::Response {
    let body = serde_json::to_vec(payload).unwrap();
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .body(body);
    if let Some(token) = bearer {
        req = req.bearer_auth(token);
    }
    req.send().await.unwrap()
}

async fn read_json(response: reqwest::Response) -> Value {
    let bytes = response.bytes().await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn relay_forwards_apns_and_fcm_and_enforces_auth_and_rate_limit() {
    let (upstream_url, capture) = start_upstream_probe(StatusCode::OK).await;
    let relay = start_push_relay_server(PushRelayConfig {
        bind_addr: "127.0.0.1:0".to_owned(),
        auth_token: Some("relay-secret".to_owned()),
        allow_unauthenticated: false,
        max_requests_per_minute: 4,
        apns_endpoint: upstream_url.clone(),
        apns_topic: "com.axoncraft.ios".to_owned(),
        apns_bearer_token: Some("apns-jwt".to_owned()),
        fcm_endpoint: upstream_url,
        fcm_project_id: "axon-demo".to_owned(),
        fcm_bearer_token: Some("fcm-oauth".to_owned()),
    })
    .await
    .unwrap();

    let client = reqwest::Client::new();
    let send_url = format!("http://{}/push/v1/send", relay.http_addr);
    let health = client
        .get(format!("http://{}/health", relay.http_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let health_json = read_json(health).await;
    assert_eq!(health_json["apns_configured"], json!(true));
    assert_eq!(health_json["fcm_configured"], json!(true));

    let unauthorized = post_json(
        &client,
        &send_url,
        None,
        &json!({
            "notice_id": "n-unauth",
            "provider": "apns",
            "token": "dev-1",
            "title": "Axon",
            "body": "done"
        }),
    )
    .await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let apns_ok = post_json(
        &client,
        &send_url,
        Some("relay-secret"),
        &json!({
            "notice_id": "n-apns-1",
            "provider": "apns",
            "token": "ios-tok-1",
            "title": "Axon 任务完成",
            "body": "可回到对话查看结果。",
            "deep_link": "axon://session/s-1?turnId=t-1",
            "privacy_mode": "redacted"
        }),
    )
    .await;
    assert_eq!(apns_ok.status(), StatusCode::OK);

    let fcm_ok = post_json(
        &client,
        &send_url,
        Some("relay-secret"),
        &json!({
            "notice_id": "n-fcm-1",
            "provider": "fcm",
            "token": "and-tok-1",
            "title": "Axon 等待你回答问题",
            "body": "请确认迁移方案",
            "deep_link": "axon://session/s-1?interactionId=q-1",
            "privacy_mode": "summary",
            "event": {
                "kind": "question_pending",
                "session_id": "s-1",
                "interaction_id": "q-1"
            }
        }),
    )
    .await;
    assert_eq!(fcm_ok.status(), StatusCode::OK);

    let third_ok = post_json(
        &client,
        &send_url,
        Some("relay-secret"),
        &json!({
            "notice_id": "n-fcm-2",
            "provider": "fcm",
            "token": "and-tok-2",
            "title": "Axon",
            "body": "ping"
        }),
    )
    .await;
    assert_eq!(third_ok.status(), StatusCode::OK);

    let rate_limited = post_json(
        &client,
        &send_url,
        Some("relay-secret"),
        &json!({
            "notice_id": "n-fcm-3",
            "provider": "fcm",
            "token": "and-tok-3",
            "title": "Axon",
            "body": "blocked"
        }),
    )
    .await;
    assert_eq!(rate_limited.status(), StatusCode::TOO_MANY_REQUESTS);

    let captured = capture.requests.lock().unwrap().clone();
    assert_eq!(captured.len(), 3);
    assert_eq!(captured[0].path, "/3/device/ios-tok-1");
    assert_eq!(captured[0].auth.as_deref(), Some("bearer apns-jwt"));
    assert_eq!(captured[0].topic.as_deref(), Some("com.axoncraft.ios"));
    let expected_collapse_id = crate::providers::apns_collapse_id("n-apns-1");
    assert_eq!(expected_collapse_id.len(), 64);
    assert_eq!(
        captured[0].collapse_id.as_deref(),
        Some(expected_collapse_id.as_str())
    );
    assert_eq!(
        captured[0].body["axon"]["deep_link"],
        json!("axon://session/s-1?turnId=t-1")
    );
    assert_eq!(captured[1].path, "/v1/projects/axon-demo/messages:send");
    assert_eq!(captured[1].auth.as_deref(), Some("Bearer fcm-oauth"));
    assert_eq!(
        captured[1].body["message"]["data"]["interaction_id"],
        json!("q-1")
    );

    relay.shutdown().await;
}

#[tokio::test]
async fn relay_maps_upstream_gone_to_410_and_rejects_bad_deep_link() {
    let (upstream_url, _) = start_upstream_probe(StatusCode::GONE).await;
    let relay = start_push_relay_server(PushRelayConfig {
        bind_addr: "127.0.0.1:0".to_owned(),
        allow_unauthenticated: true,
        apns_endpoint: upstream_url,
        apns_topic: "com.axoncraft.ios".to_owned(),
        apns_bearer_token: Some("apns-jwt".to_owned()),
        ..PushRelayConfig::default()
    })
    .await
    .unwrap();

    let client = reqwest::Client::new();
    let send_url = format!("http://{}/push/v1/send", relay.http_addr);
    let bad_link = post_json(
        &client,
        &send_url,
        None,
        &json!({
            "notice_id": "n-bad",
            "provider": "apns",
            "token": "ios-tok",
            "title": "Axon",
            "body": "bad",
            "deep_link": "https://evil.example"
        }),
    )
    .await;
    assert_eq!(bad_link.status(), StatusCode::BAD_REQUEST);

    let gone = post_json(
        &client,
        &send_url,
        None,
        &json!({
            "notice_id": "n-gone",
            "provider": "apns",
            "token": "expired-tok",
            "title": "Axon",
            "body": "done"
        }),
    )
    .await;
    assert_eq!(gone.status(), StatusCode::GONE);
    let gone_json = read_json(gone).await;
    assert_eq!(gone_json["code"], json!("device_token_invalid"));

    relay.shutdown().await;
}

#[tokio::test]
async fn relay_fails_closed_without_auth_token_and_rate_limits_before_auth() {
    let err = match start_push_relay_server(PushRelayConfig {
        bind_addr: "127.0.0.1:0".to_owned(),
        ..PushRelayConfig::default()
    })
    .await
    {
        Ok(_) => panic!("expected fail-closed startup error without auth token"),
        Err(message) => message,
    };
    assert!(err.contains("AXON_PUSH_RELAY_TOKEN"));

    let (upstream_url, _) = start_upstream_probe(StatusCode::OK).await;
    let relay = start_push_relay_server(PushRelayConfig {
        bind_addr: "127.0.0.1:0".to_owned(),
        auth_token: Some("top-secret-token".to_owned()),
        allow_unauthenticated: false,
        max_requests_per_minute: 2,
        apns_endpoint: upstream_url,
        apns_topic: "com.axoncraft.ios".to_owned(),
        apns_bearer_token: Some("apns-jwt".to_owned()),
        ..PushRelayConfig::default()
    })
    .await
    .unwrap();

    let client = reqwest::Client::new();
    let send_url = format!("http://{}/push/v1/send", relay.http_addr);
    let payload = json!({
        "notice_id": "n-brute",
        "provider": "apns",
        "token": "ios-tok",
        "title": "Axon",
        "body": "probe"
    });
    assert_eq!(
        post_json(&client, &send_url, None, &payload).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_json(&client, &send_url, None, &payload).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_json(&client, &send_url, None, &payload).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    relay.shutdown().await;
}

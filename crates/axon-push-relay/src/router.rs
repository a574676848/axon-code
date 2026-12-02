//! `axon-push-relay` HTTP 路由、鉴权与输入校验。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Serialize;

use crate::model::{PushRelayConfig, RelayHealthResponse, RelayPushRequest};
use crate::providers::forward_push;
use crate::rate_limit::IpRateLimiter;

const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_TOKEN_BYTES: usize = 4096;

#[derive(Clone)]
struct RelayState {
    config: Arc<PushRelayConfig>,
    client: reqwest::Client,
    limiter: Arc<IpRateLimiter>,
}

/// 构建无状态推送中继 HTTP Router。
///
/// # Errors
///
/// 底层 HTTP 客户端初始化失败时返回中文错误信息。
pub fn build_router(config: PushRelayConfig) -> Result<Router, String> {
    axon_rustls_provider::ensure_rustls_crypto_provider();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("初始化推送中继 HTTP 客户端失败：{error}"))?;
    let limiter = Arc::new(IpRateLimiter::new(config.max_requests_per_minute));
    let state = RelayState {
        config: Arc::new(config),
        client,
        limiter,
    };
    Ok(Router::new()
        .route("/health", get(health_handler))
        .route("/push/v1/send", post(send_handler))
        .with_state(state))
}

async fn health_handler(State(state): State<RelayState>) -> Response {
    let apns_configured = state
        .config
        .apns_bearer_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
        && !state.config.apns_topic.trim().is_empty();
    let fcm_configured = !state.config.fcm_project_id.trim().is_empty()
        && state
            .config
            .fcm_bearer_token
            .as_deref()
            .is_some_and(|token| !token.trim().is_empty());
    json_response(
        StatusCode::OK,
        &RelayHealthResponse {
            ok: true,
            service: "axon-push-relay",
            apns_configured,
            fcm_configured,
        },
    )
}

async fn send_handler(
    State(state): State<RelayState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorize_bearer(&headers, state.config.auth_token.as_deref()) {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "缺少有效的推送中继 Bearer 鉴权令牌",
        );
    }

    let source_ip = connect_info
        .map(|Extension(ConnectInfo(addr))| addr.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    if !state.limiter.allow(source_ip) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "推送请求过于频繁，请稍后重试",
        );
    }

    if body.len() > MAX_BODY_BYTES {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "推送请求体过大",
        );
    }

    let request: RelayPushRequest = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("推送 JSON 解析失败：{error}"),
            );
        }
    };

    if let Err(message) = validate_push_request(&request) {
        return error_response(StatusCode::BAD_REQUEST, "invalid_request", &message);
    }

    match forward_push(&state.client, &state.config, &request).await {
        Ok((status, reply)) => json_response(status, &reply),
        Err((status, code, message)) => error_response(status, &code, &message),
    }
}

fn validate_push_request(request: &RelayPushRequest) -> Result<(), String> {
    if request.notice_id.trim().is_empty() || request.notice_id.len() > 128 {
        return Err("notice_id 不能为空且不能超过 128 字节".to_owned());
    }
    if !matches!(request.provider.as_str(), "apns" | "fcm") {
        return Err("provider 必须为 apns 或 fcm".to_owned());
    }
    if request.token.trim().is_empty() || request.token.len() > MAX_TOKEN_BYTES {
        return Err("设备推送令牌不能为空且长度须有效".to_owned());
    }
    if request.title.trim().is_empty() {
        return Err("通知标题不能为空".to_owned());
    }
    if !request.deep_link.trim().is_empty() && !request.deep_link.starts_with("axon://") {
        return Err("deep_link 必须使用 axon:// 协议头".to_owned());
    }
    Ok(())
}

fn authorize_bearer(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let Some(expected) = expected.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    let Some(header_value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some(token) = header_value
        .strip_prefix("Bearer ")
        .or_else(|| header_value.strip_prefix("bearer "))
        .map(str::trim)
    else {
        return false;
    };
    constant_time_eq(token.as_bytes(), expected.as_bytes())
}

fn constant_time_eq(lhs: &[u8], rhs: &[u8]) -> bool {
    if lhs.len() != rhs.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (left, right) in lhs.iter().zip(rhs.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

fn json_response<T: Serialize>(status: StatusCode, value: &T) -> Response {
    match serde_json::to_vec(value) {
        Ok(bytes) => (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("序列化推送中继响应失败：{error}"),
        )
            .into_response(),
    }
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    #[derive(Serialize)]
    struct ErrorBody<'a> {
        ok: bool,
        code: &'a str,
        error: &'a str,
    }
    json_response(
        status,
        &ErrorBody {
            ok: false,
            code,
            error: message,
        },
    )
}

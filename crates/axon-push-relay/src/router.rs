//! `axon-push-relay` HTTP 路由、鉴权与输入校验。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Serialize;
use url::Url;

use crate::model::{PushRelayConfig, RelayHealthResponse, RelayPushRequest};
use crate::providers::forward_push;
use crate::rate_limit::IpRateLimiter;

const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_TOKEN_BYTES: usize = 4096;
const MAX_DEEP_LINK_BYTES: usize = 512;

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
/// 未配置鉴权令牌且未显式允许无鉴权启动、或底层 HTTP 客户端初始化失败时返回中文错误信息。
pub fn build_router(config: PushRelayConfig) -> Result<Router, String> {
    let has_auth_token = config
        .auth_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty());
    if !has_auth_token && !config.allow_unauthenticated {
        return Err(
            "未配置推送中继鉴权令牌（AXON_PUSH_RELAY_TOKEN）；如需在测试环境关闭鉴权，请显式传入 --allow-unauthenticated"
                .to_owned(),
        );
    }
    axon_rustls_provider::ensure_rustls_crypto_provider();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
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
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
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

    if !authorize_bearer(&headers, state.config.auth_token.as_deref()) {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "缺少有效的推送中继 Bearer 鉴权令牌",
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
    let notice_id = request.notice_id.trim();
    if notice_id.is_empty() || notice_id.len() > 128 || notice_id.chars().any(char::is_control) {
        return Err("notice_id 不能为空、不能超过 128 字节且不能包含控制字符".to_owned());
    }
    if !matches!(request.provider.as_str(), "apns" | "fcm") {
        return Err("provider 必须为 apns 或 fcm".to_owned());
    }
    let token = request.token.trim();
    if token.is_empty()
        || token.len() > MAX_TOKEN_BYTES
        || token
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("设备推送令牌不能为空、长度须有效且不能包含空白或控制字符".to_owned());
    }
    if request.title.trim().is_empty() || request.title.chars().any(char::is_control) {
        return Err("通知标题不能为空且不能包含控制字符".to_owned());
    }
    let deep_link = request.deep_link.trim();
    if !deep_link.is_empty() {
        if deep_link.len() > MAX_DEEP_LINK_BYTES
            || deep_link
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err("deep_link 长度或字符格式无效".to_owned());
        }
        let parsed = Url::parse(deep_link)
            .map_err(|_| "deep_link 必须为合法的 axon://session/... URL".to_owned())?;
        let has_session_segment = parsed
            .path_segments()
            .and_then(|mut segments| segments.find(|seg| !seg.is_empty()))
            .is_some();
        if parsed.scheme() != "axon" || parsed.host_str() != Some("session") || !has_session_segment
        {
            return Err("deep_link 必须采用 axon://session/<id> 格式".to_owned());
        }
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
    let max_len = lhs.len().max(rhs.len());
    let mut diff = u8::from((lhs.len() ^ rhs.len()) != 0);
    for index in 0..max_len {
        let a = *lhs.get(index).unwrap_or(&0);
        let b = *rhs.get(index).unwrap_or(&0);
        diff |= a ^ b;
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

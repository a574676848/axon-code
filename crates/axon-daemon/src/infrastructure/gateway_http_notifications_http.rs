//! `/gateway/v1/notifications` 的 HTTP 处理层。
//!
//! 传输准入、鉴权、请求体读取与后端调用集中在这里；DTO、校验与限流仍在
//! `gateway_http_notifications`，两者保持单一职责。

use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::Method;
use axum::response::Response;

use super::gateway_http_notifications::{
    MAX_NOTIFICATION_ID_CHARS, NotificationBackendError, NotificationDismissReceipt,
    NotificationListReceipt, NotificationSubmitReceipt, backend_error_response, parse_submission,
};
use super::gateway_http_response::{
    accepted, close_if_unread_body, declared_length, json_error, json_error_reason, json_ok,
    media_type, request_head_bytes, request_may_have_body,
};
use super::gateway_http_routes::{authorize_request_async, run_blocking};
use super::{BlockingClass, GatewayHttpState, MAX_HEADER_BYTES};
use crate::infrastructure::gateway_kernel::GatewayKernelError;

/// 通知请求体上限；通知是轻量摘要，不需要事件提交那条 300 MiB 通道。
const NOTIFICATION_BODY_BYTES: usize = 256 * 1024;

/// 集合入口：`POST` 提交，`GET` 列表。
pub(super) async fn notifications_collection(
    State(state): State<Arc<GatewayHttpState>>,
    request: Request,
) -> Response {
    match *request.method() {
        Method::POST => submit_notification(state, request).await,
        Method::GET => list_notifications(state, request).await,
        _ => {
            let may_have_body = request_may_have_body(request.headers());
            close_if_unread_body(json_error(405, "method_not_allowed"), may_have_body)
        }
    }
}

async fn submit_notification(state: Arc<GatewayHttpState>, request: Request) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
        }
        Err(_) => {
            return close_if_unread_body(json_error(503, "gateway_unavailable"), may_have_body);
        }
    };
    let (parts, body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if !authorize_request_async(&state, &parts.headers, &parts.uri).await {
        return close_if_unread_body(json_error(401, "unauthorized"), may_have_body);
    }
    if !media_type(&parts.headers).eq_ignore_ascii_case("application/json") {
        return close_if_unread_body(json_error(415, "content_type_required"), may_have_body);
    }
    let Some(declared) = declared_length(&parts.headers) else {
        return close_if_unread_body(json_error(411, "content_length_required"), may_have_body);
    };
    if declared > NOTIFICATION_BODY_BYTES {
        return close_if_unread_body(json_error(413, "body_too_large"), may_have_body);
    }
    let body = match axum::body::to_bytes(body, NOTIFICATION_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => return close_if_unread_body(json_error(413, "body_too_large"), true),
    };
    let job_state = Arc::clone(&state);
    run_blocking(&state, BlockingClass::Submit, move || {
        let _permit = permit;
        let now = unix_now_ms();
        let submission = match parse_submission(&body, now) {
            Ok(submission) => submission,
            Err(code) => {
                let status = if code == "event_expired" { 410 } else { 400 };
                return json_error(status, code);
            }
        };
        if !job_state
            .notification_rate_limiter
            .admit(&submission.session_id, now)
        {
            return json_error_reason(
                429,
                "rate_limited",
                "rate_limited",
                "同一会话的通知提交过于频繁，请稍后重试",
            );
        }
        let Some(backend) = job_state.notification_backend.as_deref() else {
            return json_error_reason(
                503,
                "gateway_unavailable",
                "notification_unavailable",
                "通知服务尚未装配",
            );
        };
        let notification_id = submission.event.notification_id.clone();
        match backend.submit_notification(submission) {
            Ok(()) => accepted(&NotificationSubmitReceipt {
                notification_id,
                accepted: true,
            }),
            Err(error) => notification_backend_response(&job_state, error),
        }
    })
    .await
}

/// 单条通知入口：`DELETE` 撤回。
pub(super) async fn dismiss_notification(
    State(state): State<Arc<GatewayHttpState>>,
    Path(notification_id): Path<String>,
    request: Request,
) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
        }
        Err(_) => {
            return close_if_unread_body(json_error(503, "gateway_unavailable"), may_have_body);
        }
    };
    let (parts, _body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if parts.method != Method::DELETE {
        return close_if_unread_body(json_error(405, "method_not_allowed"), may_have_body);
    }
    if !authorize_request_async(&state, &parts.headers, &parts.uri).await {
        return close_if_unread_body(json_error(401, "unauthorized"), may_have_body);
    }
    let session_id = match required_query_param(parts.uri.query(), "sessionId") {
        Ok(session_id) => session_id,
        Err(response) => return close_if_unread_body(response, may_have_body),
    };
    let notification_id = match validate_identifier(&notification_id, MAX_NOTIFICATION_ID_CHARS) {
        Ok(id) => id,
        Err(()) => return close_if_unread_body(json_error(400, "invalid_event"), may_have_body),
    };
    let job_state = Arc::clone(&state);
    run_blocking(&state, BlockingClass::Submit, move || {
        let _permit = permit;
        let Some(backend) = job_state.notification_backend.as_deref() else {
            return json_error_reason(
                503,
                "gateway_unavailable",
                "notification_unavailable",
                "通知服务尚未装配",
            );
        };
        match backend.dismiss_notification(&session_id, &notification_id) {
            Ok(()) => json_ok(&NotificationDismissReceipt {
                notification_id,
                dismissed: true,
            }),
            Err(error) => notification_backend_response(&job_state, error),
        }
    })
    .await
}

async fn list_notifications(state: Arc<GatewayHttpState>, request: Request) -> Response {
    let may_have_body = request_may_have_body(request.headers());
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return close_if_unread_body(json_error(429, "gateway_busy"), may_have_body);
        }
        Err(_) => {
            return close_if_unread_body(json_error(503, "gateway_unavailable"), may_have_body);
        }
    };
    let (parts, _body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return close_if_unread_body(json_error(431, "headers_too_large"), may_have_body);
    }
    if !authorize_request_async(&state, &parts.headers, &parts.uri).await {
        return close_if_unread_body(json_error(401, "unauthorized"), may_have_body);
    }
    let session_id = match required_query_param(parts.uri.query(), "sessionId") {
        Ok(session_id) => session_id,
        Err(response) => return close_if_unread_body(response, may_have_body),
    };
    let limit = match optional_query_param(parts.uri.query(), "limit") {
        Ok(Some(raw)) => match raw.parse::<u32>() {
            Ok(0) | Err(_) => {
                return close_if_unread_body(json_error(400, "invalid_event"), may_have_body);
            }
            Ok(value) => value.min(200),
        },
        Ok(None) => 50,
        Err(response) => return close_if_unread_body(response, may_have_body),
    };
    let job_state = Arc::clone(&state);
    run_blocking(&state, BlockingClass::Read, move || {
        let _permit = permit;
        let Some(backend) = job_state.notification_backend.as_deref() else {
            return json_error_reason(
                503,
                "gateway_unavailable",
                "notification_unavailable",
                "通知服务尚未装配",
            );
        };
        match backend.list_notifications(&session_id, limit) {
            Ok(notifications) => json_ok(&NotificationListReceipt { notifications }),
            Err(error) => notification_backend_response(&job_state, error),
        }
    })
    .await
}

fn notification_backend_response(
    state: &GatewayHttpState,
    error: NotificationBackendError,
) -> Response {
    let (status, code, message) = backend_error_response(error);
    state.log_access(
        "WARNING",
        &format!("[gateway-notifications] 请求失败 status={status} code={code} message={message}"),
    );
    json_error_reason(status, code, code, &message)
}

fn required_query_param(query: Option<&str>, key: &str) -> Result<String, Response> {
    match optional_query_param(query, key) {
        Ok(Some(value)) if !value.trim().is_empty() => {
            validate_identifier(&value, MAX_NOTIFICATION_ID_CHARS)
                .map_err(|()| json_error(400, "invalid_event"))
        }
        Ok(_) => Err(json_error_reason(
            400,
            "session_missing",
            "session_missing",
            "缺少 sessionId",
        )),
        Err(response) => Err(response),
    }
}

fn optional_query_param(query: Option<&str>, key: &str) -> Result<Option<String>, Response> {
    let Some(query) = query else {
        return Ok(None);
    };
    let mut found = None;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if name == key {
            if found.is_some() {
                return Err(json_error(400, "invalid_event"));
            }
            found = Some(value.into_owned());
        }
    }
    Ok(found)
}

fn validate_identifier(value: &str, max_chars: usize) -> Result<String, ()> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || trimmed.chars().any(char::is_control)
    {
        return Err(());
    }
    Ok(trimmed.to_owned())
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

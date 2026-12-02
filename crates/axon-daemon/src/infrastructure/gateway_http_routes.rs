//! Gateway HTTP 路由、准入与访问日志。
//!
//! HTTP 语义（路径匹配、方法、连接管理）全部交给 axum；这里只保留网关自己的
//! 准入规则与业务分派。同步业务统一在线程池执行，运行时的 IO 线程不再被
//! 慢请求占住，因此单个慢请求不会堵住其后所有请求。

use super::gateway_http_events::{GatewayRoute, audit_submit_rejection, normalized_event};
use super::gateway_http_response::{
    accepted, bearer, chunked_transfer, declared_length, from_extension, json_error,
    json_error_reason, json_ok, media_type, request_head_bytes, request_target, unauthorized,
    unified_not_found,
};
use super::gateway_route_limits::{BodyAdmission, admit_body, body_limit};
use super::{
    BlockingClass, GatewayHttpResponse, GatewayHttpState, MAX_HEADER_BYTES, SATURATION_WAIT,
    SLOW_REQUEST_MS,
};
use crate::infrastructure::gateway_auth::{GatewayIdentity, query_token};
use crate::infrastructure::gateway_kernel::GatewayKernelError;
use crate::infrastructure::gateway_websocket::{
    GatewayWsSocket, MAX_WS_FRAME_BYTES, MAX_WS_MESSAGE_BYTES, serve_ws_session,
};
use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;

/// 读数之间饱和（读池排队超时）的累计次数。
static READ_SATURATION_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 提交侧饱和（提交池排队超时）的累计次数。
static SUBMIT_SATURATION_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
use axum::response::Response;
use axum::routing::any;
use std::sync::Arc;
use std::time::Instant;

/// 会话级固定接口：上下文快照与静默轮次收口。
#[path = "gateway_session_endpoints.rs"]
mod session_endpoints;

/// 构造网关路由。
pub(super) fn router(state: Arc<GatewayHttpState>, max_body_bytes: usize) -> Router {
    Router::new()
        .route("/gateway/v1/events", any(event_generic))
        .route("/gateway/v1/events/{provider}", any(event_envelope))
        .route("/gateway/v1/events/{provider}/raw", any(event_raw))
        .route(
            "/gateway/v1/interactions/{interaction_id}",
            any(interaction),
        )
        .route("/gateway/v1/pair/redeem", any(pair_redeem))
        .route("/gateway/v1/ws", any(gateway_ws_upgrade))
        .route("/api/v1/voice", any(super::gateway_voice::voice_ws))
        .route(
            "/api/v1/voice/status",
            any(super::gateway_voice_tts::voice_status),
        )
        .route(
            "/api/v1/voice/tts",
            any(super::gateway_voice_tts::voice_tts),
        )
        .route(
            "/api/v1/voice/cue",
            any(super::gateway_voice_tts::voice_cue),
        )
        .route("/api/v1/{*rest}", any(custom))
        .route(
            "/api/v1/sessions/{session_id}/context-snapshot",
            any(session_endpoints::context_snapshot),
        )
        .route(
            "/api/v1/sessions/{session_id}/live",
            any(session_endpoints::live),
        )
        .route(
            "/api/v1/sessions/{session_id}/settle-silent-turn",
            any(session_endpoints::settle_silent_turn),
        )
        .fallback(unknown)
        .with_state(Arc::clone(&state))
        .layer(middleware::from_fn_with_state(state, access_log))
        .layer(DefaultBodyLimit::max(max_body_bytes))
}

/// 访问日志：状态码、耗时与慢请求标记落在同一行，偶发卡顿事后可归因。
///
/// 只有服务端错误（5xx）才记 WARNING。慢请求与客户端 4xx 属于正常运行时现象，
/// 用 `slow=true` 保留可检索性即可：实测单日 1399 条访问日志告警里没有一条 5xx，
/// 全是 status=200 的慢请求（1240 条）与探活 404（139 条），一律按 WARNING 记
/// 只会把真正的告警淹掉。
async fn access_log(
    State(state): State<Arc<GatewayHttpState>>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let started = Instant::now();
    let response = next.run(request).await;
    let elapsed_ms = started.elapsed().as_millis();
    let status = response.status().as_u16();
    let slow = elapsed_ms >= SLOW_REQUEST_MS;
    let level = if status >= 500 { "WARNING" } else { "INFO" };
    state.log_access(
        level,
        &format!(
            "gateway-http method={method} path={path} status={status} elapsed_ms={elapsed_ms} slow={slow}"
        ),
    );
    response
}

async fn gateway_ws_upgrade(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !state.context.authorize_header(bearer(&headers)) {
        return unauthorized();
    }
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    let context = state.context.clone();
    let stop = Arc::clone(&state.stop);
    upgrade
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .max_message_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| async move {
            if let Err(error) = serve_ws_session(GatewayWsSocket::Axum(socket), context, stop).await
            {
                axon_logger::debug(&format!("[gateway-http-ws] 会话结束 原因={error}"));
            }
        })
}

const MAX_PAIR_REDEEM_BODY_BYTES: usize = 4 * 1024;

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PairRedeemBody {
    #[serde(default)]
    pair_token: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 移动端扫描配对二维码后，凭一次性 `pairToken` 兑换受限普通 Key。
async fn pair_redeem(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return json_error(429, "gateway_busy");
        }
        Err(_) => return json_error(503, "gateway_unavailable"),
    };
    let socket_peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|axum::extract::ConnectInfo(address)| address.ip().to_string());
    let (parts, body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return json_error(431, "headers_too_large");
    }
    if parts.method != Method::POST {
        return json_error(405, "method_not_allowed");
    }
    if !media_type(&parts.headers).eq_ignore_ascii_case("application/json") {
        return json_error(415, "content_type_required");
    }
    let Some(declared) = declared_length(&parts.headers) else {
        return json_error(411, "content_length_required");
    };
    if declared > MAX_PAIR_REDEEM_BODY_BYTES {
        return json_error(413, "body_too_large");
    }
    let bearer_token = bearer(&parts.headers)
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let peer = peer_address(&parts.headers).or(socket_peer);
    let body = match axum::body::to_bytes(body, MAX_PAIR_REDEEM_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => return json_error(413, "body_too_large"),
    };
    let job_state = Arc::clone(&state);
    run_blocking(&state, BlockingClass::Submit, move || {
        let _permit = permit;
        let (Some(pairing_store), Some(key_store)) = (
            job_state.pairing_store.as_ref(),
            job_state.context.key_store(),
        ) else {
            return json_error(503, "pairing_unavailable");
        };
        let parsed: PairRedeemBody = if body.is_empty() {
            PairRedeemBody::default()
        } else {
            let Ok(parsed) = serde_json::from_slice(&body) else {
                return json_error(400, "invalid_json");
            };
            parsed
        };
        let Some(token) = bearer_token
            .or(parsed.pair_token)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        else {
            return json_error(401, "pairing_token_invalid");
        };
        match pairing_store.redeem(
            &token,
            &key_store,
            parsed.device_name.as_deref(),
            peer.as_deref(),
        ) {
            Ok(issued) => json_ok(&serde_json::json!({
                "id": issued.id,
                "label": issued.label,
                "plaintext": issued.plaintext,
                "createdAtMs": unix_now_ms(),
            })),
            Err(super::GatewayPairingError::InvalidOrExpired) => {
                json_error(401, "pairing_token_invalid")
            }
            Err(error) => {
                json_error_reason(500, "pairing_failed", "pairing_failed", &error.to_string())
            }
        }
    })
    .await
}

async fn event_generic(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
    serve_route(state, request, GatewayRoute::Generic).await
}

async fn event_envelope(
    State(state): State<Arc<GatewayHttpState>>,
    Path(provider): Path<String>,
    request: Request,
) -> Response {
    match GatewayRoute::provider(&provider, false) {
        Some(route) => serve_route(state, request, route).await,
        None => json_error(404, "not_found"),
    }
}

async fn event_raw(
    State(state): State<Arc<GatewayHttpState>>,
    Path(provider): Path<String>,
    request: Request,
) -> Response {
    match GatewayRoute::provider(&provider, true) {
        Some(route) => serve_route(state, request, route).await,
        None => json_error(404, "not_found"),
    }
}

async fn interaction(
    State(state): State<Arc<GatewayHttpState>>,
    Path(interaction_id): Path<String>,
    request: Request,
) -> Response {
    match GatewayRoute::interaction(&interaction_id) {
        Some(route) => serve_route(state, request, route).await,
        None => json_error(404, "not_found"),
    }
}

/// 网关自身路由的统一分派：准入、方法、鉴权、报文校验，最后落到阻塞池执行业务。
async fn serve_route(
    state: Arc<GatewayHttpState>,
    request: Request,
    route: GatewayRoute,
) -> Response {
    // 连接名额先于一切：与既有实现一致，拥塞时不会先做鉴权与解析。
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return json_error(429, "gateway_busy");
        }
        Err(_) => return json_error(503, "gateway_unavailable"),
    };
    let (parts, body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return json_error(431, "headers_too_large");
    }
    // 方法口径与既有实现逐分支一致：GET 只服务交互查询，POST 只服务事件提交，
    // 命中了路由但方法不匹配时按路径族分别给 404 或 405。
    let is_event = !matches!(route, GatewayRoute::Interaction(_));
    match parts.method.as_str() {
        "GET" => {
            if is_event {
                return json_error(404, "not_found");
            }
        }
        "POST" => {
            if !is_event {
                return json_error(404, "not_found");
            }
        }
        _ => return json_error(405, "method_not_allowed"),
    }
    if let Some(response) = guard_event_request(&state, &parts.method, &parts.uri, &parts.headers) {
        return response;
    }
    let body = match axum::body::to_bytes(body, state.max_body_bytes).await {
        Ok(bytes) => bytes,
        Err(_) => return json_error(413, "body_too_large"),
    };
    let job_state = Arc::clone(&state);
    // 交互结果查询是只读，事件提交是写入：两者分池，读数不占提交的名额。
    let class = BlockingClass::of(&parts.method);
    run_blocking(&state, class, move || {
        // 名额持有到响应生成，连接上限覆盖整个请求生命周期。
        let _permit = permit;
        match route {
            GatewayRoute::Interaction(id) => interaction_response(&job_state, &id),
            other => submit_event(&job_state, &other, &body),
        }
    })
    .await
}

/// 事件/交互路由的鉴权与报文校验；通过时返回 None。
fn guard_event_request(
    state: &GatewayHttpState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<Response> {
    if !state
        .context
        .authorize_request(bearer(headers), query_token(request_target(uri)))
    {
        return Some(json_error(401, "unauthorized"));
    }
    if method != Method::POST {
        return None;
    }
    if !media_type(headers).eq_ignore_ascii_case("application/json") {
        return Some(json_error(415, "content_type_required"));
    }
    let Some(content_length) = declared_length(headers) else {
        return Some(json_error(411, "content_length_required"));
    };
    (content_length > state.max_body_bytes).then(|| json_error(413, "body_too_large"))
}

/// 自定义扩展路由族：`/api/v1/*` 一律交给注入的处理器，未命中按统一模型 404。
async fn custom(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
    let permit = match state.context.try_acquire_connection() {
        Ok(permit) => permit,
        Err(GatewayKernelError::ConnectionLimitReached(_)) => {
            return json_error(429, "gateway_busy");
        }
        Err(_) => return json_error(503, "gateway_unavailable"),
    };
    /*
     * 直连场景的来源 IP：由 `into_make_service_with_connect_info` 注入到请求扩展里。
     *
     * 必须在拆包之前取：拆包之后请求本体已经交出去了。它只用于审计，不参与鉴权。
     */
    let socket_peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|axum::extract::ConnectInfo(address)| address.ip().to_string());
    let (parts, body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return json_error(431, "headers_too_large");
    }
    // 身份在路由层解析：管理面禁止查询串通道这条规则必须落在这里，适配器拿不到豁免权。
    let identity = match identify_route(&state, &parts.headers, &parts.uri) {
        Ok(identity) => identity,
        Err(response) => return response,
    };
    // 正文上限逐路由取，不跟随 router 级取值：超限与非法分块都在读取正文之前拒绝，
    // 内存占用由路由契约决定，不由对端声明的体积决定。
    let route_limit = body_limit(parts.method.as_str(), parts.uri.path());
    let limit = match admit_body(
        route_limit,
        declared_length(&parts.headers),
        chunked_transfer(&parts.headers),
    ) {
        BodyAdmission::Allowed(limit) => limit,
        BodyAdmission::TooLarge => return json_error(413, "body_too_large"),
        BodyAdmission::LengthRequired => return json_error(411, "content_length_required"),
    };
    let Some(handler) = state.route_handler.clone() else {
        return unified_not_found();
    };
    let method = parts.method.as_str().to_owned();
    let blocking_class = BlockingClass::of(&parts.method);
    let path = parts.uri.path().to_owned();
    let query = parts.uri.query().map(str::to_owned);
    // 对端地址：反代场景取转发头，直连场景取连接的对端地址。两者都只用于审计。
    let peer = peer_address(&parts.headers).or(socket_peer);
    let body = match axum::body::to_bytes(body, limit).await {
        Ok(bytes) => bytes,
        Err(_) => return json_error(413, "body_too_large"),
    };
    run_blocking(&state, blocking_class, move || {
        let _permit = permit;
        handler
            .handle_request_as(
                &method,
                &path,
                query.as_deref(),
                &body,
                Some(&identity),
                peer.as_deref(),
            )
            .map_or_else(unified_not_found, from_extension)
    })
    .await
}

/// 管理面路径前缀。
const MANAGEMENT_PATH: &str = "/api/v1/keys";

/// 取对端地址：优先 `X-Forwarded-For` 的第一段，其次 `X-Real-IP`。
///
/// 只在写审计行时使用，**不参与任何鉴权判断**：这些头可以被客户端伪造，
/// 拿它做准入等于把安全策略交给对端。直连（没有反代）时两者都缺失，返回 None。
fn peer_address(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
    {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// 是否命中管理面路由族（`/api/v1/keys` 与 `/api/v1/keys/{id}`）。
///
/// 同时按原始路径与百分号解码后的路径判定：`/api/v1/%6beys` 与 `/api/v1/keys` 必须落到
/// 同一条规则上，否则编码一下就能绕过管理面的通道限制。
fn is_management_route(path: &str) -> bool {
    let decoded = percent_decoded(path);
    let decoded = String::from_utf8_lossy(&decoded);
    management_prefix(path) || management_prefix(decoded.as_ref())
}

/// 按前缀比对管理面路径。
fn management_prefix(path: &str) -> bool {
    path == MANAGEMENT_PATH || path.starts_with("/api/v1/keys/")
}

/// 把路径里的百分号转义还原成字节；不做 UTF-8 校验，非法转义按原样保留。
fn percent_decoded(path: &str) -> Vec<u8> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(byte) = bytes.get(index).copied() {
        if byte == b'%'
            && let Some(value) = bytes
                .get(index + 1)
                .copied()
                .and_then(hex_value)
                .zip(bytes.get(index + 2).copied().and_then(hex_value))
                .map(|(high, low)| (high << 4) | low)
        {
            decoded.push(value);
            index += 3;
            continue;
        }
        decoded.push(byte);
        index += 1;
    }
    decoded
}

/// 单个十六进制字符的取值。
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 解析本次 `/api/v1/*` 请求的身份；未通过时直接给出响应。
///
/// 管理面只认 `Authorization` 头：带 `?api_token=` 的请求即使 token 正确也一律 401，不得先
/// 按查询串通过再在适配器里拒。理由：各级访问日志与浏览器历史会留下完整 URL，
/// 超管 token 一旦落到那里就等于后端完全失守。普通 Key 能访问全部业务路由，管理面是 403
/// 而不是 401：它的凭据本身有效，缺的是权限级别。
fn identify_route(
    state: &GatewayHttpState,
    headers: &HeaderMap,
    uri: &Uri,
) -> Result<GatewayIdentity, Response> {
    if is_management_route(uri.path()) {
        if query_token(request_target(uri)).is_some() {
            return Err(unauthorized());
        }
        return match state.context.identify_header(bearer(headers)) {
            Some(GatewayIdentity::SuperAdmin) => Ok(GatewayIdentity::SuperAdmin),
            Some(GatewayIdentity::Key { .. }) => Err(forbidden()),
            None => Err(unauthorized()),
        };
    }
    state
        .context
        .identify_request(bearer(headers), query_token(request_target(uri)))
        .ok_or_else(unauthorized)
}

/// 超管专用面的 403 响应；沿用扩展路由族的统一错误模型。
fn forbidden() -> Response {
    from_extension(GatewayHttpResponse::error(
        403,
        "FORBIDDEN",
        "管理面只接受超管凭据，普通 Key 一律拒绝",
        None,
    ))
}

/// 未命中任何路由。
///
/// `/api/v1/` 前缀内一律按自定义路由族处理（鉴权后统一 404），前缀之外按
/// 既有口径给 404 或 405。
async fn unknown(State(state): State<Arc<GatewayHttpState>>, request: Request) -> Response {
    let (parts, _body) = request.into_parts();
    if request_head_bytes(&parts.method, &parts.uri, &parts.headers) > MAX_HEADER_BYTES {
        return json_error(431, "headers_too_large");
    }
    if parts.uri.path().starts_with("/api/v1/") {
        if !state.context.authorize_request(
            bearer(&parts.headers),
            query_token(request_target(&parts.uri)),
        ) {
            return unauthorized();
        }
        return unified_not_found();
    }
    match parts.method.as_str() {
        "GET" | "POST" => json_error(404, "not_found"),
        _ => json_error(405, "method_not_allowed"),
    }
}

/// 交互结果查询。
fn interaction_response(state: &GatewayHttpState, interaction_id: &str) -> Response {
    let Ok(id) = axon_domain::InteractionId::new(interaction_id) else {
        return json_error(400, "invalid_interaction_id");
    };
    match state.context.get_interaction_response(&id) {
        Ok(Some(response)) => json_ok(&response),
        Ok(None) => json_error(404, "interaction_not_found"),
        Err(_) => json_error(500, "gateway_error"),
    }
}

/// 外部事件提交。
///
/// 被入口策略拒绝时，回执带 `reason` 与 `message`，同时留一条带原因的审计日志：
/// 只有一行 403 的访问日志无法区分附件过多、已过期与时钟偏差。
fn submit_event(state: &GatewayHttpState, route: &GatewayRoute, body: &[u8]) -> Response {
    let audit = |level: &str, message: &str| state.log(level, message);
    let event = match normalized_event(route, body, &state.providers, &audit) {
        Ok(event) => event,
        Err(response) => return response,
    };
    // 审计要用到事件身份，但它随后会被 move 进 ingress。
    let identity = event.audit_identity();
    match state.context.submit_external_event(event) {
        Ok(receipt) => accepted(&receipt),
        Err(
            error @ (GatewayKernelError::IngressRejected { .. } | GatewayKernelError::Ingress(_)),
        ) => {
            let (reason, message) = error.ingress_rejection();
            audit_submit_rejection(&audit, &identity, reason, message);
            json_error_reason(403, "event_rejected", reason, message)
        }
        Err(GatewayKernelError::NotFound(_)) => json_error(404, "not_found"),
        Err(GatewayKernelError::InvalidQuery(_)) => json_error(400, "invalid_pagination"),
        Err(GatewayKernelError::Preparation(_)) => json_error(503, "event_prepare_failed"),
        Err(GatewayKernelError::InvalidLifecycle(_)) => json_error(503, "gateway_unavailable"),
        Err(GatewayKernelError::ConnectionLimitReached(_)) => json_error(429, "gateway_busy"),
        Err(
            GatewayKernelError::Adapter { .. }
            | GatewayKernelError::DuplicateAdapter(_)
            | GatewayKernelError::EmptyAdapterId,
        ) => json_error(503, "gateway_unavailable"),
    }
}

/// 在阻塞池执行同步业务；阻塞池满载时按排队预算快速失败，不无限排队。
///
/// 池按请求类别分开：读数走自己的池，提交因此不会因为读数多而在闸门外排队。
async fn run_blocking<F>(state: &GatewayHttpState, class: BlockingClass, job: F) -> Response
where
    F: FnOnce() -> Response + Send + 'static,
{
    let permit = match tokio::time::timeout(
        SATURATION_WAIT,
        Arc::clone(state.blocking_pool(class)).acquire_owned(),
    )
    .await
    {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => return json_error(503, "gateway_unavailable"),
        Err(_) => {
            /*
             * 闸门排队超时：读数与提交各自计数，每满一百次留一条 WARNING。
             *
             * 饱和原本只有访问日志里的一行 429，看不出「哪个池」、也看不出趋势；
             * 这两个计数器让「读数把自己挤满」与「提交被堵」在事后可区分。
             */
            let counter = match class {
                BlockingClass::Read => &READ_SATURATION_TOTAL,
                BlockingClass::Submit => &SUBMIT_SATURATION_TOTAL,
            };
            let total = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if total % 100 == 1 {
                axon_logger::warning(&format!("网关闸门饱和：class={:?} 累计={}", class, total));
            }
            return json_error(429, "gateway_busy");
        }
    };
    let response = tokio::task::spawn_blocking(job)
        .await
        .unwrap_or_else(|_| json_error(500, "gateway_error"));
    drop(permit);
    response
}

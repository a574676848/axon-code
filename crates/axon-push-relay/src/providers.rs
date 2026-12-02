//! APNs 与 FCM HTTP v1 无状态转发实现。

use std::collections::BTreeMap;

use axum::http::StatusCode;
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

use crate::model::{
    ApnsAlert, ApnsAps, ApnsPayload, PushRelayConfig, RelayPushRequest, RelaySendResponse,
};

pub(crate) async fn forward_push(
    client: &reqwest::Client,
    config: &PushRelayConfig,
    request: &RelayPushRequest,
) -> Result<(StatusCode, RelaySendResponse), (StatusCode, String, String)> {
    match request.provider.as_str() {
        "apns" => forward_apns(client, config, request).await,
        "fcm" => forward_fcm(client, config, request).await,
        _ => Err((
            StatusCode::BAD_REQUEST,
            "unsupported_provider".to_owned(),
            "仅支持 apns 或 fcm 推送通道".to_owned(),
        )),
    }
}

async fn forward_apns(
    client: &reqwest::Client,
    config: &PushRelayConfig,
    request: &RelayPushRequest,
) -> Result<(StatusCode, RelaySendResponse), (StatusCode, String, String)> {
    let token = config
        .apns_bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "apns_not_configured".to_owned(),
                "APNs 凭据未配置".to_owned(),
            )
        })?;
    let topic = config.apns_topic.trim();
    if topic.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "apns_topic_missing".to_owned(),
            "APNs topic 未配置".to_owned(),
        ));
    }

    let url = build_apns_url(&config.apns_endpoint, request.token.trim())?;
    let event_meta = request.event.clone().unwrap_or_default();
    let payload = ApnsPayload {
        aps: ApnsAps {
            alert: ApnsAlert {
                title: request.title.as_str(),
                body: request.body.as_str(),
            },
            sound: "default",
        },
        axon: json!({
            "notice_id": request.notice_id,
            "deep_link": request.deep_link,
            "privacy_mode": request.privacy_mode,
            "event": event_meta,
        }),
    };

    let body = serde_json::to_vec(&payload).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "apns_serialize_failed".to_owned(),
            format!("序列化 APNs 载荷失败：{error}"),
        )
    })?;

    let collapse_id = apns_collapse_id(&request.notice_id);
    let response = client
        .post(url)
        .header("authorization", format!("bearer {token}"))
        .header("apns-topic", topic)
        .header("apns-push-type", "alert")
        .header("apns-priority", "10")
        .header("apns-collapse-id", collapse_id)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|error| {
            let safe_error = error.without_url();
            (
                StatusCode::BAD_GATEWAY,
                "apns_upstream_unreachable".to_owned(),
                format!("连接 APNs 上游失败：{safe_error}"),
            )
        })?;

    map_upstream_response("apns", &request.notice_id, response).await
}

async fn forward_fcm(
    client: &reqwest::Client,
    config: &PushRelayConfig,
    request: &RelayPushRequest,
) -> Result<(StatusCode, RelaySendResponse), (StatusCode, String, String)> {
    let project_id = config.fcm_project_id.trim();
    let token = config
        .fcm_bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (Some(token), false) = (token, project_id.is_empty()) else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "fcm_not_configured".to_owned(),
            "FCM 项目 ID 或访问令牌未配置".to_owned(),
        ));
    };

    let url = build_fcm_url(&config.fcm_endpoint, project_id)?;
    let event_meta = request.event.clone().unwrap_or_default();
    let mut data = BTreeMap::new();
    data.insert("notice_id".to_owned(), request.notice_id.clone());
    data.insert("deep_link".to_owned(), request.deep_link.clone());
    data.insert("privacy_mode".to_owned(), request.privacy_mode.clone());
    data.insert("kind".to_owned(), event_meta.kind);
    data.insert("session_id".to_owned(), event_meta.session_id);
    data.insert("turn_id".to_owned(), event_meta.turn_id);
    data.insert("interaction_id".to_owned(), event_meta.interaction_id);

    let payload = json!({
        "message": {
            "token": request.token.trim(),
            "notification": {
                "title": request.title,
                "body": request.body,
            },
            "data": data,
            "android": {
                "priority": "HIGH",
                "collapse_key": request.notice_id,
            },
        }
    });

    let body = serde_json::to_vec(&payload).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "fcm_serialize_failed".to_owned(),
            format!("序列化 FCM 载荷失败：{error}"),
        )
    })?;

    let response = client
        .post(url)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|error| {
            let safe_error = error.without_url();
            (
                StatusCode::BAD_GATEWAY,
                "fcm_upstream_unreachable".to_owned(),
                format!("连接 FCM 上游失败：{safe_error}"),
            )
        })?;

    map_upstream_response("fcm", &request.notice_id, response).await
}

pub(crate) fn apns_collapse_id(notice_id: &str) -> String {
    hex::encode(Sha256::digest(notice_id.as_bytes()))
}

fn build_apns_url(endpoint: &str, device_token: &str) -> Result<Url, (StatusCode, String, String)> {
    let mut url = Url::parse(endpoint.trim()).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid_apns_endpoint".to_owned(),
            format!("APNs endpoint 配置无效：{error}"),
        )
    })?;
    {
        let mut segments = url.path_segments_mut().map_err(|()| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid_apns_endpoint".to_owned(),
                "APNs endpoint 不支持路径追加".to_owned(),
            )
        })?;
        segments.pop_if_empty();
        segments.push("3");
        segments.push("device");
        segments.push(device_token);
    }
    Ok(url)
}

fn build_fcm_url(endpoint: &str, project_id: &str) -> Result<Url, (StatusCode, String, String)> {
    let mut url = Url::parse(endpoint.trim()).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid_fcm_endpoint".to_owned(),
            format!("FCM endpoint 配置无效：{error}"),
        )
    })?;
    {
        let mut segments = url.path_segments_mut().map_err(|()| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid_fcm_endpoint".to_owned(),
                "FCM endpoint 不支持路径追加".to_owned(),
            )
        })?;
        segments.pop_if_empty();
        segments.push("v1");
        segments.push("projects");
        segments.push(project_id);
        segments.push("messages:send");
    }
    Ok(url)
}

async fn map_upstream_response(
    provider: &str,
    notice_id: &str,
    response: reqwest::Response,
) -> Result<(StatusCode, RelaySendResponse), (StatusCode, String, String)> {
    let upstream_status = response.status().as_u16();
    if response.status().is_success() {
        return Ok((
            StatusCode::OK,
            RelaySendResponse {
                ok: true,
                provider: provider.to_owned(),
                notice_id: notice_id.to_owned(),
                upstream_status,
                code: None,
                error: None,
            },
        ));
    }

    let detail = response.text().await.unwrap_or_default();
    if upstream_status == 410 || (upstream_status == 404 && detail.contains("UNREGISTERED")) {
        return Ok((
            StatusCode::GONE,
            RelaySendResponse {
                ok: false,
                provider: provider.to_owned(),
                notice_id: notice_id.to_owned(),
                upstream_status,
                code: Some("device_token_invalid".to_owned()),
                error: Some("设备推送令牌已失效，请重新注册".to_owned()),
            },
        ));
    }

    Err((
        StatusCode::BAD_GATEWAY,
        "upstream_rejected".to_owned(),
        format!("{provider} 上游拒绝请求（HTTP {upstream_status}）"),
    ))
}

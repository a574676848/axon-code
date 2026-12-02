//! `/api/v1/mobile/push/*` 网关推送设备管理与连通性测试适配器。
//!
//! 接受 [`GatewayIdentity::SuperAdmin`] 与 [`GatewayIdentity::Key`]，并按 Key ID 做
//! 严格归属隔离；列表接口只回脱敏后的摘要，绝不返回原始设备令牌或 Webhook 密钥。

use std::sync::Arc;

use axon_daemon::infrastructure::gateway_auth::GatewayIdentity;
use axon_daemon::{
    GatewayHttpResponse, GatewayHttpRouteHandler, MobilePushDispatcher, MobilePushStore,
    MobilePushStoreError, PushPrivacyMode, PushProvider, RegisterMobilePushDeviceInput,
};
use serde::Deserialize;
use serde_json::json;

const PUSH_DEVICES_PATH: &str = "/api/v1/mobile/push/devices";
const PUSH_REGISTER_PATH: &str = "/api/v1/mobile/push/register";
const PUSH_UNREGISTER_PATH: &str = "/api/v1/mobile/push/unregister";
const PUSH_TEST_PATH: &str = "/api/v1/mobile/push/test";

#[cfg(test)]
#[path = "mobile_push_http_adapter_tests.rs"]
mod tests;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterBody {
    device_id: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    platform: String,
    provider: String,
    token: String,
    #[serde(default)]
    webhook_secret: Option<String>,
    #[serde(default)]
    privacy_mode: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnregisterBody {
    device_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestPushBody {
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
}

/// Gateway 移动端推送 HTTP 路由适配器。
pub(crate) struct MobilePushHttpAdapter {
    store: Arc<MobilePushStore>,
    dispatcher: Arc<MobilePushDispatcher>,
}

impl MobilePushHttpAdapter {
    /// 以共享设备存储与分发器构造适配器。
    #[must_use]
    pub(crate) fn new(store: Arc<MobilePushStore>, dispatcher: Arc<MobilePushDispatcher>) -> Self {
        Self { store, dispatcher }
    }

    fn route(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        identity: Option<&GatewayIdentity>,
    ) -> Option<GatewayHttpResponse> {
        let is_push_route = matches!(
            path,
            PUSH_DEVICES_PATH | PUSH_REGISTER_PATH | PUSH_UNREGISTER_PATH | PUSH_TEST_PATH
        );
        if !is_push_route {
            return None;
        }
        let Some(identity) = identity else {
            return Some(GatewayHttpResponse::error(
                401,
                "unauthorized",
                "缺少有效的 Gateway 认证凭据",
                None,
            ));
        };
        let actor_key_id = match identity {
            GatewayIdentity::SuperAdmin => None,
            GatewayIdentity::Key { id, .. } => Some(id.as_str()),
        };

        let response = match (method, path) {
            ("GET", PUSH_DEVICES_PATH) => self.handle_list_devices(actor_key_id),
            ("POST", PUSH_REGISTER_PATH) => self.handle_register(body, actor_key_id),
            ("POST", PUSH_UNREGISTER_PATH) => self.handle_unregister(body, actor_key_id),
            ("POST", PUSH_TEST_PATH) => self.handle_test_push(body, actor_key_id),
            _ => GatewayHttpResponse::error(405, "method_not_allowed", "不支持的 HTTP 方法", None),
        };
        Some(response)
    }

    fn handle_list_devices(&self, actor_key_id: Option<&str>) -> GatewayHttpResponse {
        let devices = self.store.list_summaries(actor_key_id);
        GatewayHttpResponse::json(
            200,
            &json!({
                "devices": devices,
                "pushEnabled": self.dispatcher.enabled(),
                "defaultPrivacyMode": self.dispatcher.default_privacy_mode().as_str(),
            }),
        )
    }

    fn handle_register(&self, body: &[u8], actor_key_id: Option<&str>) -> GatewayHttpResponse {
        let parsed: RegisterBody = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return GatewayHttpResponse::error(
                    400,
                    "invalid_json",
                    &format!("注册请求 JSON 解析失败：{error}"),
                    None,
                );
            }
        };
        let RegisterBody {
            device_id,
            device_name,
            platform,
            provider: raw_provider,
            token,
            webhook_secret,
            privacy_mode: raw_privacy,
        } = parsed;
        let Some(provider) = PushProvider::parse(&raw_provider) else {
            return GatewayHttpResponse::error(
                400,
                "unsupported_provider",
                "provider 必须为 apns、fcm、unifiedpush 或 webhook",
                None,
            );
        };
        let privacy_mode = match raw_privacy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match PushPrivacyMode::parse(raw) {
                Some(mode) => Some(mode),
                None => {
                    return GatewayHttpResponse::error(
                        400,
                        "invalid_privacy_mode",
                        "privacyMode 必须为 redacted 或 summary",
                        None,
                    );
                }
            },
            None => None,
        };

        let input = RegisterMobilePushDeviceInput {
            device_id,
            device_name,
            platform,
            provider,
            token,
            webhook_secret,
            privacy_mode,
        };
        match self.store.register(input, actor_key_id) {
            Ok(device) => GatewayHttpResponse::json(200, &json!({ "device": device })),
            Err(error) => map_store_error(error),
        }
    }

    fn handle_unregister(&self, body: &[u8], actor_key_id: Option<&str>) -> GatewayHttpResponse {
        let parsed: UnregisterBody = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return GatewayHttpResponse::error(
                    400,
                    "invalid_json",
                    &format!("注销请求 JSON 解析失败：{error}"),
                    None,
                );
            }
        };
        let target_id = parsed.device_id.trim().to_owned();
        match self.store.unregister(&target_id, actor_key_id) {
            Ok(()) => GatewayHttpResponse::json(
                200,
                &json!({
                    "removed": true,
                    "deviceId": target_id,
                }),
            ),
            Err(error) => map_store_error(error),
        }
    }

    fn handle_test_push(&self, body: &[u8], actor_key_id: Option<&str>) -> GatewayHttpResponse {
        let parsed: TestPushBody = if body.is_empty() {
            TestPushBody {
                device_id: None,
                title: None,
                body: None,
            }
        } else {
            match serde_json::from_slice(body) {
                Ok(value) => value,
                Err(error) => {
                    return GatewayHttpResponse::error(
                        400,
                        "invalid_json",
                        &format!("测试推送 JSON 解析失败：{error}"),
                        None,
                    );
                }
            }
        };

        let devices = match self
            .store
            .list_devices_for_actor(actor_key_id, parsed.device_id.as_deref())
        {
            Ok(list) => list,
            Err(error) => return map_store_error(error),
        };
        let (notice_id, results) = self.dispatcher.send_test_push(
            &devices,
            parsed.title.as_deref(),
            parsed.body.as_deref(),
        );
        GatewayHttpResponse::json(
            200,
            &json!({
                "noticeId": notice_id,
                "results": results,
            }),
        )
    }
}

impl GatewayHttpRouteHandler for MobilePushHttpAdapter {
    fn handle_request(
        &self,
        method: &str,
        path: &str,
        _query: Option<&str>,
        body: &[u8],
    ) -> Option<GatewayHttpResponse> {
        self.route(method, path, body, None)
    }

    fn handle_request_as(
        &self,
        method: &str,
        path: &str,
        _query: Option<&str>,
        body: &[u8],
        identity: Option<&GatewayIdentity>,
        _peer: Option<&str>,
    ) -> Option<GatewayHttpResponse> {
        self.route(method, path, body, identity)
    }
}

fn map_store_error(error: MobilePushStoreError) -> GatewayHttpResponse {
    match error {
        MobilePushStoreError::InvalidInput(message) => {
            GatewayHttpResponse::error(400, "invalid_request", &message, None)
        }
        MobilePushStoreError::Forbidden(message) => {
            GatewayHttpResponse::error(403, "forbidden", &message, None)
        }
        MobilePushStoreError::NotFound(message) => {
            GatewayHttpResponse::error(404, "device_not_found", &message, None)
        }
        MobilePushStoreError::LimitExceeded(message) => {
            GatewayHttpResponse::error(409, "device_limit_exceeded", &message, None)
        }
        MobilePushStoreError::Storage(detail) => {
            axon_logger::warning(&format!("[mobile-push] 设备存储内部错误：{detail}"));
            GatewayHttpResponse::error(500, "push_store_error", "推送设备存储内部错误", None)
        }
    }
}

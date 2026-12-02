//! Gateway `/api/v1/mobile/push/*` 移动端系统推送管理客户端。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

const PUSH_TIMEOUT: Duration = Duration::from_secs(10);

/// 注册或更新推送设备的请求体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushRegisterRequest {
    /// 客户端生成的稳定设备 ID。
    pub device_id: String,
    /// 设备显示名称。
    pub device_name: String,
    /// 平台标识（如 `ios`、`ipados`、`android`、`webhook`）。
    pub platform: String,
    /// 通道类型：`apns`、`fcm`、`unifiedpush` 或 `webhook`。
    pub provider: String,
    /// 推送令牌或回调端点 URL。
    pub token: String,
    /// 可选 Webhook HMAC-SHA256 签名密钥。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
    /// 可选设备隐私模式覆盖（`redacted` 或 `summary`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_mode: Option<String>,
}

/// 脱敏推送设备摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushDeviceSummary {
    /// 设备稳定 ID。
    pub device_id: String,
    /// 设备展示名称。
    pub device_name: String,
    /// 平台标识。
    pub platform: String,
    /// 推送通道。
    pub provider: String,
    /// 脱敏令牌或端点预览。
    pub token_preview: String,
    /// 是否设置了 Webhook 签名密钥。
    pub has_webhook_secret: bool,
    /// 可选设备隐私模式覆盖。
    #[serde(default)]
    pub privacy_mode: Option<String>,
    /// 归属 Key ID。
    #[serde(default)]
    pub owner_key_id: Option<String>,
    /// 首次注册时间戳（毫秒）。
    pub registered_at_ms: u64,
    /// 最近更新时间戳（毫秒）。
    pub updated_at_ms: u64,
}

/// `GET /api/v1/mobile/push/devices` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushDevicesResponse {
    /// 已登记设备摘要列表。
    pub devices: Vec<MobilePushDeviceSummary>,
    /// 服务端全局推送开关状态。
    pub push_enabled: bool,
    /// 服务端全局默认隐私模式。
    pub default_privacy_mode: String,
}

/// `POST /api/v1/mobile/push/unregister` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushUnregisterResponse {
    /// 是否已注销。
    pub removed: bool,
    /// 已注销设备 ID。
    pub device_id: String,
}

/// 单设备测试推送回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushTestResult {
    /// 设备 ID。
    pub device_id: String,
    /// 推送通道。
    pub provider: String,
    /// 是否投递成功。
    pub ok: bool,
    /// 下游 HTTP 状态码。
    #[serde(default)]
    pub status: Option<u16>,
    /// 失败原因。
    #[serde(default)]
    pub error: Option<String>,
}

/// `POST /api/v1/mobile/push/test` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushTestResponse {
    /// 本次测试通知 ID。
    pub notice_id: String,
    /// 各设备投递明细。
    pub results: Vec<MobilePushTestResult>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterEnvelope {
    device: MobilePushDeviceSummary,
}

fn send_push_request(
    method_post: bool,
    base_url: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> Result<(u16, String), String> {
    let url = format!("{}{path}", base_url.trim().trim_end_matches('/'));
    let bearer = token.map(str::trim).filter(|val| !val.is_empty());
    let transport = crate::transport::active_transport();
    let result = if method_post {
        transport.post_json(&url, bearer, body.unwrap_or("{}"), PUSH_TIMEOUT)
    } else {
        transport.get(&url, bearer, PUSH_TIMEOUT)
    };
    result.map_err(|error| {
        let message = match error {
            crate::transport::TransportError::Timeout { message, .. }
            | crate::transport::TransportError::Unreachable { message, .. }
            | crate::transport::TransportError::BodyRead { message } => message,
        };
        format!("请求推送网关失败：{message}")
    })
}

fn decode_ok_json<T: serde::de::DeserializeOwned>(status: u16, body: &str) -> Result<T, String> {
    if !(200..300).contains(&status) {
        return Err(format!("推送网关返回状态码 {status}：{body}"));
    }
    serde_json::from_str(body).map_err(|error| format!("解析推送网关响应失败：{error}"))
}

/// 向指定网关地址注册或更新推送设备。
///
/// # Errors
///
/// 网络错误、非 2xx 状态码或响应 JSON 无效时返回中文错误。
pub fn register_push_device(
    base_url: &str,
    token: Option<&str>,
    request: &MobilePushRegisterRequest,
) -> Result<MobilePushDeviceSummary, String> {
    let payload = serde_json::to_string(request).map_err(|error| error.to_string())?;
    let (status, body) = send_push_request(
        true,
        base_url,
        "/api/v1/mobile/push/register",
        token,
        Some(&payload),
    )?;
    let envelope: RegisterEnvelope = decode_ok_json(status, &body)?;
    Ok(envelope.device)
}

/// 从指定网关地址注销推送设备。
///
/// # Errors
///
/// 网络错误、非 2xx 状态码或响应 JSON 无效时返回中文错误。
pub fn unregister_push_device(
    base_url: &str,
    token: Option<&str>,
    device_id: &str,
) -> Result<MobilePushUnregisterResponse, String> {
    let payload = json!({ "deviceId": device_id }).to_string();
    let (status, body) = send_push_request(
        true,
        base_url,
        "/api/v1/mobile/push/unregister",
        token,
        Some(&payload),
    )?;
    decode_ok_json(status, &body)
}

/// 查询当前身份在网关可见的脱敏推送设备清单。
///
/// # Errors
///
/// 网络错误、非 2xx 状态码或响应 JSON 无效时返回中文错误。
pub fn list_push_devices(
    base_url: &str,
    token: Option<&str>,
) -> Result<MobilePushDevicesResponse, String> {
    let (status, body) =
        send_push_request(false, base_url, "/api/v1/mobile/push/devices", token, None)?;
    decode_ok_json(status, &body)
}

/// 向指定设备（或当前 Key 名下全部设备）发送一次连通性测试推送。
///
/// # Errors
///
/// 网络错误、非 2xx 状态码或响应 JSON 无效时返回中文错误。
pub fn send_test_push(
    base_url: &str,
    token: Option<&str>,
    device_id: Option<&str>,
    title: Option<&str>,
    body_text: Option<&str>,
) -> Result<MobilePushTestResponse, String> {
    let payload = json!({
        "deviceId": device_id,
        "title": title,
        "body": body_text,
    })
    .to_string();
    let (status, body) = send_push_request(
        true,
        base_url,
        "/api/v1/mobile/push/test",
        token,
        Some(&payload),
    )?;
    decode_ok_json(status, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::thread;

    fn read_http_request(stream: &mut TcpStream) -> String {
        let mut data = Vec::new();
        let mut chunk = [0_u8; 1024];
        let mut header_end = None;
        let mut expected_total = None;

        loop {
            let n = stream.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..n]);
            if header_end.is_none()
                && let Some(pos) = data.windows(4).position(|win| win == b"\r\n\r\n")
            {
                let end = pos + 4;
                header_end = Some(end);
                let headers_str = String::from_utf8_lossy(&data[..end]);
                let content_len = headers_str
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            val.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                expected_total = Some(end + content_len);
            }
            if let Some(total) = expected_total
                && data.len() >= total
            {
                break;
            }
        }
        String::from_utf8_lossy(&data).into_owned()
    }

    #[test]
    fn lists_and_registers_push_devices_against_gateway_http() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                assert!(req.contains("Bearer test-key-secret"));
                let body = if idx == 0 {
                    assert!(req.starts_with("POST /api/v1/mobile/push/register "));
                    json!({
                        "device": {
                            "deviceId": "ios-1",
                            "deviceName": "iPad",
                            "platform": "ipados",
                            "provider": "apns",
                            "tokenPreview": "abcd...1234",
                            "hasWebhookSecret": false,
                            "privacyMode": "redacted",
                            "ownerKeyId": "k1",
                            "registeredAtMs": 1,
                            "updatedAtMs": 1
                        }
                    })
                    .to_string()
                } else {
                    assert!(req.starts_with("GET /api/v1/mobile/push/devices "));
                    json!({
                        "devices": [],
                        "pushEnabled": true,
                        "defaultPrivacyMode": "redacted"
                    })
                    .to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            }
        });

        let base = format!("http://{addr}");
        let registered = register_push_device(
            &base,
            Some("test-key-secret"),
            &MobilePushRegisterRequest {
                device_id: "ios-1".to_owned(),
                device_name: "iPad".to_owned(),
                platform: "ipados".to_owned(),
                provider: "apns".to_owned(),
                token: "apns-tok".to_owned(),
                webhook_secret: None,
                privacy_mode: Some("redacted".to_owned()),
            },
        )
        .unwrap();
        assert_eq!(registered.device_id, "ios-1");

        let listed = list_push_devices(&base, Some("test-key-secret")).unwrap();
        assert!(listed.push_enabled);
        handle.join().unwrap();
    }
}

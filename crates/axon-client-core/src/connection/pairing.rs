//! 移动端/跨端二维码解析、一次性配对兑换与自动建档。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axon_tunnel_protocol::{TunnelPairingInfo, decode_public_key_b64, verify_fingerprint};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::endpoint::{self, CloudAddress};
use super::multi_probe::{dedup_normalized, probe_candidates_within};
use super::probe::{Deadline, ProbeFailure, classify_transport_failure};
use super::profile::{CredentialSource, EndpointSpec};
use super::runtime;
use super::secret_store::{self, PendingCredential, SecretStoreStatus};
use super::views::{self, ConnectionSnapshot};
use crate::transport::{
    GatewayTransport as _, TransportError, TunnelClientConfig, TunnelTransport,
};

/// 标准配对二维码 URI 前缀。
pub const PAIRING_URI_PREFIX: &str = "axon://pair/v1?payload=";
/// 默认配对兑换总预算。
const PAIRING_BUDGET: Duration = Duration::from_millis(6_000);
const PAIR_REDEEM_PATH: &str = "/gateway/v1/pair/redeem";
const PAIR_TOKEN_PREFIX: &str = "axon_pair_";

/// 解析后的二维码配对载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingQrPayload {
    /// 配对协议版本（当前固定为 1）。
    pub v: u32,
    /// 可选主机名称。
    #[serde(default)]
    pub name: Option<String>,
    /// 候选网关 HTTP 地址列表（如局域网 IP + 公网域名）。
    #[serde(default)]
    pub endpoints: Vec<String>,
    /// 一次性配对明文 Token。
    pub pair_token: String,
    /// 过期时间（Unix 毫秒）。
    pub expires_at_ms: u64,
    /// 可选的零配置内网穿透接入信息（Noise_IK 公钥/指纹与中继地址）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<TunnelPairingInfo>,
}

/// 兑换并探测后的连接结果（凭据被包装在 [`PendingCredential`] 内）。
pub struct RedeemedPairing {
    /// 建议使用的档案名称。
    pub profile_label: String,
    /// 实际连通并胜出的主 HTTP 根地址。
    pub http_base: String,
    /// 校正后的 WebSocket 根地址。
    pub ws_base: String,
    /// 规范化后的全部候选 HTTP 地址列表。
    pub candidate_http_bases: Vec<String>,
    /// 签发出的受限普通 Key 明文（自动清零封装）。
    pub credential: PendingCredential,
    /// 通过穿透渠道兑换并核验后需要落盘的穿透参数。
    pub tunnel: Option<TunnelPairingInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedeemKeyResponse {
    plaintext: String,
}

/// 解析配对二维码内容（支持 `axon://pair/v1?payload=...` 或原始 JSON）。
///
/// # Errors
///
/// 二维码格式无效、版本不支持、Token 前缀不合法、候选地址全部无效或已过期时返回中文原因。
pub fn parse_pairing_qr(raw: &str) -> Result<PairingQrPayload, String> {
    parse_pairing_qr_at(raw, unix_now_ms())
}

/// 按给定当前毫秒时间戳解析配对二维码载荷，便于精确验证过期边界。
///
/// # Errors
///
/// 格式、字段或过期时间校验失败时返回中文原因。
pub fn parse_pairing_qr_at(raw: &str, now_ms: u64) -> Result<PairingQrPayload, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("配对二维码内容为空".to_owned());
    }
    let json_text = if let Some(encoded) = trimmed.strip_prefix(PAIRING_URI_PREFIX) {
        let encoded_clean = encoded.split('&').next().unwrap_or(encoded).trim();
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded_clean)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(encoded_clean))
            .map_err(|_| "配对二维码编码格式无效".to_owned())?;
        String::from_utf8(bytes).map_err(|_| "配对二维码编码不是合法 UTF-8".to_owned())?
    } else if trimmed.starts_with('{') {
        trimmed.to_owned()
    } else {
        return Err("不支持的配对二维码格式，请扫描 Axon 提供的配对二维码".to_owned());
    };

    let payload: PairingQrPayload = serde_json::from_str(&json_text)
        .map_err(|error| format!("配对二维码内容无法解析：{error}"))?;
    if payload.v != 1 {
        return Err(format!("不支持的配对二维码版本：{}", payload.v));
    }
    if !payload.pair_token.trim().starts_with(PAIR_TOKEN_PREFIX) {
        return Err("配对二维码缺少合法的配对 Token".to_owned());
    }
    let valid_endpoints = dedup_normalized(&payload.endpoints);
    let validated_tunnel = match payload.tunnel {
        Some(tunnel) => Some(validate_tunnel_pairing_info(tunnel)?),
        None => None,
    };
    if valid_endpoints.is_empty() && validated_tunnel.is_none() {
        return Err("配对二维码缺少可用的网关候选地址或穿透配置".to_owned());
    }
    if payload.expires_at_ms <= now_ms {
        return Err("配对二维码已过期，请在主机端重新生成".to_owned());
    }
    Ok(PairingQrPayload {
        v: payload.v,
        name: payload
            .name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty()),
        endpoints: valid_endpoints
            .into_iter()
            .map(|addr| addr.http_base)
            .collect(),
        pair_token: payload.pair_token.trim().to_owned(),
        expires_at_ms: payload.expires_at_ms,
        tunnel: validated_tunnel,
    })
}

fn validate_tunnel_pairing_info(info: TunnelPairingInfo) -> Result<TunnelPairingInfo, String> {
    let relay_urls: Vec<String> = info
        .relay_urls
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if relay_urls.is_empty() {
        return Err("配对二维码中的穿透中继地址列表为空".to_owned());
    }
    let host_public_key = info.host_public_key.trim().to_owned();
    let fingerprint = info.fingerprint.trim().to_owned();
    let pub_bytes = decode_public_key_b64(&host_public_key)
        .map_err(|_| "配对二维码中的穿透宿主公钥格式非法".to_owned())?;
    if verify_fingerprint(&pub_bytes, &fingerprint).is_err() {
        return Err("配对二维码中的穿透公钥与指纹不一致".to_owned());
    }
    let node_id = if info.node_id.trim().is_empty() {
        axon_tunnel_protocol::node_id_of_public_key(&pub_bytes)
    } else {
        info.node_id.trim().to_owned()
    };
    Ok(TunnelPairingInfo {
        relay_urls,
        node_id,
        host_public_key,
        fingerprint,
    })
}

/// 按多候选回退策略向主机兑换受限普通 Key，直连失败或未提供直连地址时自动回落零配置穿透。
///
/// # Errors
///
/// 配对 Token 被拒、TLS / TOFU 校验失败或所有直连与穿透通道均不可达时返回中文原因。
pub fn redeem_pairing_qr(
    payload: &PairingQrPayload,
    device_name: Option<&str>,
    budget: Duration,
) -> Result<RedeemedPairing, String> {
    let candidates = dedup_normalized(&payload.endpoints);
    if candidates.is_empty() && payload.tunnel.is_none() {
        return Err("配对二维码缺少可用的网关候选地址".to_owned());
    }
    let candidate_http_bases: Vec<String> = candidates
        .iter()
        .map(|item| item.http_base.clone())
        .collect();
    let profile_label = payload
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("远程主机")
        .to_owned();

    let deadline = Deadline::after(budget);
    if !candidates.is_empty() {
        match redeem_and_probe_direct(
            &candidates,
            &candidate_http_bases,
            &payload.pair_token,
            device_name,
            &profile_label,
            deadline,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(direct_err) => {
                if let Some(tunnel) = payload.tunnel.as_ref() {
                    return redeem_via_tunnel(
                        tunnel,
                        &payload.pair_token,
                        device_name,
                        &profile_label,
                        candidate_http_bases,
                        deadline.remaining().unwrap_or(budget),
                    );
                }
                return Err(direct_err);
            }
        }
    }

    if let Some(tunnel) = payload.tunnel.as_ref() {
        return redeem_via_tunnel(
            tunnel,
            &payload.pair_token,
            device_name,
            &profile_label,
            candidate_http_bases,
            budget,
        );
    }
    Err("配对二维码缺少可用的网关候选地址".to_owned())
}

fn redeem_and_probe_direct(
    candidates: &[CloudAddress],
    candidate_http_bases: &[String],
    pair_token: &str,
    device_name: Option<&str>,
    profile_label: &str,
    deadline: Deadline,
) -> Result<RedeemedPairing, String> {
    let redeemed = redeem_across_candidates(candidates, pair_token, device_name, deadline)?;
    let probe_outcome =
        probe_candidates_within(candidate_http_bases, Some(redeemed.1.expose()), deadline);
    let (http_base, ws_base) = if let Some(winner) = probe_outcome.winner {
        (winner.http_base, winner.ws_base)
    } else if let Some(failure) = probe_outcome.failure {
        return Err(failure.message());
    } else {
        (redeemed.0.http_base, redeemed.0.ws_base)
    };
    Ok(RedeemedPairing {
        profile_label: profile_label.to_owned(),
        http_base,
        ws_base,
        candidate_http_bases: candidate_http_bases.to_vec(),
        credential: redeemed.1,
        tunnel: None,
    })
}

fn redeem_via_tunnel(
    tunnel: &TunnelPairingInfo,
    pair_token: &str,
    device_name: Option<&str>,
    profile_label: &str,
    lan_candidates: Vec<String>,
    budget: Duration,
) -> Result<RedeemedPairing, String> {
    let validated = validate_tunnel_pairing_info(tunnel.clone())?;
    let mut body = serde_json::json!({ "pairToken": pair_token });
    if let Some(device) = device_name.map(str::trim).filter(|value| !value.is_empty()) {
        body["deviceName"] = serde_json::Value::String(device.to_owned());
    }
    let body_json = body.to_string();
    let client = TunnelTransport::new(TunnelClientConfig {
        host_public_key: validated.host_public_key.clone(),
        host_fingerprint: validated.fingerprint.clone(),
        relay_urls: validated.relay_urls.clone(),
        p2p_enabled: true,
        udp_reflect_addr: None,
    });
    let base = format!("{}{}", endpoint::TUNNEL_SCHEME_PREFIX, validated.node_id);
    let redeem_url = format!("{base}{PAIR_REDEEM_PATH}");
    let redeem_budget = budget.max(Duration::from_secs(3));
    let (status, text) = client
        .post_json(&redeem_url, None, &body_json, redeem_budget)
        .map_err(|e| match e {
            TransportError::Timeout { message, .. }
            | TransportError::Unreachable { message, .. }
            | TransportError::BodyRead { message } => message,
        })?;
    if status == 401 || status == 403 {
        return Err("配对码无效、已过期或已被使用，请重新扫码".to_owned());
    }
    if status != 200 {
        return Err(format!("穿透配对接口返回状态码 {status}"));
    }
    let parsed: RedeemKeyResponse =
        serde_json::from_str(&text).map_err(|e| format!("配对回执无法识别：{e}"))?;
    let pending = PendingCredential::new(parsed.plaintext);
    if pending.is_empty() {
        return Err("网关返回了空的普通 Key".to_owned());
    }

    let meta_url = format!("{base}/api/v1/meta");
    let (meta_status, _) = client
        .get(&meta_url, Some(pending.expose()), redeem_budget)
        .map_err(|e| match e {
            TransportError::Timeout { message, .. }
            | TransportError::Unreachable { message, .. }
            | TransportError::BodyRead { message } => message,
        })?;
    if meta_status != 200 {
        return Err(format!(
            "穿透配对已签发凭据，但校验网关接口失败（HTTP {meta_status}）"
        ));
    }

    Ok(RedeemedPairing {
        profile_label: profile_label.to_owned(),
        http_base: base.clone(),
        ws_base: base,
        candidate_http_bases: lan_candidates,
        credential: pending,
        tunnel: Some(validated),
    })
}

fn redeem_across_candidates(
    candidates: &[CloudAddress],
    pair_token: &str,
    device_name: Option<&str>,
    deadline: Deadline,
) -> Result<(CloudAddress, PendingCredential), String> {
    let mut body = serde_json::json!({ "pairToken": pair_token });
    if let Some(device) = device_name.map(str::trim).filter(|value| !value.is_empty()) {
        body["deviceName"] = serde_json::Value::String(device.to_owned());
    }
    let body_bytes =
        serde_json::to_vec(&body).map_err(|error| format!("构造配对请求失败：{error}"))?;

    let mut cert_failure: Option<ProbeFailure> = None;
    let mut last_unreachable: Option<ProbeFailure> = None;

    for (idx, addr) in candidates.iter().enumerate() {
        let Some(remaining) = deadline.remaining() else {
            break;
        };
        let slots = u32::try_from(candidates.len() - idx).unwrap_or(1).max(1);
        let slot_timeout = (remaining / slots).max(Duration::from_millis(300));
        let url = format!("{}{PAIR_REDEEM_PATH}", addr.http_base.trim_end_matches('/'));
        match endpoint::http_agent(slot_timeout)
            .post(&url)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .send(&body_bytes)
        {
            Ok(response) => {
                let status = response.status().as_u16();
                let text = response.into_body().read_to_string().unwrap_or_default();
                if status == 200 {
                    let parsed: RedeemKeyResponse = serde_json::from_str(&text)
                        .map_err(|error| format!("配对回执无法识别：{error}"))?;
                    let pending = PendingCredential::new(parsed.plaintext);
                    if pending.is_empty() {
                        return Err("网关返回了空的普通 Key".to_owned());
                    }
                    return Ok((addr.clone(), pending));
                }
                if status == 401 || status == 403 {
                    return Err("配对码无效、已过期或已被使用，请重新扫码".to_owned());
                }
                last_unreachable = Some(ProbeFailure::Unreachable(format!(
                    "配对接口返回状态码 {status}"
                )));
            }
            Err(error) => {
                let classified = classify_transport_failure(&error);
                if matches!(classified, ProbeFailure::CertificateInvalid(_)) {
                    cert_failure.get_or_insert(classified);
                } else {
                    last_unreachable.get_or_insert(classified);
                }
            }
        }
    }

    if let Some(failure) = cert_failure.or(last_unreachable) {
        return Err(failure.message());
    }
    Err("配对请求超时：所有候选地址均不可达".to_owned())
}

/// 扫描二维码并完成兑换、凭据库安全落盘与多候选云端建档。
///
/// # Errors
///
/// 二维码解析失败、兑换失败或凭据库/状态文件写入失败时返回中文原因。
pub fn connection_pair_from_qr(
    qr_raw: &str,
    device_name: Option<&str>,
    profile_label: Option<&str>,
) -> Result<ConnectionSnapshot, String> {
    let payload = parse_pairing_qr(qr_raw)?;
    let redeemed = redeem_pairing_qr(&payload, device_name, PAIRING_BUDGET)?;

    let label = profile_label
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&redeemed.profile_label)
        .to_owned();

    let (credential, session_secret) = match secret_store::status() {
        SecretStoreStatus::Available => {
            let key_id = uuid::Uuid::new_v4().to_string();
            redeemed.credential.persist(&key_id)?;
            (CredentialSource::Keychain { key_id }, None)
        }
        SecretStoreStatus::Unavailable { .. } => {
            let secret = redeemed.credential.expose().to_owned();
            (CredentialSource::SessionOnly, Some(secret))
        }
    };

    let http_base = redeemed.http_base;
    let ws_base = redeemed.ws_base;
    let candidates = redeemed.candidate_http_bases;
    let tunnel = redeemed.tunnel;
    runtime().update_document(|document| {
        let profile_id = if let Some(tunnel_info) = tunnel.clone() {
            document.upsert_tunnel_profile(
                &label,
                EndpointSpec::tunnel(
                    tunnel_info.host_public_key,
                    tunnel_info.fingerprint,
                    tunnel_info.relay_urls,
                    candidates.clone(),
                    true,
                    None,
                ),
                credential.clone(),
            )
        } else {
            document.upsert_cloud_profile_with_candidates(
                &label,
                &http_base,
                &ws_base,
                candidates.clone(),
                credential.clone(),
            )
        };
        document.client.last_profile_id = Some(profile_id);
        Ok(())
    })?;
    crate::transport::clear_cached_tunnel_client();
    if let Some(secret) = session_secret {
        runtime().set_session_secret(Some(secret));
    }
    let _ = runtime().complete_onboarding();
    Ok(views::snapshot())
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::thread;

    use crate::connection::secret_store::SecretStorePort;

    struct MemorySecretStore(Mutex<HashMap<String, String>>);

    impl MemorySecretStore {
        fn new() -> Self {
            Self(Mutex::new(HashMap::new()))
        }
    }

    impl SecretStorePort for MemorySecretStore {
        fn status(&self) -> SecretStoreStatus {
            SecretStoreStatus::Available
        }

        fn store(&self, key_id: &str, secret: &str) -> Result<(), String> {
            self.0
                .lock()
                .expect("secret lock")
                .insert(key_id.to_owned(), secret.to_owned());
            Ok(())
        }

        fn load(&self, key: &str) -> Result<Option<String>, String> {
            Ok(self.0.lock().expect("secret lock").get(key).cloned())
        }

        fn delete(&self, key: &str) -> Result<(), String> {
            self.0.lock().expect("secret lock").remove(key);
            Ok(())
        }
    }

    #[test]
    fn parses_pairing_uri_and_rejects_expired_or_invalid_tokens() {
        let json = serde_json::json!({
            "v": 1,
            "name": "Home PC",
            "endpoints": ["http://192.168.1.20:3143", "https://axon.example.com", "http://192.168.1.20:3143"],
            "pairToken": "axon_pair_id1_secret",
            "expiresAtMs": 2000
        });
        let encoded =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.to_string().as_bytes());
        let uri = format!("{PAIRING_URI_PREFIX}{encoded}");

        let parsed = parse_pairing_qr_at(&uri, 1000).expect("合法配对 URI 应可解析");
        assert_eq!(parsed.name.as_deref(), Some("Home PC"));
        assert_eq!(
            parsed.endpoints,
            vec![
                "http://192.168.1.20:3143".to_owned(),
                "https://axon.example.com".to_owned()
            ]
        );

        let expired = parse_pairing_qr_at(&uri, 2000).expect_err("过期必须拒绝");
        assert!(expired.contains("过期"), "{expired}");

        let bad_ver = parse_pairing_qr_at(
            r#"{"v":2,"endpoints":["http://127.0.0.1:3143"],"pairToken":"axon_pair_a_b","expiresAtMs":9999}"#,
            1,
        )
        .expect_err("不支持的版本必须拒绝");
        assert!(bad_ver.contains("版本"), "{bad_ver}");

        let bad_token = parse_pairing_qr_at(
            r#"{"v":1,"endpoints":["http://127.0.0.1:3143"],"pairToken":"sk-not-pair","expiresAtMs":9999}"#,
            1,
        )
        .expect_err("非法前缀必须拒绝");
        assert!(bad_token.contains("Token"), "{bad_token}");
    }

    #[test]
    fn redeem_falls_back_across_candidates_and_saves_to_secret_store() {
        let store = MemorySecretStore::new();

        let dead_listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试端口");
        let dead_url = format!("http://{}", dead_listener.local_addr().expect("地址"));
        drop(dead_listener);

        let live_listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试端口");
        let live_addr = live_listener.local_addr().expect("地址");
        let live_url = format!("http://{live_addr}");
        thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = live_listener.accept() else {
                    break;
                };
                let mut buf = [0_u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let resp = if first_line.contains(PAIR_REDEEM_PATH) {
                    let body = r#"{"id":"key-1","label":"axon-app-Phone","plaintext":"axon_key_key-1_redeemed","createdAtMs":100}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else if first_line.contains("/api/v1/meta") {
                    let body = r#"{"protocolVersion":1,"capabilities":{"files":true,"dirs":true,"attachments":true,"config":true,"secrets":true,"providers":true,"mcp":true,"skills":true,"documents":true,"system_status":true,"service_control":false,"terminal":false},"serverTimeMs":1760000000000,"uploadLimitBytes":67108864,"superAdmin":false}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else if first_line.contains("/api/v1/system/status") {
                    let body = format!(
                        r#"{{"serverTimeMs":1760000000020,"buildVersion":"0.0.2","httpPort":{},"webSocketPort":{}}}"#,
                        live_addr.port(),
                        live_addr.port()
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
                        .to_owned()
                };
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let payload = PairingQrPayload {
            v: 1,
            name: Some("Studio".to_owned()),
            endpoints: vec![dead_url, live_url.clone()],
            pair_token: "axon_pair_p1_s1".to_owned(),
            expires_at_ms: unix_now_ms() + 60_000,
            tunnel: None,
        };
        let redeemed = redeem_pairing_qr(&payload, Some("Phone"), Duration::from_secs(5))
            .expect("回退兑换与探活应成功");
        assert_eq!(redeemed.http_base, live_url);
        assert_eq!(redeemed.credential.expose(), "axon_key_key-1_redeemed");
        assert_eq!(redeemed.candidate_http_bases.len(), 2);

        redeemed
            .credential
            .persist_with(&store, "test-profile-key")
            .expect("存入内存 SecretStore");
        assert_eq!(
            store.load("test-profile-key").expect("读取凭据").as_deref(),
            Some("axon_key_key-1_redeemed")
        );
    }

    #[test]
    fn parse_tunnel_pairing_qr_accepts_empty_endpoints_and_rejects_bad_fingerprint() {
        let kp = axon_tunnel_protocol::StaticKeypair::generate().expect("生成密钥对");
        let valid_json = serde_json::json!({
            "v": 1,
            "name": "HomePC",
            "endpoints": [],
            "pairToken": "axon_pair_t1_sec",
            "expiresAtMs": 2_000_000_000_000_u64,
            "tunnel": {
                "relayUrls": ["wss://relay.example.com/relay/v1/ws"],
                "nodeId": kp.node_id(),
                "hostPublicKey": kp.public_key_b64(),
                "fingerprint": kp.fingerprint(),
            }
        })
        .to_string();
        let parsed =
            parse_pairing_qr_at(&valid_json, 1_900_000_000_000).expect("纯穿透载荷应可解析");
        assert!(parsed.endpoints.is_empty());
        assert_eq!(
            parsed.tunnel.as_ref().expect("含 tunnel").fingerprint,
            kp.fingerprint()
        );

        let bad_json = serde_json::json!({
            "v": 1,
            "endpoints": [],
            "pairToken": "axon_pair_t2_sec",
            "expiresAtMs": 2_000_000_000_000_u64,
            "tunnel": {
                "relayUrls": ["wss://relay.example.com/relay/v1/ws"],
                "nodeId": kp.node_id(),
                "hostPublicKey": kp.public_key_b64(),
                "fingerprint": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            }
        })
        .to_string();
        let err =
            parse_pairing_qr_at(&bad_json, 1_900_000_000_000).expect_err("篡改指纹必须被拒绝");
        assert!(err.contains("指纹"), "{err}");
    }
}

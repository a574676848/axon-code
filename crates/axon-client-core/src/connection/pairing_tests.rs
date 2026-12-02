use super::*;
use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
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

fn read_http_request(stream: &mut TcpStream) -> String {
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    let mut header_end = None;
    let mut expected_total = None;

    while let Ok(read_len) = stream.read(&mut chunk) {
        if read_len == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read_len]);
        if header_end.is_none()
            && let Some(pos) = raw.windows(4).position(|win| win == b"\r\n\r\n")
        {
            let head_end = pos + 4;
            header_end = Some(head_end);
            let headers_text = String::from_utf8_lossy(&raw[..head_end]);
            let content_len = headers_text
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            expected_total = Some(head_end + content_len);
        }
        if let Some(total) = expected_total
            && raw.len() >= total
        {
            break;
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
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
fn redeem_falls_back_across_candidates_preserves_tunnel_and_saves_to_secret_store() {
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
            let req = read_http_request(&mut stream);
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
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Write);
        }
    });

    let kp = axon_tunnel_protocol::StaticKeypair::generate().expect("生成密钥对");
    let tunnel = TunnelPairingInfo {
        relay_urls: vec!["wss://relay.example.com/relay/v1/ws".to_owned()],
        node_id: kp.node_id(),
        host_public_key: kp.public_key_b64(),
        fingerprint: kp.fingerprint(),
    };
    let payload = PairingQrPayload {
        v: 1,
        name: Some("Studio".to_owned()),
        endpoints: vec![dead_url, live_url.clone()],
        pair_token: "axon_pair_p1_s1".to_owned(),
        expires_at_ms: unix_now_ms() + 60_000,
        tunnel: Some(tunnel),
    };
    let redeemed = redeem_pairing_qr(&payload, Some("Phone"), Duration::from_secs(5))
        .expect("回退兑换与探活应成功");
    assert_eq!(redeemed.http_base, live_url);
    assert_eq!(redeemed.credential.expose(), "axon_key_key-1_redeemed");
    assert_eq!(redeemed.candidate_http_bases.len(), 2);
    assert!(
        redeemed.tunnel.is_some(),
        "直连配对成功也必须保留二维码内嵌的穿透信息"
    );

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
fn direct_401_rejection_is_terminal_without_falling_back_to_tunnel() {
    let live_listener = TcpListener::bind("127.0.0.1:0").expect("绑定测试端口");
    let live_addr = live_listener.local_addr().expect("地址");
    let live_url = format!("http://{live_addr}");
    thread::spawn(move || {
        if let Ok((mut stream, _)) = live_listener.accept() {
            let _ = read_http_request(&mut stream);
            let body = r#"{"error":"pairing_token_invalid"}"#;
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Write);
        }
    });

    let kp = axon_tunnel_protocol::StaticKeypair::generate().expect("生成密钥对");
    let payload = PairingQrPayload {
        v: 1,
        name: Some("Studio".to_owned()),
        endpoints: vec![live_url],
        pair_token: "axon_pair_bad_token".to_owned(),
        expires_at_ms: unix_now_ms() + 60_000,
        tunnel: Some(TunnelPairingInfo {
            relay_urls: vec!["http://127.0.0.1:1/unreachable-if-called".to_owned()],
            node_id: kp.node_id(),
            host_public_key: kp.public_key_b64(),
            fingerprint: kp.fingerprint(),
        }),
    };
    let err = match redeem_pairing_qr(&payload, Some("Phone"), Duration::from_secs(2)) {
        Ok(_) => panic!("401 被拒应立即终止"),
        Err(message) => message,
    };
    assert!(err.contains("无效") || err.contains("过期"), "{err}");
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
    let parsed = parse_pairing_qr_at(&valid_json, 1_900_000_000_000).expect("纯穿透载荷应可解析");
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
    let err = parse_pairing_qr_at(&bad_json, 1_900_000_000_000).expect_err("篡改指纹必须被拒绝");
    assert!(err.contains("指纹"), "{err}");
}

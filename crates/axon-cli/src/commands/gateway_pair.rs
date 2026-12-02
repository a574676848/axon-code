//! `axon gateway pair`：生成移动端扫码配对的一次性二维码与配对载荷。

use super::*;
use axon_daemon::infrastructure::gateway_auth::{
    DEFAULT_PAIRING_TTL_SECS, GatewayPairingStore, detect_pairing_endpoints,
    encode_pairing_qr_uri_with_tunnel,
};
use axon_tunnel_host::{load_or_create_tunnel_identity, parse_relay_urls};
use qrcode::{QrCode, render::unicode};

/// `axon gateway pair` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct GatewayPairCommand {
    /// 签发出的普通 Key 用途标签前缀；留空按移动端设备名生成。
    #[arg(long)]
    pub label: Option<String>,
    /// 一次性配对码有效期（秒，范围 30..=900）。
    #[arg(long, default_value_t = DEFAULT_PAIRING_TTL_SECS)]
    pub ttl_secs: u64,
    /// 显式追加或覆写供移动端连接的网关 HTTP 根地址（可重复指定）。
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,
    /// 显式附加零配置穿透 Relay 地址（可重复或逗号分隔；留空时读取 remote.tunnel.relay_urls）。
    #[arg(long = "relay")]
    pub relays: Vec<String>,
    /// 二维码内展示的主机名称。
    #[arg(long)]
    pub host_name: Option<String>,
    /// 输出格式；缺省时沿用全局 `--format`。
    #[arg(long, value_enum)]
    pub format: Option<OutputFormat>,
}

pub(super) fn run_pair(
    format: OutputFormat,
    config_path: Option<&Path>,
    command: &GatewayPairCommand,
) -> CliRunResult {
    let resolved_path = match resolved_config_path(config_path) {
        Ok(path) => path,
        Err(error) => return cli_error(error),
    };
    let loaded = match ConfigLoader::load_from_path(&resolved_path) {
        Ok(loaded) => loaded,
        Err(error) => return cli_error(format!("加载配置失败：{error:?}")),
    };
    let root = match crate::runtime_paths::runtime_axon_root_path(&resolved_path) {
        Ok(root) => root,
        Err(error) => return cli_error(error),
    };
    let explicit_relays = parse_relay_urls(&command.relays.join(","));
    let relay_urls = if !explicit_relays.is_empty() {
        explicit_relays
    } else if loaded.config.remote.tunnel.enabled {
        parse_relay_urls(&loaded.config.remote.tunnel.relay_urls)
    } else {
        Vec::new()
    };

    let (tunnel_json, short_fp) = if (loaded.config.remote.tunnel.enabled
        || !command.relays.is_empty())
        && !relay_urls.is_empty()
    {
        let keypair = match load_or_create_tunnel_identity(&root) {
            Ok(kp) => kp,
            Err(error) => return cli_error(format!("初始化隧道宿主身份失败：{error}")),
        };
        let short_fp = keypair.short_fingerprint();
        let value = serde_json::json!({
            "relayUrls": relay_urls,
            "nodeId": keypair.node_id(),
            "hostPublicKey": keypair.public_key_b64(),
            "fingerprint": keypair.fingerprint(),
        });
        (Some(value), Some(short_fp))
    } else {
        (None, None)
    };

    let pairing_store = match GatewayPairingStore::open(&root) {
        Ok(store) => store,
        Err(error) => return cli_error(error.to_string()),
    };
    let session = match pairing_store.create(Some(command.ttl_secs), command.label.as_deref()) {
        Ok(session) => session,
        Err(error) => return cli_error(error.to_string()),
    };
    let http_bind = loaded.config.remote.gateway.http_bind.trim();
    let endpoints = detect_pairing_endpoints(http_bind, &command.endpoints);

    let qr_uri = match encode_pairing_qr_uri_with_tunnel(
        command.host_name.as_deref(),
        &endpoints,
        &session.pair_token,
        session.expires_at_ms,
        tunnel_json.as_ref(),
    ) {
        Ok(uri) => uri,
        Err(error) => return cli_error(error.to_string()),
    };

    match command.format.unwrap_or(format) {
        OutputFormat::Json => {
            let mut body = serde_json::json!({
                "pairId": session.pair_id,
                "pairToken": session.pair_token,
                "expiresAtMs": session.expires_at_ms,
                "endpoints": endpoints,
                "qrUri": qr_uri,
            });
            if let Some(tunnel) = tunnel_json {
                body["tunnel"] = tunnel;
            }
            json_result(&body)
        }
        OutputFormat::Text => {
            let rendered_qr = QrCode::new(qr_uri.as_bytes())
                .map(|code| code.render::<unicode::Dense1x2>().quiet_zone(true).build())
                .unwrap_or_else(|error| format!("二维码渲染失败：{error}"));
            let tunnel_line = match (&tunnel_json, short_fp.as_deref()) {
                (Some(t), Some(fp)) => format!(
                    "\n零配置穿透：已嵌入（短指纹 {}，中继 {}）",
                    fp,
                    t["relayUrls"]
                        .as_array()
                        .map(|items| items
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", "))
                        .unwrap_or_default()
                ),
                _ => String::new(),
            };
            let loopback_hint = if is_loopback_bind(http_bind)
                && command.endpoints.is_empty()
                && tunnel_json.is_none()
            {
                "\n提示：当前 remote.gateway.http_bind 仅监听本机回环。手机局域网扫码需先改为 0.0.0.0:3143 或通过 --endpoint 指定可达地址（或开启穿透后使用 --relay）。\n"
            } else {
                ""
            };
            CliRunResult {
                exit_code: 0,
                stdout: format!(
                    "请使用 Axon 移动端扫描下方一次性配对二维码（有效期 {} 秒，仅可兑换一次）：\n\n{}\n\n候选端点：{}\n配对 URI：{}\n{}{}\n",
                    command.ttl_secs.clamp(30, 900),
                    rendered_qr,
                    endpoints.join(", "),
                    qr_uri,
                    tunnel_line,
                    loopback_hint
                ),
                stderr: String::new(),
            }
        }
    }
}

fn is_loopback_bind(http_bind: &str) -> bool {
    if let Ok(addr) = http_bind.parse::<std::net::SocketAddr>() {
        return addr.ip().is_loopback();
    }
    let host = http_bind
        .split_once(':')
        .map_or(http_bind, |(host, _)| host)
        .trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_pair_json_issues_decodable_qr_uri_and_single_use_token() {
        let dir = axon_test_support::test_temp_path("cli-gateway-pair-json");
        std::fs::create_dir_all(&dir).expect("创建临时根");
        let config_path = dir.join("config.toml");
        std::fs::write(
            &config_path,
            "[remote.gateway]\nhttp_bind = \"0.0.0.0:3143\"\n",
        )
        .expect("写入临时配置");
        let cmd = GatewayPairCommand {
            label: Some("axon-app-test".to_owned()),
            ttl_secs: 180,
            endpoints: vec!["http://192.168.50.10:3143".to_owned()],
            relays: Vec::new(),
            host_name: Some("Workstation".to_owned()),
            format: Some(OutputFormat::Json),
        };
        let result = run_pair(OutputFormat::Json, Some(&config_path), &cmd);
        assert_eq!(result.exit_code, 0, "stderr={}", result.stderr);
        let parsed: serde_json::Value =
            serde_json::from_str(&result.stdout).expect("合法 JSON 回执");
        assert!(parsed["pairId"].as_str().is_some());
        assert!(
            parsed["pairToken"]
                .as_str()
                .is_some_and(|token| token.starts_with("axon_pair_"))
        );
        assert_eq!(
            parsed["endpoints"],
            serde_json::json!(["http://192.168.50.10:3143"])
        );
        assert!(
            parsed["qrUri"]
                .as_str()
                .is_some_and(|uri| uri.starts_with("axon://pair/v1?payload="))
        );
    }

    #[test]
    fn cli_pair_with_relay_embeds_tunnel_identity_into_qr_uri() {
        let dir = axon_test_support::test_temp_path("cli-gateway-pair-relay");
        std::fs::create_dir_all(&dir).expect("创建临时根");
        let config_path = dir.join("config.toml");
        std::fs::write(
            &config_path,
            "[remote.gateway]\nhttp_bind = \"127.0.0.1:3143\"\n",
        )
        .expect("写入临时配置");
        let cmd = GatewayPairCommand {
            label: Some("axon-app-relay".to_owned()),
            ttl_secs: 120,
            endpoints: Vec::new(),
            relays: vec!["wss://relay.example.com/relay/v1/ws".to_owned()],
            host_name: Some("RelayHost".to_owned()),
            format: Some(OutputFormat::Json),
        };
        let result = run_pair(OutputFormat::Json, Some(&config_path), &cmd);
        assert_eq!(result.exit_code, 0, "stderr={}", result.stderr);
        let parsed: serde_json::Value =
            serde_json::from_str(&result.stdout).expect("合法 JSON 回执");
        assert_eq!(
            parsed["tunnel"]["relayUrls"],
            serde_json::json!(["wss://relay.example.com/relay/v1/ws"])
        );
        assert!(
            parsed["tunnel"]["fingerprint"]
                .as_str()
                .is_some_and(|fp| fp.starts_with("sha256:"))
        );
        let uri = parsed["qrUri"].as_str().expect("含 qrUri");
        let encoded = uri
            .strip_prefix(axon_daemon::infrastructure::gateway_auth::PAIRING_URI_PREFIX)
            .expect("标准配对 URI 前缀");
        let raw_bytes = <base64::engine::GeneralPurpose as base64::Engine>::decode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            encoded,
        )
        .expect("base64url 解码");
        let qr_json: serde_json::Value = serde_json::from_slice(&raw_bytes).expect("QR 载荷 JSON");
        assert_eq!(
            qr_json["tunnel"]["relayUrls"],
            serde_json::json!(["wss://relay.example.com/relay/v1/ws"])
        );
        let pub_b64 = qr_json["tunnel"]["hostPublicKey"].as_str().expect("含公钥");
        let fp = qr_json["tunnel"]["fingerprint"].as_str().expect("含指纹");
        let pub_bytes = axon_tunnel_protocol::decode_public_key_b64(pub_b64).expect("合法公钥");
        axon_tunnel_protocol::verify_fingerprint(&pub_bytes, fp).expect("指纹自洽");
    }
}

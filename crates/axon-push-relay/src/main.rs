//! `axon-push-relay` 推送中继服务可执行入口。

use clap::Parser;

use axon_push_relay::{PushRelayConfig, start_push_relay_server};

/// Axon 轻量无状态移动端推送转发中继服务（APNs / FCM v1）。
#[derive(Debug, Parser)]
#[command(
    name = "axon-push-relay",
    version,
    about = "Axon 无状态移动端系统推送转发中继服务"
)]
struct Cli {
    /// HTTP 监听地址。
    #[arg(long, default_value = "0.0.0.0:8444")]
    bind: String,
    /// 承载客户端调用鉴权 Bearer 令牌的环境变量名。
    #[arg(long, default_value = "AXON_PUSH_RELAY_TOKEN")]
    auth_token_env: String,
    /// 显式允许无鉴权启动（仅限本地调试或可信内网，默认拒绝启动）。
    #[arg(long, default_value_t = false)]
    allow_unauthenticated: bool,
    /// 单源 IP 每分钟最大请求数。
    #[arg(long, default_value_t = 120)]
    max_requests_per_minute: usize,
    /// APNs 上游服务地址（生产默认 https://api.push.apple.com）。
    #[arg(long, default_value = "https://api.push.apple.com")]
    apns_endpoint: String,
    /// APNs Topic（通常为 iOS App Bundle ID）。
    #[arg(long, default_value = "com.axoncraft.mobile")]
    apns_topic: String,
    /// 承载 APNs Bearer 凭据令牌的环境变量名。
    #[arg(long, default_value = "AXON_PUSH_APNS_TOKEN")]
    apns_token_env: String,
    /// FCM HTTP v1 上游服务地址（默认 https://fcm.googleapis.com）。
    #[arg(long, default_value = "https://fcm.googleapis.com")]
    fcm_endpoint: String,
    /// Firebase 项目 ID（为空时禁用 FCM）。
    #[arg(long, default_value = "")]
    fcm_project_id: String,
    /// 承载 FCM OAuth2 Bearer 访问令牌的环境变量名。
    #[arg(long, default_value = "AXON_PUSH_FCM_TOKEN")]
    fcm_token_env: String,
}

fn read_nonempty_env(name: &str) -> Option<String> {
    let key = name.trim();
    if key.is_empty() {
        return None;
    }
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let config = PushRelayConfig {
        bind_addr: cli.bind,
        auth_token: read_nonempty_env(&cli.auth_token_env),
        allow_unauthenticated: cli.allow_unauthenticated,
        max_requests_per_minute: cli.max_requests_per_minute,
        apns_endpoint: cli.apns_endpoint,
        apns_topic: cli.apns_topic,
        apns_bearer_token: read_nonempty_env(&cli.apns_token_env),
        fcm_endpoint: cli.fcm_endpoint,
        fcm_project_id: cli.fcm_project_id,
        fcm_bearer_token: read_nonempty_env(&cli.fcm_token_env),
    };

    let relay = match start_push_relay_server(config).await {
        Ok(running) => running,
        Err(error) => {
            eprintln!("axon-push-relay 启动失败：{error}");
            std::process::exit(1);
        }
    };
    println!("axon-push-relay 已启动：HTTP={}", relay.http_addr);
    let _ = tokio::signal::ctrl_c().await;
    relay.shutdown().await;
}

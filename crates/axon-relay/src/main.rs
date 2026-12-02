//! `axon-relay` 中继服务可执行入口。

use clap::Parser;

use axon_relay::{RelayConfig, start_relay_server};

/// Axon 轻量无状态内网穿透中继服务。
#[derive(Debug, Parser)]
#[command(
    name = "axon-relay",
    version,
    about = "Axon 零配置内网穿透无状态中继服务"
)]
struct Cli {
    /// WebSocket / HTTP 监听地址。
    #[arg(long, default_value = "0.0.0.0:8443")]
    bind: String,
    /// 可选 UDP 反射器监听地址（例如 0.0.0.0:3478，空串关闭）。
    #[arg(long, default_value = "")]
    udp_reflect_bind: String,
    /// 单源 IP 最大并发连接数。
    #[arg(long, default_value_t = 64)]
    max_conns_per_ip: usize,
    /// 单宿主最大同时在线会话数。
    #[arg(long, default_value_t = 32)]
    max_sessions_per_host: usize,
    /// 单会话每秒最大允许转发字节数。
    #[arg(long, default_value_t = 8 * 1024 * 1024)]
    max_bytes_per_sec: usize,
    /// 承载可选中继接入令牌的环境变量名。
    #[arg(long, default_value = "")]
    auth_token_env: String,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let auth_token = if cli.auth_token_env.trim().is_empty() {
        None
    } else {
        std::env::var(cli.auth_token_env.trim())
            .ok()
            .filter(|v| !v.is_empty())
    };
    let udp_reflect_bind = if cli.udp_reflect_bind.trim().is_empty() {
        None
    } else {
        Some(cli.udp_reflect_bind.clone())
    };
    let config = RelayConfig {
        bind_addr: cli.bind,
        udp_reflect_bind,
        max_conns_per_ip: cli.max_conns_per_ip,
        max_sessions_per_host: cli.max_sessions_per_host,
        max_bytes_per_sec: cli.max_bytes_per_sec,
        auth_token,
    };
    let relay = match start_relay_server(config).await {
        Ok(running) => running,
        Err(error) => {
            eprintln!("axon-relay 启动失败：{error}");
            std::process::exit(1);
        }
    };
    println!("axon-relay 已启动：WS/HTTP={}", relay.http_addr);
    if let Some(udp) = relay.udp_reflect_addr {
        println!("axon-relay UDP 反射器已启动：UDP={udp}");
    }
    let _ = tokio::signal::ctrl_c().await;
    relay.shutdown().await;
}

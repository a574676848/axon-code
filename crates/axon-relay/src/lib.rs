//! `axon-relay`：轻量无状态内网穿透中继与信令服务端。

pub mod rate_limit;
pub mod router;
pub mod stun_lite;

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::sync::watch;
use tokio::task::JoinHandle;

pub use router::RelayConfig;

/// 运行中的 Relay 服务句柄（支持优雅停机，供可执行程序与集成测试共用）。
pub struct RunningRelay {
    /// 实际绑定的 HTTP / WebSocket 监听地址。
    pub http_addr: SocketAddr,
    /// 可选实际绑定的 UDP 反射器监听地址。
    pub udp_reflect_addr: Option<SocketAddr>,
    shutdown: watch::Sender<bool>,
    server_task: Option<JoinHandle<()>>,
    reflect_task: Option<JoinHandle<()>>,
}

impl RunningRelay {
    /// 请求停机并等待监听任务退出。
    pub async fn shutdown(mut self) {
        let _ = self.shutdown.send(true);
        if let Some(task) = self.server_task.take() {
            let _ = task.await;
        }
        if let Some(task) = self.reflect_task.take() {
            let _ = task.await;
        }
    }
}

/// 在当前 Tokio 运行时启动 `axon-relay` 服务端。
///
/// # Errors
///
/// TCP / UDP 端口绑定失败时返回中文错误信息。
pub async fn start_relay_server(config: RelayConfig) -> Result<RunningRelay, String> {
    let listener = tokio::net::TcpListener::bind(&config.bind_addr)
        .await
        .map_err(|error| format!("Relay 绑定 {} 失败：{error}", config.bind_addr))?;
    let http_addr = listener
        .local_addr()
        .map_err(|error| format!("读取 Relay 本地监听地址失败：{error}"))?;

    let (shutdown, mut server_shutdown) = watch::channel(false);
    let (udp_reflect_addr, reflect_task) = match config.udp_reflect_bind.as_deref() {
        Some(bind) if !bind.trim().is_empty() => {
            let (addr, task) =
                stun_lite::spawn_udp_reflector(bind.trim(), shutdown.subscribe()).await?;
            (Some(addr), Some(task))
        }
        _ => (None, None),
    };

    let state = Arc::new(router::RelayState::new(config, shutdown.subscribe()));
    let app = router::router(state);
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            while !*server_shutdown.borrow_and_update() {
                if server_shutdown.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
    });

    Ok(RunningRelay {
        http_addr,
        udp_reflect_addr,
        shutdown,
        server_task: Some(server_task),
        reflect_task,
    })
}

#[cfg(test)]
#[path = "relay_tests.rs"]
mod relay_tests;

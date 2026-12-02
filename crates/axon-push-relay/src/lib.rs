//! `axon-push-relay`：轻量无状态移动端系统推送转发中继（APNs HTTP/2 与 FCM v1）。

pub mod model;
pub mod providers;
pub mod rate_limit;
pub mod router;

#[cfg(test)]
#[path = "relay_tests.rs"]
mod relay_tests;

use std::net::SocketAddr;

use tokio::sync::watch;
use tokio::task::JoinHandle;

pub use model::{
    PushRelayConfig, RelayHealthResponse, RelayPushEventMeta, RelayPushRequest, RelaySendResponse,
};
pub use router::build_router;

/// 运行中的 `axon-push-relay` 服务句柄（支持优雅停机，供可执行程序与测试共用）。
pub struct RunningPushRelay {
    /// 实际绑定的 HTTP 监听地址。
    pub http_addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    server_task: Option<JoinHandle<()>>,
}

impl RunningPushRelay {
    /// 请求停机并等待监听任务退出。
    pub async fn shutdown(mut self) {
        let _ = self.shutdown.send(true);
        if let Some(task) = self.server_task.take() {
            let _ = task.await;
        }
    }
}

/// 在当前 Tokio 运行时启动 `axon-push-relay` 服务端。
///
/// # Errors
///
/// TCP 绑定或客户端初始化失败时返回中文错误信息。
pub async fn start_push_relay_server(config: PushRelayConfig) -> Result<RunningPushRelay, String> {
    let bind_addr = config.bind_addr.clone();
    let app = build_router(config)?;
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(|error| format!("推送中继绑定 {bind_addr} 失败：{error}"))?;
    let http_addr = listener
        .local_addr()
        .map_err(|error| format!("读取推送中继本地地址失败：{error}"))?;

    let (shutdown, mut shutdown_rx) = watch::channel(false);
    let make_service = app.into_make_service_with_connect_info::<SocketAddr>();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, make_service)
            .with_graceful_shutdown(async move {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
    });

    Ok(RunningPushRelay {
        http_addr,
        shutdown,
        server_task: Some(server_task),
    })
}

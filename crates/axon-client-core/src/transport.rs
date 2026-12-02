//! 网关传输端口抽象：屏蔽直连 HTTP/WS 与加密穿透隧道的底层差异。
//!
//! 当前默认实现 [`DirectHttpWsTransport`] 走系统根证书校验的 HTTP 与 WebSocket 直连；
//! 后续移动端零配置穿透隧道只需实现 [`GatewayTransport`] 并通过 [`install_transport`] 挂载，
//! 上层 [`crate::gateway`] 与配置模块无需感知传输差异。

use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use crate::connection::endpoint;

/// 传输层错误分类，供探活与网关动词层按不同修复动作翻译文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// 请求在预算内没有完成（慢或排队）。
    Timeout {
        /// 是否发生在连接建立握手阶段。
        connect_phase: bool,
        /// 中文诊断详情。
        message: String,
    },
    /// 连接不可达、TLS 握手失败或协议错误。
    Unreachable {
        /// 是否属于 TLS 证书或握手错误。
        certificate: bool,
        /// 中文诊断详情。
        message: String,
    },
    /// 网关已应答但响应体读取失败。
    BodyRead {
        /// 中文诊断详情。
        message: String,
    },
}

/// 客户端到 Axon Daemon 网关的统一传输端口。
pub trait GatewayTransport: Send + Sync {
    /// 传输类型标签，用于诊断输出（例如 `"direct"`、`"tunnel"`）。
    fn kind(&self) -> &'static str;

    /// 发起一次带 Bearer 鉴权的 GET 请求，返回状态码与响应正文。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn get(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的 JSON POST 请求。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn post_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的 JSON PATCH 请求。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn patch_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;

    /// 发起一次带 Bearer 鉴权的 DELETE 请求。
    ///
    /// # Errors
    ///
    /// 传输不可达、超时或读体失败时返回 [`TransportError`]。
    fn delete(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError>;
}

/// 默认直连 HTTP/WS 传输实现：使用 `ureq` 与操作系统根证书库。
#[derive(Debug, Default)]
pub struct DirectHttpWsTransport;

impl DirectHttpWsTransport {
    fn map_ureq_error(error: &ureq::Error, rejected_hint: bool) -> TransportError {
        match error {
            ureq::Error::Timeout(ureq::Timeout::Connect) => TransportError::Timeout {
                connect_phase: true,
                message: format!("网关不可达：{error}"),
            },
            ureq::Error::Timeout(_) | ureq::Error::BodyStalled => TransportError::Timeout {
                connect_phase: false,
                message: format!("网关响应超时：{error}"),
            },
            ureq::Error::Tls(reason) => TransportError::Unreachable {
                certificate: true,
                message: format!("证书有问题：{reason}"),
            },
            ureq::Error::TlsRequired => TransportError::Unreachable {
                certificate: true,
                message: "证书有问题：该地址要求 TLS，但地址写的是明文 http".to_owned(),
            },
            ureq::Error::Io(io_error)
                if matches!(
                    io_error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                TransportError::Timeout {
                    connect_phase: false,
                    message: format!("网关响应超时：{io_error}"),
                }
            }
            other => {
                let text = other.to_string();
                let lowered = text.to_ascii_lowercase();
                let certificate = lowered.contains("certificate") || lowered.contains("tls");
                let message = if rejected_hint {
                    format!("网关不可达或拒绝请求：{other}")
                } else {
                    format!("网关不可达：{other}")
                };
                TransportError::Unreachable {
                    certificate,
                    message,
                }
            }
        }
    }

    fn read_response(
        result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
        rejected_hint: bool,
    ) -> Result<(u16, String), TransportError> {
        match result {
            Ok(response) => {
                let status = response.status().as_u16();
                let body = response.into_body().read_to_string().map_err(|error| {
                    TransportError::BodyRead {
                        message: format!("读取网关响应失败：{error}"),
                    }
                })?;
                Ok((status, body))
            }
            Err(ureq::Error::StatusCode(status)) => Ok((status, String::new())),
            Err(error) => Err(Self::map_ureq_error(&error, rejected_hint)),
        }
    }
}

impl GatewayTransport for DirectHttpWsTransport {
    fn kind(&self) -> &'static str {
        "direct"
    }

    fn get(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .get(url)
            .header("accept", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.call(), false)
    }

    fn post_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .post(url)
            .header("accept", "application/json")
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.send(body), true)
    }

    fn patch_json(
        &self,
        url: &str,
        token: Option<&str>,
        body: &str,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .patch(url)
            .header("accept", "application/json")
            .header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.send(body), true)
    }

    fn delete(
        &self,
        url: &str,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<(u16, String), TransportError> {
        let mut request = endpoint::http_agent(timeout)
            .delete(url)
            .header("accept", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", &format!("Bearer {token}"));
        }
        Self::read_response(request.call(), true)
    }
}

fn transport_slot() -> &'static RwLock<Arc<dyn GatewayTransport>> {
    static SLOT: OnceLock<RwLock<Arc<dyn GatewayTransport>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(Arc::new(DirectHttpWsTransport)))
}

/// 注册当前生效的网关传输实现。
pub fn install_transport(transport: Arc<dyn GatewayTransport>) {
    let mut guard = transport_slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = transport;
}

/// 获取当前生效的网关传输实现。
#[must_use]
pub fn active_transport() -> Arc<dyn GatewayTransport> {
    transport_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

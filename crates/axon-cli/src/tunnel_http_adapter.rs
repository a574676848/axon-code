//! `/api/v1/tunnel/status` 只读 HTTP 适配器：暴露零配置内网穿透当前运行态。

use axon_daemon::{GatewayHttpResponse, GatewayHttpRouteHandler};
use axon_tunnel_host::TunnelHostStatusHandle;
use serde_json::json;

const TUNNEL_STATUS_PATH: &str = "/api/v1/tunnel/status";

/// 内网穿透只读状态适配器。
pub struct TunnelHttpAdapter {
    status: TunnelHostStatusHandle,
}

impl TunnelHttpAdapter {
    /// 基于共享状态句柄构造适配器。
    #[must_use]
    pub fn new(status: TunnelHostStatusHandle) -> Self {
        Self { status }
    }
}

impl GatewayHttpRouteHandler for TunnelHttpAdapter {
    fn handle_request(
        &self,
        method: &str,
        path: &str,
        _query: Option<&str>,
        _body: &[u8],
    ) -> Option<GatewayHttpResponse> {
        if path != TUNNEL_STATUS_PATH {
            return None;
        }
        if method != "GET" {
            return Some(GatewayHttpResponse::json(
                405,
                &json!({ "error": "method_not_allowed" }),
            ));
        }
        Some(GatewayHttpResponse::json(200, &self.status.snapshot()))
    }
}

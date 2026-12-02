//! 守护进程网关适配器的条件注册：支持单端口收敛（同口 HTTP+WS）与兼容双端口。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axon_config::{RemoteGatewayConfig, RemotePushConfig, RemoteTunnelConfig};
use axon_daemon::{
    EventProviderRegistry, EventStreamBridge, GatewayHttpRouteHandler, GatewayKernel,
    HttpGatewayAdapter, MdnsGatewayAdapter, MobilePushDispatcher, MobilePushDispatcherConfig,
    MobilePushStore, PushPrivacyMode, SessionEventObserver, VoiceFrontBrain, VoiceRuntimeHandle,
    VoiceSessionControl, WebSocketGatewayAdapter,
    infrastructure::gateway_auth::{GatewayKeyStore, GatewayPairingStore},
};
use axon_tunnel_host::{
    TunnelConnectionState, TunnelHostAdapter, TunnelHostConfig, TunnelHostStatusHandle,
    TunnelHostStatusSnapshot, load_tunnel_identity_if_present, parse_relay_urls,
};

use super::support::GatewayAccessLog;

/// 打开共享的一次性扫码配对存储；不可用时记告警并局部降级。
pub(super) fn open_gateway_pairing_store(root: &Path) -> Option<Arc<GatewayPairingStore>> {
    match GatewayPairingStore::open(root) {
        Ok(store) => Some(store),
        Err(error) => {
            axon_logger::warning(&format!(
                "Gateway 配对存储不可用，扫码配对路由已局部降级不可用（{error}）"
            ));
            None
        }
    }
}

/// 判断是否仍需单独绑定独立 WebSocket 端口（向后兼容 3144）。
///
/// 当 `websocket_bind` 为空、或解析为与 `http_bind` 完全相同的 `SocketAddr` 时，
/// `/gateway/v1/ws` 已直接挂入 HTTP Router，跳过独立绑定以避免端口冲突。
pub(super) fn should_bind_dedicated_websocket(http_bind: &str, websocket_bind: &str) -> bool {
    let ws = websocket_bind.trim();
    if ws.is_empty() {
        return false;
    }
    let http = http_bind.trim();
    if http.eq_ignore_ascii_case(ws) {
        return false;
    }
    match (http.parse::<SocketAddr>(), ws.parse::<SocketAddr>()) {
        (Ok(left), Ok(right)) => left != right,
        _ => true,
    }
}

/// 构造与 `/api/v1/tunnel/status` 共享的初始穿透运行态句柄。
pub(super) fn create_tunnel_status_handle(
    axon_root: &Path,
    tunnel_config: &RemoteTunnelConfig,
) -> TunnelHostStatusHandle {
    let relay_urls = parse_relay_urls(&tunnel_config.relay_urls);
    let mut initial = TunnelHostStatusSnapshot {
        enabled: tunnel_config.enabled,
        state: if tunnel_config.enabled && !relay_urls.is_empty() {
            TunnelConnectionState::Connecting
        } else {
            TunnelConnectionState::Disabled
        },
        relay_urls,
        p2p_enabled: tunnel_config.p2p_enabled,
        ..TunnelHostStatusSnapshot::default()
    };
    if let Ok(Some(identity)) = load_tunnel_identity_if_present(axon_root) {
        initial.node_id = Some(identity.node_id());
        initial.public_key = Some(identity.public_key_b64());
        initial.fingerprint = Some(identity.fingerprint());
        initial.short_fingerprint = Some(identity.short_fingerprint());
    }
    TunnelHostStatusHandle::new(initial)
}

/// 打开共享移动端推送设备存储，初始化分发器，并挂载到 `EventStreamBridge`。
pub(super) fn create_mobile_push_wiring(
    axon_root: &Path,
    push_config: &RemotePushConfig,
    stream_bridge: &EventStreamBridge,
    key_store: Option<Arc<GatewayKeyStore>>,
) -> Option<Arc<crate::mobile_push_http_adapter::MobilePushHttpAdapter>> {
    let store = match MobilePushStore::open(axon_root) {
        Ok(store) => Arc::new(store),
        Err(error) => {
            axon_logger::warning(&format!(
                "移动端推送设备存储不可用，推送接口已局部降级不可用（{error}）"
            ));
            return None;
        }
    };
    let relay_token = {
        let env_name = push_config.relay_token_env.trim();
        if env_name.is_empty() {
            None
        } else {
            if axon_config::provider_credential(env_name).is_none() {
                let env_path = axon_root.join(".env");
                let _ = axon_config::load_provider_credentials_from_env_file(&env_path);
            }
            axon_config::provider_credential(env_name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        }
    };
    let default_privacy_mode =
        PushPrivacyMode::parse(&push_config.default_privacy_mode).unwrap_or_default();
    let dispatcher = MobilePushDispatcher::new_with_key_store(
        Arc::clone(&store),
        MobilePushDispatcherConfig {
            enabled: push_config.enabled,
            relay_url: push_config.relay_url.trim().to_owned(),
            relay_token,
            default_privacy_mode,
            allow_insecure_loopback: false,
        },
        key_store,
    );
    stream_bridge.add_observer(Arc::clone(&dispatcher) as Arc<dyn SessionEventObserver>);
    Some(Arc::new(
        crate::mobile_push_http_adapter::MobilePushHttpAdapter::new(store, dispatcher),
    ))
}

pub(super) struct GatewayAdapterWiring {
    pub axon_root: std::path::PathBuf,
    pub gateway_config: RemoteGatewayConfig,
    pub tunnel_config: RemoteTunnelConfig,
    pub tunnel_status: TunnelHostStatusHandle,
    pub event_providers: Arc<EventProviderRegistry>,
    pub route_handler: Arc<dyn GatewayHttpRouteHandler>,
    pub pairing_store: Option<Arc<GatewayPairingStore>>,
    pub voice_runtime_handle: VoiceRuntimeHandle,
    pub voice_front_brain: Arc<dyn VoiceFrontBrain>,
    pub voice_session_control: Arc<dyn VoiceSessionControl>,
}

pub(super) fn register_and_start_gateways(
    gateway_kernel: &GatewayKernel,
    wiring: GatewayAdapterWiring,
) -> Result<(), String> {
    let GatewayAdapterWiring {
        axon_root,
        gateway_config,
        tunnel_config,
        tunnel_status,
        event_providers,
        route_handler,
        pairing_store,
        voice_runtime_handle,
        voice_front_brain,
        voice_session_control,
    } = wiring;
    let mut http_adapter = HttpGatewayAdapter::new(
        gateway_config.http_bind.clone(),
        Arc::clone(&event_providers),
    )
    .with_route_handler(route_handler)
    .with_log_sink(Arc::new(GatewayAccessLog))
    .with_voice_runtime_handle(voice_runtime_handle)
    .with_voice_front_brain(voice_front_brain)
    .with_voice_session_control(voice_session_control);
    if let Some(pairing_store) = pairing_store {
        http_adapter = http_adapter.with_pairing_store(pairing_store);
    }
    gateway_kernel
        .register_adapter(Arc::new(http_adapter))
        .map_err(|error| format!("注册 HTTP Gateway Adapter 失败: {error}"))?;

    if should_bind_dedicated_websocket(&gateway_config.http_bind, &gateway_config.websocket_bind) {
        gateway_kernel
            .register_adapter(Arc::new(WebSocketGatewayAdapter::new(
                gateway_config.websocket_bind.clone(),
            )))
            .map_err(|error| format!("注册 WebSocket Gateway Adapter 失败: {error}"))?;
    }
    if gateway_config.mdns_enabled
        && let Err(error) = gateway_kernel.register_adapter(Arc::new(MdnsGatewayAdapter::new(
            &gateway_config.http_bind,
            None,
        )))
    {
        axon_logger::warning(&format!("注册 mDNS Gateway Adapter 失败，已忽略: {error}"));
    }
    let relay_urls = parse_relay_urls(&tunnel_config.relay_urls);
    if tunnel_config.enabled && !relay_urls.is_empty() {
        let reflect = tunnel_config.udp_reflect_addr.trim();
        let tunnel_adapter = TunnelHostAdapter::with_status(
            TunnelHostConfig {
                axon_root,
                http_bind: gateway_config.http_bind,
                relay_urls,
                p2p_enabled: tunnel_config.p2p_enabled,
                udp_reflect_addr: (!reflect.is_empty()).then(|| reflect.to_owned()),
            },
            tunnel_status,
        );
        if let Err(error) = gateway_kernel.register_adapter(Arc::new(tunnel_adapter)) {
            axon_logger::warning(&format!("注册 TunnelHostAdapter 失败，已忽略: {error}"));
        }
    }
    gateway_kernel
        .start()
        .map_err(|error| format!("启动 Gateway Adapter 失败: {error}"))
}

#[cfg(test)]
mod tests {
    use super::should_bind_dedicated_websocket;

    #[test]
    fn skips_dedicated_ws_when_same_as_http_or_empty() {
        assert!(!should_bind_dedicated_websocket("0.0.0.0:3143", ""));
        assert!(!should_bind_dedicated_websocket(
            "0.0.0.0:3143",
            "0.0.0.0:3143"
        ));
        assert!(!should_bind_dedicated_websocket("[::]:3143", "[::0]:3143"));
        assert!(should_bind_dedicated_websocket(
            "127.0.0.1:3143",
            "127.0.0.1:3144"
        ));
    }
}

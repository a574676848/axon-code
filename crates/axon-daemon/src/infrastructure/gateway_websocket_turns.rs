//! WebSocket 侧的轮次头订阅装配。
//!
//! 只做「按前缀分派」这一件事：`session-turns:<sessionId>` 走轮次头，其余仍走普通
//! 会话 / 交互订阅。装配流程与普通订阅一致（校验、起线程、登记、回显 `subscribed`），
//! 因此这里只把这段流程从协议处理里抽出来，避免主文件无限增长。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio::sync::mpsc;

use super::gateway_kernel::{GatewayContext, GatewaySessionTurnsRequest};
use super::gateway_session_turns_stream::session_turns_target;
use super::gateway_websocket::{
    GatewayWsSocket, SubscriptionEntry, Subscriptions, TaggedEvent, forward_events,
    subscription_error_json,
};

/// 命中轮次头前缀时返回目标会话标识；其它订阅前缀一律不命中。
pub(super) fn turns_target(subscribe_id: &str) -> Option<&str> {
    session_turns_target(subscribe_id)
}

/// 装配一条轮次头订阅：建流、起转发线程、登记并回显确认。
///
/// 被拒时先回订阅级错误帧再返回，调用方据此结束本次请求处理；连接与其它订阅不受影响。
pub(super) async fn handle_subscribe(
    context: &GatewayContext,
    subscribe_id: &str,
    workspace_id: &str,
    session_id: &str,
    event_sender: &mpsc::Sender<TaggedEvent>,
    subscriptions: &mut Subscriptions,
    socket: &mut GatewayWsSocket,
) -> Result<bool, String> {
    let request = GatewaySessionTurnsRequest {
        workspace_id: workspace_id.to_owned(),
        session_id: session_id.to_owned(),
    };
    let subscribe_context = context.clone();
    let stream = match tokio::task::spawn_blocking(move || {
        subscribe_context.subscribe_session_turns(request)
    })
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            axon_logger::warning(&format!(
                "[gateway-ws] 轮次头订阅被拒 id={subscribe_id} 原因={error:?}"
            ));
            socket
                .send_text(subscription_error_json(
                    "subscription_rejected",
                    Some(subscribe_id),
                ))
                .await?;
            return Ok(true);
        }
        Err(_) => {
            socket
                .send_text(subscription_error_json(
                    "subscription_rejected",
                    Some(subscribe_id),
                ))
                .await?;
            return Ok(true);
        }
    };
    // 对齐锚点在流交给转发线程之前取出：subscribed 回执必须与这条流的基线同源。
    let baseline = stream.subscription_baseline();
    let thread_sender = event_sender.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    let thread_shutdown = Arc::clone(&shutdown);
    let tag = subscribe_id.to_owned();
    let thread = match std::thread::Builder::new()
        .name(format!(
            "axon-ws-turns-{}",
            subscribe_id.chars().take(24).collect::<String>()
        ))
        .spawn(move || forward_events(&tag, stream, thread_sender, thread_shutdown))
    {
        Ok(thread) => thread,
        Err(error) => {
            axon_logger::warning(&format!(
                "[gateway-ws] 启动轮次头转发线程失败 id={subscribe_id} 原因={error}"
            ));
            socket
                .send_text(subscription_error_json(
                    "subscription_rejected",
                    Some(subscribe_id),
                ))
                .await?;
            return Ok(true);
        }
    };
    subscriptions.insert(
        subscribe_id.to_owned(),
        SubscriptionEntry {
            thread: Some(thread),
            shutdown,
        },
    );
    let mut receipt = serde_json::json!({ "type": "subscribed", "subscribeId": subscribe_id });
    if let Some(baseline) = baseline {
        receipt["baseline"] = baseline;
    }
    socket.send_text(receipt.to_string()).await?;
    Ok(true)
}

//! 移动端在线系统通知与前后台分流（WBS 8.1.1 / 8.3.1）。
//!
//! 规则：
//! - 前台且当前正在查看同一会话时，只向前端发送 `axon://session-activity`，不弹系统通知；
//! - 应用处于后台，或前台正在看其他会话时，若 `notificationsEnabled` 开启则弹出系统通知，
//!   附带 `axon://session/<sessionId>` 深度链接，点击直达对应会话。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use axon_client_core::conversation::wire::StreamEvent;
use axon_client_core::deep_link::{DeepLinkTarget, build_session_deep_link};
use axon_client_core::notifications::{
    NotificationPreview, NotificationState, notification_copy_with_preview,
};
use tauri::{AppHandle, Emitter};

/// 与前端 `ipc.ts` 一致的会话活动事件名。
pub const SESSION_ACTIVITY_EVENT: &str = "axon://session-activity";

/// 移动端本地通知广播事件名（供前端前台非当前会话提示与调试）。
pub const MOBILE_NOTICE_EVENT: &str = "axon://local-notice";

static FOREGROUND: AtomicBool = AtomicBool::new(true);
/// 网关侧离线推送开关；只用于界面回显与统计，在线通知不依赖它。
static PUSH_ENABLED: AtomicBool = AtomicBool::new(false);

fn notification_state() -> &'static Mutex<NotificationState> {
    static STATE: OnceLock<Mutex<NotificationState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(NotificationState::default()))
}

fn active_session_slot() -> &'static Mutex<Option<String>> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn preview_slot() -> &'static Mutex<NotificationPreview> {
    static SLOT: OnceLock<Mutex<NotificationPreview>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(NotificationPreview::default()))
}

/// 读取网关的推送偏好：是否开启离线推送，以及通知预览策略。
///
/// 在线系统通知同样遵守 `remote.push.default_privacy_mode`：设为隐藏正文时，
/// 锁屏与通知栏只提示「有新回复」，不展示对话内容。
pub fn refresh_push_preferences() {
    let Ok(base) = axon_client_core::gateway::base_url() else {
        return;
    };
    let token = axon_client_core::gateway::api_token();
    match axon_client_core::mobile_push::list_push_devices(&base, token.as_deref()) {
        Ok(response) => {
            PUSH_ENABLED.store(response.push_enabled, Ordering::Relaxed);
            let parsed = NotificationPreview::parse(&response.default_privacy_mode);
            *preview_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = parsed;
        }
        // 网关不可达时保持上次结论；首次启动按隐私安全的隐藏正文兜底。
        Err(error) => eprintln!("WARNING: 读取推送偏好失败：{error}"),
    }
}

/// 当前推送偏好快照，供界面回显。
#[must_use]
pub fn push_preferences() -> (bool, NotificationPreview) {
    let enabled = PUSH_ENABLED.load(Ordering::Relaxed);
    let preview = *preview_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (enabled, preview)
}

/// 更新移动端前后台可见态。
pub fn set_foreground(foreground: bool) {
    FOREGROUND.store(foreground, Ordering::Relaxed);
}

/// 读取当前移动端前后台可见态。
#[must_use]
pub fn is_foreground() -> bool {
    FOREGROUND.load(Ordering::Relaxed)
}

/// 登记当前正在浏览的会话标识；空串视作未停留在具体会话。
pub fn set_active_session(session_id: &str) {
    let trimmed = session_id.trim();
    let mut slot = active_session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    };
}

/// 判断是否应弹出系统通知：需通知开关开启，且不在同一会话的前台视图内。
#[must_use]
pub fn should_dispatch_system_notice(
    foreground: bool,
    notifications_enabled: bool,
    active_session_id: Option<&str>,
    target_session_id: &str,
) -> bool {
    if !notifications_enabled {
        return false;
    }
    if !foreground {
        return true;
    }
    let target = target_session_id.trim();
    !matches!(active_session_id.map(str::trim), Some(active) if !active.is_empty() && active == target)
}

#[cfg(target_os = "android")]
fn show_android_notification(
    channel_id: &str,
    notice_id: i32,
    title: &str,
    body: &str,
    link: &str,
) {
    use jni::objects::JValue;

    let res = crate::android_tls::with_android_bridge(|env, handles| {
        let j_channel = env.new_string(channel_id)?;
        let j_title = env.new_string(title)?;
        let j_body = env.new_string(body)?;
        let j_link = env.new_string(link)?;
        let result = env.call_static_method(
            &handles.notifier_class,
            jni::jni_str!("show"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z"),
            &[
                JValue::Object(handles.context.as_ref()),
                JValue::Object(j_channel.as_ref()),
                JValue::Int(notice_id),
                JValue::Object(j_title.as_ref()),
                JValue::Object(j_body.as_ref()),
                JValue::Object(j_link.as_ref()),
            ],
        )?;
        result.z()
    });
    if let Err(error) = res {
        eprintln!("WARNING: 移动端本地通知发送失败：{error}");
    }
}

#[cfg(not(target_os = "android"))]
fn show_android_notification(
    _channel_id: &str,
    _notice_id: i32,
    _title: &str,
    _body: &str,
    _link: &str,
) {
}

fn stable_notification_id(seed: &str) -> i32 {
    let mut hash: u32 = 2_166_136_261;
    for byte in seed.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    (hash & 0x7fff_ffff) as i32
}

/// 观察一条流式事件，必要时向前端推会话活动并按分流规则发送系统通知。
pub fn observe_stream_event(app: &AppHandle, event: &StreamEvent) {
    let notice = notification_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .observe(event);
    let Some(notice) = notice else {
        return;
    };

    let session_ctx = axon_client_core::session_context::active_session();
    let session_id = session_ctx
        .as_ref()
        .map_or("", |ctx| ctx.session_id.as_str());
    let active_in_mobile = active_session_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let target_session_id = if session_id.is_empty() {
        active_in_mobile.as_deref().unwrap_or("")
    } else {
        session_id
    };
    let foreground = is_foreground();

    let _ = app.emit(
        SESSION_ACTIVITY_EVENT,
        serde_json::json!({
            "id": notice.id,
            "status": notice.status,
            "title": notice.title,
            "sessionId": target_session_id,
            "foreground": foreground,
        }),
    );

    let enabled = axon_client_core::state::load_state().notifications_enabled;
    if !should_dispatch_system_notice(
        foreground,
        enabled,
        active_in_mobile.as_deref(),
        target_session_id,
    ) {
        return;
    }

    let session_title = session_ctx.as_ref().map(|ctx| ctx.title.as_str());
    let (_, preview) = push_preferences();
    let Some((title, body)) = notification_copy_with_preview(&notice, session_title, preview)
    else {
        return;
    };

    let deep_link = if target_session_id.is_empty() {
        String::new()
    } else {
        build_session_deep_link(&DeepLinkTarget {
            session_id: target_session_id.to_owned(),
            interaction_id: None,
            turn_id: None,
            call_id: None,
        })
    };

    let _ = app.emit(
        MOBILE_NOTICE_EVENT,
        serde_json::json!({
            "title": title,
            "body": body,
            "status": notice.status,
            "sessionId": target_session_id,
            "deepLink": deep_link,
            "preview": preview.as_str(),
        }),
    );

    let channel_id = if notice.status.starts_with("question_") {
        "axon_question_pending"
    } else {
        "axon_turn_completed"
    };
    let nid = stable_notification_id(
        notice
            .notice_id(target_session_id)
            .as_deref()
            .unwrap_or(&notice.id),
    );
    show_android_notification(channel_id, nid, &title, &body, &deep_link);
}

#[cfg(test)]
mod tests {
    use super::should_dispatch_system_notice;

    #[test]
    fn suppresses_only_when_foreground_on_same_active_session() {
        assert!(!should_dispatch_system_notice(
            true,
            true,
            Some("s-1"),
            "s-1"
        ));
        assert!(should_dispatch_system_notice(
            true,
            true,
            Some("s-1"),
            "s-2"
        ));
        assert!(should_dispatch_system_notice(true, true, None, "s-1"));
        assert!(should_dispatch_system_notice(
            false,
            true,
            Some("s-1"),
            "s-1"
        ));
        assert!(!should_dispatch_system_notice(
            false,
            false,
            Some("s-1"),
            "s-1"
        ));
    }
}

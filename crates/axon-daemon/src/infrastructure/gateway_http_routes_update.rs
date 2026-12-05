//! 发布渠道升级检测：`GET /api/v1/update/check`。
//!
//! 移动端不直连 GitHub：手机上打不开 `api.github.com` 是常态，改由 daemon 代查最新
//! 发布并按渠道挑资产。桌面端仍走本机 `release_channel`，这里服务的是经网关访问的
//! 客户端，因此资产筛选必须按 `channel` 分流：同一个 Release 里同时挂着 msi、zip、
//! apk 与 tar.gz，只按「第一个安装包」取会给手机返回一个装不上的桌面包。
//!
//! 失败与「有更新」同等对待：网络不可达、限流、缺令牌都翻成中文原因与一句下一步
//! 动作，调用方拿不到裸状态码；也不会因为一次请求失败就回「已是最新」的假结论。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use serde::{Deserialize, Serialize};

use super::super::gateway_http_response::{json_error, json_ok};
use super::super::{BlockingClass, GatewayHttpState};
use super::auth::authorize_request_async;
use super::run_blocking;

/// 仓库地址，取自构建期元数据（与桌面端同源，漂移不了）。
const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");
/// GitHub 接口根地址。
const API_ROOT: &str = "https://api.github.com";
/// 单次查询的整体超时：比桌面端略宽，手机到家里的隧道本身就要多花几跳。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// 访问令牌候选变量名，按顺序取第一个非空值。
const TOKEN_ENV_NAMES: [&str; 3] = ["AXON_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];

/// 更新检查结果：字段与桌面端 `UpdateCheckDto` 一一对应。
///
/// 两端共用一份形状不是洁癖：移动端沿用桌面端已有的 `UpdateCheck` TypeScript 契约，
/// 少一套 DTO 就少一处字段名漂移。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UpdateCheckDto {
    /// 当前版本。
    pub current: String,
    /// 远端最新版本；查询失败时为空。
    pub latest: String,
    /// 是否存在可用更新。
    pub update_available: bool,
    /// 发布页地址。
    pub release_url: String,
    /// 该渠道安装包下载地址；没有匹配资产时为空。
    pub download_url: String,
    /// 发布时间。
    pub published_at: String,
    /// 失败原因；成功时为空。
    pub error: String,
    /// 失败时的下一步动作；成功时为空。
    pub hint: String,
}

/// 查询参数。
#[derive(Debug, Default, Deserialize)]
pub(super) struct UpdateCheckQuery {
    /// 目标渠道：`mobile` / `desktop` / `cli`；缺省按桌面端处理。
    channel: Option<String>,
    /// 调用方当前版本；缺省用 daemon 自己的版本。
    current: Option<String>,
}

/// 资产渠道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    /// 桌面端：安装器与便携包。
    Desktop,
    /// 移动端：APK。
    Mobile,
    /// 命令行：压缩包。
    Cli,
}

impl Channel {
    /// 解析渠道名；未知值按桌面端处理，不把客户端的一个拼写错误变成 400。
    fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("mobile") | Some("android") | Some("app") => Self::Mobile,
            Some("cli") | Some("command") => Self::Cli,
            _ => Self::Desktop,
        }
    }

    /// 该渠道认可的资产后缀（小写比较）。
    fn accepts(self, url: &str) -> bool {
        let lowered = url.to_ascii_lowercase();
        match self {
            Self::Mobile => lowered.ends_with(".apk"),
            Self::Desktop => lowered.ends_with(".msi") || lowered.ends_with(".zip"),
            Self::Cli => lowered.ends_with(".tar.gz") || lowered.ends_with(".zip"),
        }
    }
}

/// `GET /api/v1/update/check?channel=mobile&current=0.0.5`。
pub(super) async fn update_check(
    State(state): State<Arc<GatewayHttpState>>,
    Query(query): Query<UpdateCheckQuery>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if !authorize_request_async(&state, &headers, &uri).await {
        return json_error(401, "unauthorized");
    }
    let channel = Channel::parse(query.channel.as_deref());
    let current = query
        .current
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    // 查询是阻塞 HTTP：放进读数池，不占 tokio IO 线程，也不和会话提交抢名额。
    run_blocking(&state, BlockingClass::Read, move || {
        json_ok(&check_release(channel, &current))
    })
    .await
}

/// 查询一次最新发布；任何失败都落在 `error` / `hint` 上，不冒泡成 500。
fn check_release(channel: Channel, current: &str) -> UpdateCheckDto {
    let mut result = UpdateCheckDto {
        current: current.to_owned(),
        latest: String::new(),
        update_available: false,
        release_url: format!("{REPOSITORY_URL}/releases"),
        download_url: String::new(),
        published_at: String::new(),
        error: String::new(),
        hint: String::new(),
    };
    let Some(repository) = repository_slug() else {
        result.error = "构建元数据里没有仓库地址".to_owned();
        result.hint = "请使用官方构建产物".to_owned();
        return result;
    };
    let token = access_token();
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        // 非 2xx 也要把响应交回来：限流与重置时间都在响应头上，直接当异常抛出就
        // 只剩一个状态码，讲不清「为什么失败、下一步做什么」。
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut request = agent
        .get(&format!("{API_ROOT}/repos/{repository}/releases/latest"))
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .header("user-agent", "axon-daemon");
    if let Some(secret) = token.as_deref() {
        request = request.header("authorization", format!("Bearer {secret}"));
    }
    let mut response = match request.call() {
        Ok(response) => response,
        Err(error) => {
            let (reason, hint) = transport_failure(&error);
            result.error = reason;
            result.hint = hint;
            return result;
        }
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let detail = response.body_mut().read_to_string().unwrap_or_default();
        let (reason, hint) = status_failure(status, &detail, token.is_some());
        result.error = reason;
        result.hint = hint;
        return result;
    }
    let body = match response.body_mut().read_to_string() {
        Ok(text) => text,
        Err(error) => {
            result.error = format!("读取发布信息失败：{error}");
            result.hint = "稍后重试".to_owned();
            return result;
        }
    };
    let payload: serde_json::Value = match serde_json::from_str(&body) {
        Ok(value) => value,
        Err(_) => {
            result.error = "发布信息不是合法 JSON".to_owned();
            result.hint = "稍后重试；持续失败说明接口返回被中间层改写".to_owned();
            return result;
        }
    };
    result.latest = payload
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    result.release_url = payload
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&result.release_url)
        .to_owned();
    result.published_at = payload
        .get("published_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    result.download_url = payload
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .and_then(|assets| {
            assets
                .iter()
                .filter_map(|asset| {
                    asset
                        .get("browser_download_url")
                        .and_then(serde_json::Value::as_str)
                })
                .find(|url| channel.accepts(url))
                .map(str::to_owned)
        })
        .unwrap_or_default();
    if !result.latest.is_empty() {
        result.update_available = is_newer(&result.latest, current);
    }
    result
}

/// `owner/name` 形态的仓库标识；构建元数据异常时返回 None。
fn repository_slug() -> Option<String> {
    let trimmed = REPOSITORY_URL
        .trim_end_matches('/')
        .trim_end_matches(".git");
    trimmed
        .split_once("github.com/")
        .map(|(_, tail)| tail.to_owned())
        .filter(|tail| !tail.is_empty())
}

/// 可选的 GitHub 访问令牌。
///
/// 仓库是私有的，匿名请求读不到发布信息；凭据沿用配置相邻 `.env` 这条既有通道
/// （与供应商密钥同源），调用方 shell 显式设置的同名变量优先。
fn access_token() -> Option<String> {
    if let Some(path) = config_env_path() {
        let _ = axon_config::load_provider_credentials_from_env_file(&path);
    }
    TOKEN_ENV_NAMES
        .iter()
        .find_map(|name| axon_config::provider_credential(name))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// 配置相邻 `.env` 的路径。
fn config_env_path() -> Option<PathBuf> {
    let config_path = axon_config::ConfigLoader::default_user_config_path().ok()?;
    config_path.parent().map(|dir| dir.join(".env"))
}

/// 传输失败的归因与下一步动作。
fn transport_failure(error: &ureq::Error) -> (String, String) {
    let message = error.to_string();
    let lowered = message.to_ascii_lowercase();
    if lowered.contains("timed out") || lowered.contains("timeout") {
        return (
            "查询 GitHub 超时".to_owned(),
            "确认这台机器的外网连通后重试".to_owned(),
        );
    }
    if lowered.contains("certificate") || lowered.contains("tls") {
        return (
            format!("与 GitHub 建立加密连接失败：{message}"),
            "检查系统根证书或代理设置后重试".to_owned(),
        );
    }
    (
        format!("查询 GitHub 失败：{message}"),
        "确认这台机器的外网连通后重试".to_owned(),
    )
}

/// 非 2xx 的归因与下一步动作。
fn status_failure(status: u16, detail: &str, authenticated: bool) -> (String, String) {
    match status {
        401 | 403 => {
            if authenticated {
                (
                    "GitHub 拒绝了访问令牌".to_owned(),
                    "令牌过期或权限不足，换一个具备仓库读取权限的令牌后重试".to_owned(),
                )
            } else {
                (
                    "读取发布信息需要访问令牌".to_owned(),
                    "在 ~/.axon/.env 里配置 AXON_GITHUB_TOKEN".to_owned(),
                )
            }
        }
        404 => (
            "仓库或发布不存在".to_owned(),
            "确认仓库地址与 Release 是否已发布".to_owned(),
        ),
        429 => (
            "GitHub 接口额度已用尽".to_owned(),
            "配置访问令牌可把额度从 60 次/小时提到 5000 次/小时".to_owned(),
        ),
        other => (
            format!("GitHub 接口返回 {other}：{}", message_peek(detail)),
            "稍后重试".to_owned(),
        ),
    }
}

/// 截一段远端说明，避免把整页 HTML 塞进界面。
fn message_peek(detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return "无附加说明".to_owned();
    }
    trimmed.chars().take(80).collect()
}

/// 版本号拆成数字段与预发布标记；`v` 前缀不参与比较。
fn split_version(tag: &str) -> (Vec<u64>, bool) {
    let trimmed = tag.trim_start_matches('v');
    let (core, prerelease) = match trimmed.split_once('-') {
        Some((core, _)) => (core, true),
        None => (trimmed, false),
    };
    let parts = core
        .split(['.', '+'])
        .map(|piece| piece.parse::<u64>().unwrap_or(0))
        .collect();
    (parts, prerelease)
}

/// 远端是否比当前更新。
fn is_newer(latest: &str, current: &str) -> bool {
    let (left, left_prerelease) = split_version(latest);
    let (right, right_prerelease) = split_version(current);
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    right_prerelease && !left_prerelease
}

#[cfg(test)]
mod tests {
    use super::{Channel, is_newer, repository_slug, split_version};

    #[test]
    fn channel_selects_the_right_asset() {
        assert!(Channel::Mobile.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-universal.apk"
        ));
        assert!(!Channel::Mobile.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-x64.msi"
        ));
        assert!(Channel::Desktop.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-x64.msi"
        ));
        assert!(Channel::Desktop.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-x64.zip"
        ));
        assert!(!Channel::Desktop.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-universal.apk"
        ));
        assert!(Channel::Cli.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-linux-x64.tar.gz"
        ));
        // 大小写不该让匹配失手。
        assert!(Channel::Mobile.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/AXON-0.0.6-UNIVERSAL.APK"
        ));
    }

    #[test]
    fn channel_parsing_falls_back_to_desktop() {
        assert_eq!(Channel::parse(Some("mobile")), Channel::Mobile);
        assert_eq!(Channel::parse(Some(" Android ")), Channel::Mobile);
        assert_eq!(Channel::parse(Some("cli")), Channel::Cli);
        assert_eq!(Channel::parse(Some("desktop")), Channel::Desktop);
        assert_eq!(Channel::parse(None), Channel::Desktop);
        assert_eq!(Channel::parse(Some("nonsense")), Channel::Desktop);
    }

    #[test]
    fn version_comparison_handles_tags_and_lengths() {
        assert_eq!(split_version("v1.2.3").0, vec![1, 2, 3]);
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("1.0.1", "1.0"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("0.0.5-beta.1", "0.0.5"));
    }

    #[test]
    fn repository_slug_comes_from_build_metadata() {
        let slug = repository_slug().expect("工作区元数据应带仓库地址");
        assert_eq!(slug, "axoncraft/axon");
    }
}

//! 移动端推送设备持久化存储（支持多 Key 隔离与敏感字段脱敏）。
//!
//! 仅保存设备推送令牌与可选 Webhook 签名密钥，绝不存储任何会话消息正文。
//! 列表展示与摘要接口一律只返回脱敏后的 [`MobilePushDeviceSummary`]。

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use super::gateway_auth::{enforce_private_permissions, now_ms, write_private_file};

/// 存储文件相对运行时根的默认位置。
pub const DEFAULT_MOBILE_PUSH_STORE_RELATIVE_PATH: &str = "data/gateway/mobile-push-devices.json";
/// 单个 Daemon 最多登记的推送设备数，防止无界膨胀。
pub const MAX_PUSH_DEVICES: usize = 64;

const STORE_VERSION: u32 = 1;
const MAX_DEVICE_ID_BYTES: usize = 128;
const MAX_DEVICE_NAME_BYTES: usize = 128;
const MAX_PLATFORM_BYTES: usize = 32;
const MAX_TOKEN_BYTES: usize = 4096;
const MAX_WEBHOOK_SECRET_BYTES: usize = 512;

/// 移动端系统推送投递通道类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PushProvider {
    /// Apple Push Notification service（经无状态 `axon-push-relay` 转发）。
    Apns,
    /// Firebase Cloud Messaging v1（经无状态 `axon-push-relay` 转发）。
    Fcm,
    /// Android 去中心化 UnifiedPush 端点（由本机 Daemon 直投 HTTP POST）。
    UnifiedPush,
    /// 自定义 HTTPS/HTTP Webhook（支持 HMAC-SHA256 签名）。
    Webhook,
}

impl PushProvider {
    /// 解析通道名称。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "apns" => Some(Self::Apns),
            "fcm" => Some(Self::Fcm),
            "unifiedpush" | "unified_push" => Some(Self::UnifiedPush),
            "webhook" => Some(Self::Webhook),
            _ => None,
        }
    }

    /// 返回协议字段固定字符串。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apns => "apns",
            Self::Fcm => "fcm",
            Self::UnifiedPush => "unifiedpush",
            Self::Webhook => "webhook",
        }
    }

    /// 是否要求推送令牌为 `http://` 或 `https://` 端点。
    #[must_use]
    pub const fn expects_http_endpoint(self) -> bool {
        matches!(self, Self::UnifiedPush | Self::Webhook)
    }
}

/// 通知文案隐私模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PushPrivacyMode {
    /// 默认安全模式：隐藏任务内容与回答摘要，只提示事件状态。
    #[default]
    Redacted,
    /// 摘要模式：附带经过截断的简短文本摘要。
    Summary,
}

impl PushPrivacyMode {
    /// 解析隐私模式名称。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "redacted" => Some(Self::Redacted),
            "summary" => Some(Self::Summary),
            _ => None,
        }
    }

    /// 返回规范字符串表示。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Redacted => "redacted",
            Self::Summary => "summary",
        }
    }
}

/// 落盘存储的完整推送设备记录（含敏感推送令牌，严禁整体序列化给外部响应）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushDeviceRecord {
    /// 客户端生成的稳定设备 ID。
    pub device_id: String,
    /// 设备展示名称。
    #[serde(default)]
    pub device_name: String,
    /// 设备平台（如 `ios`、`ipados`、`android`、`webhook`）。
    #[serde(default)]
    pub platform: String,
    /// 推送通道类型。
    pub provider: PushProvider,
    /// 设备推送令牌或直投 HTTP 端点。
    pub token: String,
    /// 可选 Webhook HMAC-SHA256 签名密钥。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
    /// 设备级覆盖隐私模式；为空时沿用全局默认策略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_mode: Option<PushPrivacyMode>,
    /// 归属 Gateway Key ID；`None` 表示由超管登记。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_key_id: Option<String>,
    /// 首次注册时间戳（毫秒）。
    pub registered_at_ms: u64,
    /// 最近一次更新时间戳（毫秒）。
    pub updated_at_ms: u64,
}

impl fmt::Debug for MobilePushDeviceRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MobilePushDeviceRecord")
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("platform", &self.platform)
            .field("provider", &self.provider)
            .field(
                "token_preview",
                &mask_push_token(self.provider, &self.token),
            )
            .field("has_webhook_secret", &self.webhook_secret.is_some())
            .field("privacy_mode", &self.privacy_mode)
            .field("owner_key_id", &self.owner_key_id)
            .finish()
    }
}

/// 面向 API 与 CLI 展示的脱敏设备摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushDeviceSummary {
    /// 设备稳定 ID。
    pub device_id: String,
    /// 设备名称。
    pub device_name: String,
    /// 平台标识。
    pub platform: String,
    /// 推送通道。
    pub provider: PushProvider,
    /// 脱敏后的令牌或端点预览。
    pub token_preview: String,
    /// 是否已配置 Webhook 签名密钥。
    pub has_webhook_secret: bool,
    /// 可选设备隐私模式覆盖。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privacy_mode: Option<PushPrivacyMode>,
    /// 归属 Key ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_key_id: Option<String>,
    /// 首次注册时间戳（毫秒）。
    pub registered_at_ms: u64,
    /// 最近更新时间戳（毫秒）。
    pub updated_at_ms: u64,
}

impl From<&MobilePushDeviceRecord> for MobilePushDeviceSummary {
    fn from(record: &MobilePushDeviceRecord) -> Self {
        Self {
            device_id: record.device_id.clone(),
            device_name: record.device_name.clone(),
            platform: record.platform.clone(),
            provider: record.provider,
            token_preview: mask_push_token(record.provider, &record.token),
            has_webhook_secret: record
                .webhook_secret
                .as_deref()
                .is_some_and(|secret| !secret.is_empty()),
            privacy_mode: record.privacy_mode,
            owner_key_id: record.owner_key_id.clone(),
            registered_at_ms: record.registered_at_ms,
            updated_at_ms: record.updated_at_ms,
        }
    }
}

/// 注册或更新推送设备的输入参数。
#[derive(Debug, Clone)]
pub struct RegisterMobilePushDeviceInput {
    /// 设备稳定 ID。
    pub device_id: String,
    /// 设备展示名称。
    pub device_name: String,
    /// 设备平台。
    pub platform: String,
    /// 推送通道类型。
    pub provider: PushProvider,
    /// 推送令牌或端点 URL。
    pub token: String,
    /// 可选 Webhook HMAC-SHA256 签名密钥。
    pub webhook_secret: Option<String>,
    /// 可选设备级隐私模式覆盖。
    pub privacy_mode: Option<PushPrivacyMode>,
}

/// 推送设备存储错误。
#[derive(Debug, Error)]
pub enum MobilePushStoreError {
    /// 参数缺失或格式非法。
    #[error("{0}")]
    InvalidInput(String),
    /// 跨 Key 越权修改或删除他人设备。
    #[error("{0}")]
    Forbidden(String),
    /// 设备数量达到上限。
    #[error("{0}")]
    LimitExceeded(String),
    /// 指定设备不存在。
    #[error("{0}")]
    NotFound(String),
    /// 底层读写或序列化失败。
    #[error("推送设备存储操作失败：{0}")]
    Storage(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoreDocument {
    version: u32,
    devices: Vec<MobilePushDeviceRecord>,
}

impl Default for StoreDocument {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            devices: Vec::new(),
        }
    }
}

/// 进程内共享的移动端推送设备存储句柄。
#[derive(Debug)]
pub struct MobilePushStore {
    path: PathBuf,
    allow_insecure_loopback: bool,
    devices: Arc<RwLock<Vec<MobilePushDeviceRecord>>>,
}

impl MobilePushStore {
    /// 从指定路径打开或初始化设备存储；缺失文件视为空表。
    ///
    /// # Errors
    ///
    /// 已有文件无法读取或 JSON 解析失败时返回 [`MobilePushStoreError::Storage`]。
    pub fn open_path(path: PathBuf) -> Result<Self, MobilePushStoreError> {
        let devices = if path.exists() {
            enforce_private_permissions(&path);
            let raw = fs::read_to_string(&path).map_err(|error| {
                axon_logger::warning(&format!(
                    "[mobile-push-store] 读取设备存储失败（{}）：{error}",
                    path.display()
                ));
                MobilePushStoreError::Storage("读取推送设备存储文件失败".to_owned())
            })?;
            let doc: StoreDocument = serde_json::from_str(&raw).map_err(|error| {
                axon_logger::warning(&format!(
                    "[mobile-push-store] 解析设备存储失败（{}）：{error}",
                    path.display()
                ));
                MobilePushStoreError::Storage("解析推送设备存储文件失败".to_owned())
            })?;
            doc.devices
        } else {
            Vec::new()
        };
        Ok(Self {
            path,
            allow_insecure_loopback: false,
            devices: Arc::new(RwLock::new(devices)),
        })
    }

    /// 显式设置是否允许将本地回环地址（如集成测试本地探针）作为回调端点。
    ///
    /// 生产环境严禁开启；默认为 `false`。
    #[must_use]
    pub const fn with_allow_insecure_loopback(mut self, allow: bool) -> Self {
        self.allow_insecure_loopback = allow;
        self
    }

    /// 按运行态根目录打开默认推送设备存储。
    ///
    /// # Errors
    ///
    /// 同 [`Self::open_path`]。
    pub fn open(runtime_root: &Path) -> Result<Self, MobilePushStoreError> {
        Self::open_path(runtime_root.join(DEFAULT_MOBILE_PUSH_STORE_RELATIVE_PATH))
    }

    /// 返回当前持久化文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 注册或更新推送设备（`actor_key_id = None` 表示超管，不受 Key 归属限制）。
    ///
    /// # Errors
    ///
    /// 参数非法、跨 Key 越权、超上限或写盘失败时返回对应错误。
    pub fn register(
        &self,
        input: RegisterMobilePushDeviceInput,
        actor_key_id: Option<&str>,
    ) -> Result<MobilePushDeviceSummary, MobilePushStoreError> {
        let normalized = validate_register_input(input, self.allow_insecure_loopback)?;
        let now = now_ms();
        let mut guard = self
            .devices
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = guard.clone();

        let summary = if let Some(existing) = next
            .iter_mut()
            .find(|item| item.device_id == normalized.device_id)
        {
            if let Some(actor) = actor_key_id
                && existing.owner_key_id.as_deref() != Some(actor)
            {
                return Err(MobilePushStoreError::Forbidden(
                    "无权覆盖其他 Gateway Key 登记的推送设备".to_owned(),
                ));
            }
            existing.device_name = normalized.device_name;
            existing.platform = normalized.platform;
            existing.provider = normalized.provider;
            existing.token = normalized.token;
            existing.webhook_secret = if normalized.provider == PushProvider::Webhook {
                match normalized.webhook_secret {
                    Some(secret) if !secret.is_empty() => Some(secret),
                    Some(_) => None,
                    None => existing.webhook_secret.clone(),
                }
            } else {
                None
            };
            existing.privacy_mode = normalized.privacy_mode;
            if actor_key_id.is_some() {
                existing.owner_key_id = actor_key_id.map(str::to_owned);
            }
            existing.updated_at_ms = now;
            MobilePushDeviceSummary::from(&*existing)
        } else {
            if next.len() >= MAX_PUSH_DEVICES {
                return Err(MobilePushStoreError::LimitExceeded(format!(
                    "已达到最大推送设备数量上限（{MAX_PUSH_DEVICES} 台）"
                )));
            }
            let record = MobilePushDeviceRecord {
                device_id: normalized.device_id,
                device_name: normalized.device_name,
                platform: normalized.platform,
                provider: normalized.provider,
                token: normalized.token,
                webhook_secret: if normalized.provider == PushProvider::Webhook {
                    normalized
                        .webhook_secret
                        .filter(|secret| !secret.is_empty())
                } else {
                    None
                },
                privacy_mode: normalized.privacy_mode,
                owner_key_id: actor_key_id.map(str::to_owned),
                registered_at_ms: now,
                updated_at_ms: now,
            };
            let summary = MobilePushDeviceSummary::from(&record);
            next.push(record);
            summary
        };

        self.save_locked(&next)?;
        *guard = next;
        Ok(summary)
    }

    /// 注销指定设备（普通 Key 只能注销自己名下设备）。
    ///
    /// # Errors
    ///
    /// 设备不存在、跨 Key 越权或写盘失败时返回对应错误。
    pub fn unregister(
        &self,
        device_id: &str,
        actor_key_id: Option<&str>,
    ) -> Result<(), MobilePushStoreError> {
        let target_id = device_id.trim();
        if target_id.is_empty() {
            return Err(MobilePushStoreError::InvalidInput(
                "deviceId 不能为空".to_owned(),
            ));
        }

        let mut guard = self
            .devices
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(index) = guard.iter().position(|item| item.device_id == target_id) else {
            return Err(MobilePushStoreError::NotFound(format!(
                "推送设备 {target_id} 不存在"
            )));
        };
        if let Some(actor) = actor_key_id
            && guard[index].owner_key_id.as_deref() != Some(actor)
        {
            return Err(MobilePushStoreError::Forbidden(
                "无权注销其他 Gateway Key 登记的推送设备".to_owned(),
            ));
        }
        let mut next = guard.clone();
        next.remove(index);
        self.save_locked(&next)?;
        *guard = next;
        Ok(())
    }

    /// 列出脱敏后的设备摘要（普通 Key 仅见自己名下设备）。
    #[must_use]
    pub fn list_summaries(&self, actor_key_id: Option<&str>) -> Vec<MobilePushDeviceSummary> {
        let guard = self
            .devices
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .filter(|record| matches_actor(record, actor_key_id))
            .map(MobilePushDeviceSummary::from)
            .collect()
    }

    /// 列出供后台事件分发器使用的完整设备清单。
    #[must_use]
    pub fn list_devices_for_dispatch(&self) -> Vec<MobilePushDeviceRecord> {
        let guard = self
            .devices
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }

    /// 供测试推送接口解析目标设备集合，同时强制校验 Key 归属权限。
    ///
    /// # Errors
    ///
    /// 指定了不存在的 `device_id` 或越权访问他人设备时返回对应错误。
    pub fn list_devices_for_actor(
        &self,
        actor_key_id: Option<&str>,
        device_id: Option<&str>,
    ) -> Result<Vec<MobilePushDeviceRecord>, MobilePushStoreError> {
        let guard = self
            .devices
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(target_id) = device_id.map(str::trim).filter(|id| !id.is_empty()) {
            let Some(record) = guard.iter().find(|item| item.device_id == target_id) else {
                return Err(MobilePushStoreError::NotFound(format!(
                    "推送设备 {target_id} 不存在"
                )));
            };
            if !matches_actor(record, actor_key_id) {
                return Err(MobilePushStoreError::Forbidden(
                    "无权访问其他 Gateway Key 登记的推送设备".to_owned(),
                ));
            }
            return Ok(vec![record.clone()]);
        }
        Ok(guard
            .iter()
            .filter(|record| matches_actor(record, actor_key_id))
            .cloned()
            .collect())
    }

    fn save_locked(&self, devices: &[MobilePushDeviceRecord]) -> Result<(), MobilePushStoreError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|error| {
                axon_logger::warning(&format!(
                    "[mobile-push-store] 创建存储目录失败（{}）：{error}",
                    parent.display()
                ));
                MobilePushStoreError::Storage("创建推送设备存储目录失败".to_owned())
            })?;
        }
        let doc = StoreDocument {
            version: STORE_VERSION,
            devices: devices.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|error| {
            axon_logger::warning(&format!("[mobile-push-store] 序列化设备清单失败：{error}"));
            MobilePushStoreError::Storage("序列化推送设备清单失败".to_owned())
        })?;
        let tmp_name = format!(
            "{}.{}.{}.tmp",
            self.path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("mobile-push-devices.json"),
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        );
        let tmp_path = self.path.with_file_name(tmp_name);
        write_private_file(&tmp_path, &bytes).map_err(|error| {
            let _ = fs::remove_file(&tmp_path);
            axon_logger::warning(&format!(
                "[mobile-push-store] 写入临时文件失败（{}）：{error}",
                tmp_path.display()
            ));
            MobilePushStoreError::Storage("写入推送设备存储临时文件失败".to_owned())
        })?;
        if let Err(rename_error) = fs::rename(&tmp_path, &self.path) {
            if let Err(fallback_error) = write_private_file(&self.path, &bytes) {
                let _ = fs::remove_file(&tmp_path);
                axon_logger::warning(&format!(
                    "[mobile-push-store] 替换存储文件失败（{}）：rename={rename_error}, fallback={fallback_error}",
                    self.path.display()
                ));
                return Err(MobilePushStoreError::Storage(
                    "保存推送设备存储文件失败".to_owned(),
                ));
            }
            let _ = fs::remove_file(&tmp_path);
        }
        enforce_private_permissions(&self.path);
        Ok(())
    }
}

fn matches_actor(record: &MobilePushDeviceRecord, actor_key_id: Option<&str>) -> bool {
    match actor_key_id {
        None => true,
        Some(actor) => record.owner_key_id.as_deref() == Some(actor),
    }
}

fn validate_register_input(
    input: RegisterMobilePushDeviceInput,
    allow_insecure_loopback: bool,
) -> Result<RegisterMobilePushDeviceInput, MobilePushStoreError> {
    let device_id = input.device_id.trim().to_owned();
    if device_id.is_empty()
        || device_id.len() > MAX_DEVICE_ID_BYTES
        || device_id.chars().any(char::is_control)
    {
        return Err(MobilePushStoreError::InvalidInput(
            "deviceId 不能为空、不能超过 128 字节且不能包含控制字符".to_owned(),
        ));
    }

    let token = input.token.trim().to_owned();
    if token.is_empty() || token.len() > MAX_TOKEN_BYTES || token.chars().any(char::is_control) {
        return Err(MobilePushStoreError::InvalidInput(
            "推送令牌或回调端点不能为空且格式须有效".to_owned(),
        ));
    }

    if input.provider.expects_http_endpoint() {
        super::mobile_push_ssrf::validate_push_endpoint_url(&token, allow_insecure_loopback)
            .map_err(MobilePushStoreError::InvalidInput)?;
    }

    let device_name = {
        let trimmed = input.device_name.trim();
        if trimmed.len() > MAX_DEVICE_NAME_BYTES || trimmed.chars().any(char::is_control) {
            return Err(MobilePushStoreError::InvalidInput(
                "deviceName 不能超过 128 字节且不能包含控制字符".to_owned(),
            ));
        }
        if trimmed.is_empty() {
            device_id.clone()
        } else {
            trimmed.to_owned()
        }
    };

    let platform = {
        let trimmed = input.platform.trim();
        if trimmed.len() > MAX_PLATFORM_BYTES || trimmed.chars().any(char::is_control) {
            return Err(MobilePushStoreError::InvalidInput(
                "platform 不能超过 32 字节且不能包含控制字符".to_owned(),
            ));
        }
        if trimmed.is_empty() {
            match input.provider {
                PushProvider::Apns => "ios".to_owned(),
                PushProvider::Fcm | PushProvider::UnifiedPush => "android".to_owned(),
                PushProvider::Webhook => "webhook".to_owned(),
            }
        } else {
            trimmed.to_owned()
        }
    };

    let webhook_secret = match input.webhook_secret {
        Some(secret) => {
            let trimmed = secret.trim().to_owned();
            if trimmed.len() > MAX_WEBHOOK_SECRET_BYTES || trimmed.chars().any(char::is_control) {
                return Err(MobilePushStoreError::InvalidInput(
                    "webhookSecret 不能超过 512 字节且不能包含控制字符".to_owned(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };

    Ok(RegisterMobilePushDeviceInput {
        device_id,
        device_name,
        platform,
        provider: input.provider,
        token,
        webhook_secret,
        privacy_mode: input.privacy_mode,
    })
}

/// 生成不含完整敏感凭据的脱敏令牌预览文本。
#[must_use]
pub fn mask_push_token(provider: PushProvider, token: &str) -> String {
    let trimmed = token.trim();
    if provider.expects_http_endpoint()
        && let Ok(parsed) = Url::parse(trimmed)
        && let Some(host) = parsed.host_str()
    {
        let path_trimmed = parsed.path().trim_start_matches('/');
        let path_chars: Vec<char> = path_trimmed.chars().collect();
        if path_chars.len() > 10 {
            let tail: String = path_chars[path_chars.len() - 4..].iter().collect();
            return format!("{}://{host}/...{tail}", parsed.scheme());
        }
        return format!("{}://{host}/***", parsed.scheme());
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 12 {
        return "***".to_owned();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

#[cfg(test)]
#[path = "mobile_push_store_tests.rs"]
mod tests;

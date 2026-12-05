//! Gateway Key 审计流水：把一次签发或吊销追加进 JSONL，不写明文也不写摘要。
//!
//! 单独成篇的两个理由：审计是追加式旁路，读它的人不是 Key 存储；主库已经抵着单文件
//! 行数上限，把这一段挪出来既守住上限，也让「谁在什么时候动过哪把 Key」只有一份实现。

use std::fs;
use std::io::Write;

use super::gateway_keys_primitives::{now_ms, open_append_private};
use super::{GatewayKeyError, GatewayKeyStore, KeyOrigin};

impl GatewayKeyStore {
    /// 追加一行审计；不写明文也不写摘要。
    pub(super) fn append_audit(
        &self,
        action: &str,
        id: &str,
        label: &str,
        origin: &KeyOrigin,
    ) -> Result<(), GatewayKeyError> {
        if let Some(parent) = self.audit_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                GatewayKeyError::Audit(format!("{}：{error}", parent.display()))
            })?;
        }
        let line = serde_json::json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "timeMs": now_ms(),
            "action": action,
            "id": id,
            "label": label,
            "source": origin.source,
            "actor": origin.actor,
            // 对端地址尽力而为：拿不到就是 null，不猜、不填占位。
            "peer": origin.peer,
        });
        let mut text = serde_json::to_string(&line)
            .map_err(|_error| GatewayKeyError::Audit("序列化失败".to_owned()))?;
        text.push('\n');
        let mut file = open_append_private(&self.audit_path).map_err(|error| {
            GatewayKeyError::Audit(format!("{}：{error}", self.audit_path.display()))
        })?;
        file.write_all(text.as_bytes()).map_err(|error| {
            GatewayKeyError::Audit(format!("{}：{error}", self.audit_path.display()))
        })?;
        Ok(())
    }
}

//! `axon gateway push`：查看已登记的移动端推送设备摘要（脱敏输出）。

use super::*;

use axon_daemon::{MobilePushDeviceSummary, MobilePushStore};
use unicode_width::UnicodeWidthStr;

/// `axon gateway push` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct GatewayPushCommand {
    /// 子命令。
    #[command(subcommand)]
    pub command: GatewayPushSubcommand,
}

/// `axon gateway push` 子命令集合。
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum GatewayPushSubcommand {
    /// 列出已登记的移动端推送设备摘要（不显示原始 Token 与密钥）。
    Devices(GatewayPushDevicesCommand),
}

/// `axon gateway push devices` 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct GatewayPushDevicesCommand {
    /// 输出格式；缺省时沿用全局 `--format`。
    #[arg(long, value_enum)]
    pub format: Option<OutputFormat>,
}

pub(super) fn run_push(
    format: OutputFormat,
    config_path: Option<&Path>,
    command: &GatewayPushCommand,
) -> CliRunResult {
    match &command.command {
        GatewayPushSubcommand::Devices(cmd) => {
            run_devices(cmd.format.unwrap_or(format), config_path)
        }
    }
}

fn run_devices(format: OutputFormat, config_path: Option<&Path>) -> CliRunResult {
    let resolved_path = match resolved_config_path(config_path) {
        Ok(path) => path,
        Err(error) => return cli_error(error),
    };
    let loaded = match ConfigLoader::load_from_path(&resolved_path) {
        Ok(loaded) => loaded,
        Err(error) => return cli_error(format!("加载配置失败：{error:?}")),
    };
    let root = match crate::runtime_paths::runtime_axon_root_path(&resolved_path) {
        Ok(root) => root,
        Err(error) => return cli_error(error),
    };
    let store = match MobilePushStore::open(&root) {
        Ok(store) => store,
        Err(error) => return cli_error(error.to_string()),
    };
    let devices = store.list_summaries(None);
    let push_enabled = loaded.config.remote.push.enabled;
    let default_privacy = loaded.config.remote.push.default_privacy_mode;

    match format {
        OutputFormat::Json => json_result(&serde_json::json!({
            "pushEnabled": push_enabled,
            "defaultPrivacyMode": default_privacy,
            "devices": devices,
        })),
        OutputFormat::Text => CliRunResult {
            exit_code: 0,
            stdout: render_devices_table(push_enabled, &default_privacy, &devices),
            stderr: String::new(),
        },
    }
}

fn render_devices_table(
    push_enabled: bool,
    default_privacy: &str,
    devices: &[MobilePushDeviceSummary],
) -> String {
    let mut out = format!(
        "移动端推送：{}\n默认隐私模式：{}\n\n",
        if push_enabled {
            "已启用"
        } else {
            "未启用"
        },
        default_privacy
    );
    if devices.is_empty() {
        out.push_str("暂无已登记的推送设备。\n");
        return out;
    }

    let headers = ["设备 ID", "名称", "平台", "通道", "隐私模式", "令牌预览"];
    let rows: Vec<[String; 6]> = devices
        .iter()
        .map(|device| {
            [
                device.device_id.clone(),
                device.device_name.clone(),
                device.platform.clone(),
                device.provider.as_str().to_owned(),
                device
                    .privacy_mode
                    .map(|mode| mode.as_str().to_owned())
                    .unwrap_or_else(|| "默认".to_owned()),
                device.token_preview.clone(),
            ]
        })
        .collect();

    let mut widths = headers.map(UnicodeWidthStr::width);
    for row in &rows {
        for (idx, cell) in row.iter().enumerate() {
            widths[idx] = widths[idx].max(cell.width());
        }
    }

    write_row(&mut out, &headers, &widths);
    for row in &rows {
        let refs = row.each_ref().map(String::as_str);
        write_row(&mut out, &refs, &widths);
    }
    out
}

fn write_row(out: &mut String, cols: &[&str; 6], widths: &[usize; 6]) {
    for (idx, col) in cols.iter().enumerate() {
        if idx > 0 {
            out.push_str("  ");
        }
        out.push_str(col);
        if idx + 1 < cols.len() {
            let pad = widths[idx].saturating_sub(col.width());
            for _ in 0..pad {
                out.push(' ');
            }
        }
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_daemon::{PushPrivacyMode, PushProvider, RegisterMobilePushDeviceInput};

    #[test]
    fn gateway_push_devices_renders_masked_json_and_text() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(&cfg, "[remote.push]\nenabled = true\n").unwrap();

        let store = MobilePushStore::open(dir.path()).unwrap();
        store
            .register(
                RegisterMobilePushDeviceInput {
                    device_id: "ipad-pro".to_owned(),
                    device_name: "My iPad".to_owned(),
                    platform: "ipados".to_owned(),
                    provider: PushProvider::Apns,
                    token: "super-secret-apns-token-0123456789".to_owned(),
                    webhook_secret: None,
                    privacy_mode: Some(PushPrivacyMode::Redacted),
                },
                None,
            )
            .unwrap();

        let cmd = GatewayPushCommand {
            command: GatewayPushSubcommand::Devices(GatewayPushDevicesCommand { format: None }),
        };
        let text_out = run_push(OutputFormat::Text, Some(&cfg), &cmd);
        assert_eq!(text_out.exit_code, 0);
        assert!(text_out.stdout.contains("ipad-pro"));
        assert!(
            !text_out
                .stdout
                .contains("super-secret-apns-token-0123456789")
        );

        let json_out = run_push(OutputFormat::Json, Some(&cfg), &cmd);
        assert_eq!(json_out.exit_code, 0);
        let parsed: serde_json::Value = serde_json::from_str(&json_out.stdout).unwrap();
        assert_eq!(parsed["pushEnabled"], serde_json::json!(true));
        assert_eq!(parsed["devices"].as_array().unwrap().len(), 1);
    }
}

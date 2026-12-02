//! 设置内的 MCP 配置、技能清单与人设/行为文档网关读写。
//!
//! 本模块仅包含经网关读写的纯跨端接口，桌面本机打开目录/文件能力留在 `axon-desktop`。

use std::collections::BTreeMap;

use axon_config::ConfigLoader;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::config_gateway::{self, DOCUMENTS_PATH_PREFIX, MCP_CONFIG_PATH, SKILLS_PATH};

/// 人设文件名。
const SOUL_FILE: &str = "SOUL.md";
/// 行为约束文件名。
const AGENTS_FILE: &str = "AGENTS.md";

/// 一台 MCP 服务器的界面视图；只透出环境变量名，不含任何值。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerDto {
    /// 服务器名称。
    pub name: String,
    /// 传输类型：stdio 或 http。
    pub kind: String,
    /// stdio 启动命令。
    pub command: String,
    /// stdio 启动参数。
    pub args: Vec<String>,
    /// http 端点地址。
    pub url: String,
    /// 环境变量名清单，值不回传。
    pub env_keys: Vec<String>,
}

/// 一台 MCP 服务器的写入入参。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct McpServerInput {
    /// 服务器名称。
    pub name: String,
    /// 传输类型。
    pub kind: String,
    /// stdio 启动命令。
    pub command: String,
    /// stdio 启动参数，多行文本按行拆分。
    pub args: Vec<String>,
    /// http 端点地址。
    pub url: String,
    /// 本次输入的键值；值为空串表示保留已有值。
    pub env: BTreeMap<String, String>,
}

/// 读取 MCP 配置回执：原文（可缺）与服务器清单。
fn decode_mcp_receipt(receipt: &Value) -> Result<(Option<String>, Vec<McpServerDto>), String> {
    let raw = receipt
        .get("raw")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let servers = match receipt.get("servers").and_then(Value::as_array) {
        Some(items) => decode_servers(items)?,
        None => match receipt.as_array() {
            Some(items) => decode_servers(items)?,
            None => match raw.as_deref() {
                Some(text) => project_document(&parse_mcp_document(text)?),
                None => {
                    return Err("后台服务回执不是预期的 JSON 结构：缺少 servers".to_string());
                }
            },
        },
    };
    Ok((raw, servers))
}

fn decode_servers(items: &[Value]) -> Result<Vec<McpServerDto>, String> {
    items.iter().cloned().map(config_gateway::decode).collect()
}

fn project_document(document: &Value) -> Vec<McpServerDto> {
    servers_map(document)
        .iter()
        .map(|(name, entry)| project_server(name, entry))
        .collect()
}

fn parse_mcp_document(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim_start_matches('\u{feff}');
    if trimmed.trim().is_empty() {
        return Ok(json!({ "mcpServers": {} }));
    }
    let parsed: Value =
        serde_json::from_str(trimmed).map_err(|error| format!("MCP 配置不是合法 JSON：{error}"))?;
    if parsed.get("mcpServers").is_none() {
        return Err("MCP 配置缺少 mcpServers 字段".to_string());
    }
    Ok(parsed)
}

fn servers_map(document: &Value) -> Map<String, Value> {
    document
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn project_server(name: &str, entry: &Value) -> McpServerDto {
    let string_of = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let args = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut env_keys: Vec<String> = entry
        .get("env")
        .and_then(Value::as_object)
        .map(|items| items.keys().cloned().collect())
        .unwrap_or_default();
    env_keys.sort();

    McpServerDto {
        name: name.to_string(),
        kind: {
            let declared = string_of("type");
            if declared.is_empty() {
                "stdio".to_string()
            } else {
                declared
            }
        },
        command: string_of("command"),
        args,
        url: string_of("url"),
        env_keys,
    }
}

/// 列出 MCP 服务器。
///
/// # Errors
///
/// 网关不可达、凭据不匹配或后台服务版本过旧。
pub fn mcp_list() -> Result<Vec<McpServerDto>, String> {
    let receipt = config_gateway::get_json(MCP_CONFIG_PATH)?;
    let (_, mut servers) = decode_mcp_receipt(&receipt)?;
    servers.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(servers)
}

fn build_server(input: &McpServerInput, previous: Option<&Value>) -> Result<Value, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("MCP 服务器名称不能为空".to_string());
    }
    let kind = if input.kind.trim().is_empty() {
        "stdio"
    } else {
        input.kind.trim()
    };

    let mut entry = Map::new();
    entry.insert("type".to_string(), Value::String(kind.to_string()));

    if kind == "http" {
        let url = input.url.trim();
        if url.is_empty() {
            return Err("HTTP 类型的 MCP 服务器必须填写地址".to_string());
        }
        entry.insert("url".to_string(), Value::String(url.to_string()));
    } else {
        let command = input.command.trim();
        if command.is_empty() {
            return Err("stdio 类型的 MCP 服务器必须填写启动命令".to_string());
        }
        entry.insert("command".to_string(), Value::String(command.to_string()));
        let args: Vec<Value> = input
            .args
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(|value| Value::String(value.to_string()))
            .collect();
        if !args.is_empty() {
            entry.insert("args".to_string(), Value::Array(args));
        }
    }

    let previous_env = previous
        .and_then(|value| value.get("env"))
        .and_then(Value::as_object);
    let mut env = Map::new();
    for (key, value) in &input.env {
        let trimmed_key = key.trim();
        if trimmed_key.is_empty() {
            continue;
        }
        let trimmed_value = value.trim();
        if !trimmed_value.is_empty() {
            env.insert(
                trimmed_key.to_string(),
                Value::String(trimmed_value.to_string()),
            );
            continue;
        }
        if let Some(existing) = previous_env.and_then(|items| items.get(trimmed_key)) {
            env.insert(trimmed_key.to_string(), existing.clone());
        }
    }
    if !env.is_empty() {
        entry.insert("env".to_string(), Value::Object(env));
    }

    Ok(Value::Object(entry))
}

fn edit_mcp_config(
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    let receipt = config_gateway::get_json(MCP_CONFIG_PATH)?;
    let (raw, _) = decode_mcp_receipt(&receipt)?;
    let Some(raw) = raw else {
        return Err(
            "后台服务没有提供 MCP 配置原文，无法安全保存（请升级后台服务后再试）".to_string(),
        );
    };
    let mut document = parse_mcp_document(&raw)?;
    let mut servers = servers_map(&document);
    edit(&mut servers)?;
    document["mcpServers"] = Value::Object(servers);
    let text = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("序列化 MCP 配置失败：{error}"))?;
    let receipt =
        config_gateway::put_json(MCP_CONFIG_PATH, &json!({ "raw": format!("{text}\n") }))?;
    decode_mcp_receipt(&receipt).map(|_| ())
}

/// 新增或更新一台 MCP 服务器。
///
/// # Errors
///
/// 入参不合法、同名冲突、网关不可达或后台服务版本过旧。
pub fn mcp_upsert(input: McpServerInput, original_name: Option<String>) -> Result<(), String> {
    edit_mcp_config(move |servers| {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err("MCP 服务器名称不能为空".to_string());
        }
        let previous_name = original_name
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| name.clone());

        if previous_name != name && servers.contains_key(&name) {
            return Err(format!("已存在同名 MCP 服务器：{name}"));
        }

        let built = build_server(&input, servers.get(&previous_name))?;
        servers.remove(&previous_name);
        servers.insert(name, built);
        Ok(())
    })
}

/// 移除一台 MCP 服务器。
///
/// # Errors
///
/// 服务器不存在、网关不可达或后台服务版本过旧。
pub fn mcp_remove(name: String) -> Result<(), String> {
    edit_mcp_config(|servers| {
        if servers.remove(name.trim()).is_none() {
            return Err(format!("MCP 服务器不存在：{name}"));
        }
        Ok(())
    })
}

/// 以完整 JSON 配置新增或更新一台 MCP 服务器。
///
/// # Errors
///
/// 入参不是合法 JSON 对象、网关不可达或后台服务版本过旧。
pub fn mcp_upsert_raw(name: String, entry_json: String) -> Result<(), String> {
    let trimmed_name = name.trim().to_string();
    if trimmed_name.is_empty() {
        return Err("MCP 服务器名称不能为空".to_string());
    }
    let parsed: Value = serde_json::from_str(entry_json.trim())
        .map_err(|error| format!("配置不是合法 JSON：{error}"))?;
    if !parsed.is_object() {
        return Err("配置必须是 JSON 对象".to_string());
    }
    edit_mcp_config(move |servers| {
        servers.insert(trimmed_name, parsed);
        Ok(())
    })
}

/// 一项技能。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDto {
    /// 目录名，同时作为稳定标识。
    pub id: String,
    /// 技能显示名称。
    pub name: String,
    /// 技能说明。
    pub description: String,
    /// 技能目录绝对路径。
    pub path: String,
    /// 技能描述文件绝对路径；不存在时为空。
    pub entry_path: String,
}

/// 列出已安装技能。
///
/// # Errors
///
/// 网关不可达、凭据不匹配或后台服务版本过旧。
pub fn skills_list() -> Result<Vec<SkillDto>, String> {
    let receipt = config_gateway::get_json(SKILLS_PATH)?;
    let items = receipt
        .get("skills")
        .and_then(Value::as_array)
        .or_else(|| receipt.as_array())
        .ok_or_else(|| "后台服务回执不是预期的 JSON 结构：缺少 skills".to_string())?;
    let mut skills: Vec<SkillDto> = items
        .iter()
        .cloned()
        .map(config_gateway::decode)
        .collect::<Result<Vec<SkillDto>, String>>()?;
    skills.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(skills)
}

fn skill_remove_path(id: &str) -> Result<String, String> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed != id
        || trimmed.starts_with('.')
        || trimmed.contains(['/', '\\', '\0'])
    {
        return Err("技能标识不合法：只接受技能根下的单层目录名".to_string());
    }
    Ok(format!(
        "{SKILLS_PATH}/{}",
        crate::workspace_files_gateway::percent_encode(trimmed)
    ))
}

/// 移除（删除）一个技能目录。
///
/// # Errors
///
/// 标识不合法、技能不存在、网关不可达或后台服务不含该路由。
pub fn skills_remove(id: String) -> Result<(), String> {
    let path = skill_remove_path(&id)?;
    let receipt = crate::gateway::delete_json_at(&path)?;
    if receipt.get("removed").and_then(Value::as_str) != Some(id.trim()) {
        return Err("后台服务回执与本次移除的技能不一致，删除可能未生效".to_string());
    }
    Ok(())
}

/// 文本类文档的读取结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentTextDto {
    /// 文档内容；文件不存在时为空串。
    pub content: String,
    /// 文档在本机的绝对路径；云端档案下为空串。
    pub path: String,
    /// 文件是否已存在。
    pub exists: bool,
}

fn document_file(id: &str) -> Result<&'static str, String> {
    match id {
        "soul" => Ok(SOUL_FILE),
        "agents" => Ok(AGENTS_FILE),
        _ => Err(format!("不支持的文档：{id}")),
    }
}

fn document_local_path(file_name: &str) -> String {
    let is_local = crate::connection::runtime()
        .active()
        .is_some_and(|entry| !entry.profile.is_cloud());
    if !is_local {
        return String::new();
    }
    ConfigLoader::default_user_axon_root_path()
        .map(|root| root.join(file_name).to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 读取人设或行为准则文档。
///
/// # Errors
///
/// 不支持的文档标识、网关不可达或后台服务版本过旧。
pub fn document_read(id: String) -> Result<DocumentTextDto, String> {
    let file_name = document_file(&id)?;
    let receipt = config_gateway::get_json(&format!("{DOCUMENTS_PATH_PREFIX}{id}"))?;
    let content = config_gateway::string_field(&receipt, "text")?;
    Ok(DocumentTextDto {
        exists: !content.is_empty(),
        content,
        path: document_local_path(file_name),
    })
}

/// 写入人设或行为准则文档。
///
/// # Errors
///
/// 不支持的文档标识、正文为空、网关不可达或后台服务版本过旧。
pub fn document_write(id: String, content: String) -> Result<(), String> {
    document_file(&id)?;
    if content.trim().is_empty() {
        return Err("文档内容不能为空".to_string());
    }
    let receipt = config_gateway::put_json(
        &format!("{DOCUMENTS_PATH_PREFIX}{id}"),
        &json!({ "text": content }),
    )?;
    if config_gateway::string_field(&receipt, "text")?
        .trim()
        .is_empty()
    {
        return Err("后台服务回执的正文为空，写入可能未生效".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::{
        McpServerInput, build_server, decode_mcp_receipt, project_server, skill_remove_path,
    };

    #[test]
    fn server_projection_never_exposes_env_values() {
        let entry = json!({
            "type": "stdio",
            "command": "npx",
            "args": ["-y", "pkg"],
            "env": { "SECRET_KEY": "sk-should-never-leak" }
        });
        let dto = project_server("demo", &entry);
        assert_eq!(dto.env_keys, vec!["SECRET_KEY".to_string()]);
        let serialized = serde_json::to_string(&dto).expect("投影结果必须可序列化");
        assert!(
            !serialized.contains("sk-should-never-leak"),
            "投影结果绝不能携带环境变量值"
        );
    }

    #[test]
    fn receipt_accepts_both_the_list_and_the_raw_document() {
        let both = json!({
            "raw": "{\"mcpServers\":{\"demo\":{\"type\":\"stdio\",\"command\":\"npx\"}}}",
            "servers": [{"name": "demo", "kind": "stdio", "command": "npx", "args": [], "url": "", "env_keys": []}]
        });
        let (raw, servers) = decode_mcp_receipt(&both).expect("带清单的回执必须可解析");
        assert!(raw.is_some(), "原文必须保留，写入路径要用它保值");
        assert_eq!(servers.len(), 1);

        let raw_only = json!({
            "raw": "{\"mcpServers\":{\"demo\":{\"type\":\"stdio\",\"command\":\"npx\"}}}"
        });
        let (_, servers) = decode_mcp_receipt(&raw_only).expect("只回原文时必须能投影出清单");
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "demo");

        assert!(decode_mcp_receipt(&json!({ "other": 1 })).is_err());
    }

    #[test]
    fn empty_env_input_keeps_the_existing_secret() {
        let mut env = BTreeMap::new();
        env.insert("SECRET_KEY".to_string(), String::new());
        let input = McpServerInput {
            name: "demo".to_string(),
            kind: "stdio".to_string(),
            command: "npx".to_string(),
            env,
            ..McpServerInput::default()
        };
        let previous = json!({ "env": { "SECRET_KEY": "sk-existing" } });
        let built = build_server(&input, Some(&previous)).expect("合法入参必须能建出条目");
        assert_eq!(built["env"]["SECRET_KEY"], "sk-existing");
    }

    #[test]
    fn http_server_requires_an_address() {
        let input = McpServerInput {
            name: "demo".to_string(),
            kind: "http".to_string(),
            ..McpServerInput::default()
        };
        assert!(build_server(&input, None).is_err());
    }

    #[test]
    fn skill_removal_path_encodes_the_identifier_and_rejects_escapes() {
        assert_eq!(
            skill_remove_path("web-search").expect("合法标识必须能拼出路由"),
            "/api/v1/skills/web-search"
        );
        assert_eq!(
            skill_remove_path("工作区 工具").expect("中文与空格必须编码"),
            "/api/v1/skills/%E5%B7%A5%E4%BD%9C%E5%8C%BA%20%E5%B7%A5%E5%85%B7"
        );
        for illegal in [
            "",
            " ",
            "..",
            ".revisions",
            "a/b",
            "a\\b",
            " trailing",
            "trailing ",
        ] {
            assert!(
                skill_remove_path(illegal).is_err(),
                "{illegal:?} 不是技能根下的单层目录名，必须被拒绝"
            );
        }
    }
}

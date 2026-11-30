//! 附件引用回填：扫描存活历史，产出 `(owner, sha256)` 全集。
//!
//! 只读三处载体：thread 分片事件、会话归档窗口、thread 事件正文。任一文件读不出来
//! 都视为整轮失败（返回错误），绝不在「知识不完整」的前提下回收文件。

use std::{collections::BTreeSet, fs, path::Path};

use super::*;

/// 历史事件正文目录名；与 `thread_event_body` 同源口径。
pub(super) const THREAD_BODY_DIR_NAME: &str = "thread-bodies";

/// 会话上下文根目录名。
const SESSIONS_DIR_NAME: &str = "sessions";

/// 归档窗口子目录名；与 agent runtime 同源常量。
const ARCHIVED_HISTORY_DIR_NAME: &str = axon_agent_runtime::ARCHIVED_HISTORY_DIR_NAME;

/// 引用前缀与后缀，与 `AttachmentIngressRuntime::project_for_model` 同源口径。
const ARCHIVE_REF_PREFIX: &[u8] = b"blobs/";

const ARCHIVE_REF_SUFFIX: &[u8] = b".blob";

/// 扫描存活历史，产出 `(owner, sha256)` 全集。
///
/// 覆盖三类载体：thread 分片事件、会话归档窗口、thread 事件正文。任一文件读不出来都
/// 视为整轮回填失败（返回错误），绝不在「知识不完整」的前提下回收文件。
pub(super) fn collect_history_refs(root: &Path) -> Result<BTreeSet<(String, String)>, String> {
    let mut rows = BTreeSet::new();
    let threads_dir = axon_session::JsonlThreadEventStore::path(root);
    collect_thread_shards(&threads_dir, &mut rows)?;
    collect_thread_bodies(&threads_dir, &mut rows)?;
    collect_archived_windows(&root.join(SESSIONS_DIR_NAME), &mut rows)?;
    Ok(rows)
}

fn collect_thread_shards(
    threads_dir: &Path,
    rows: &mut BTreeSet<(String, String)>,
) -> Result<(), String> {
    if !threads_dir.is_dir() {
        return Ok(());
    }
    let entries =
        fs::read_dir(threads_dir).map_err(|error| format!("读取 thread 分片目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取 thread 分片条目失败：{error}"))?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("jsonl") {
            continue;
        }
        let owner = path
            .file_stem()
            .and_then(|value| value.to_str())
            .map(owner_from_shard_stem)
            .unwrap_or_else(|| format!("thread:{}", path.display()));
        let bytes = fs::read(&path)
            .map_err(|error| format!("读取 thread 分片 {} 失败：{error}", path.display()))?;
        collect_refs_from_bytes(&bytes, &owner, rows);
    }
    Ok(())
}

/// thread 事件正文按「一行一帧」压缩存放，解压后与分片同样做文本扫描。
fn collect_thread_bodies(
    threads_dir: &Path,
    rows: &mut BTreeSet<(String, String)>,
) -> Result<(), String> {
    let bodies = threads_dir
        .parent()
        .map(|parent| parent.join(THREAD_BODY_DIR_NAME))
        .unwrap_or_else(|| threads_dir.join(THREAD_BODY_DIR_NAME));
    if !bodies.is_dir() {
        return Ok(());
    }
    let entries =
        fs::read_dir(&bodies).map_err(|error| format!("读取 thread 正文目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取 thread 正文条目失败：{error}"))?;
        let directory = entry.path();
        if !directory.is_dir() {
            continue;
        }
        let owner = directory
            .file_name()
            .and_then(|value| value.to_str())
            .map(|name| decode_hex(name).unwrap_or_else(|| format!("thread-body:{name}")))
            .unwrap_or_else(|| format!("thread-body:{}", directory.display()));
        let files = fs::read_dir(&directory)
            .map_err(|error| format!("读取 thread 正文文件失败：{error}"))?;
        for file in files {
            let file = file.map_err(|error| format!("读取 thread 正文文件失败：{error}"))?;
            let path = file.path();
            if !path.is_file() {
                continue;
            }
            let bytes = fs::read(&path)
                .map_err(|error| format!("读取 thread 正文 {} 失败：{error}", path.display()))?;
            let scan = axon_eventlog::scan_frames(&bytes)
                .map_err(|error| format!("扫描 thread 正文 {} 失败：{error}", path.display()))?;
            for span in scan.frames {
                let plain =
                    axon_eventlog::decode_frame(&bytes[span.start..span.end]).map_err(|error| {
                        format!("解压 thread 正文 {} 失败：{error}", path.display())
                    })?;
                collect_refs_from_bytes(&plain, &owner, rows);
            }
        }
    }
    Ok(())
}

fn collect_archived_windows(
    sessions_dir: &Path,
    rows: &mut BTreeSet<(String, String)>,
) -> Result<(), String> {
    if !sessions_dir.is_dir() {
        return Ok(());
    }
    let sessions =
        fs::read_dir(sessions_dir).map_err(|error| format!("读取会话目录失败：{error}"))?;
    for session in sessions {
        let session = session.map_err(|error| format!("读取会话目录条目失败：{error}"))?;
        let directory = session.path();
        if !directory.is_dir() {
            continue;
        }
        let Some(owner) = directory
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        let archived = directory.join(ARCHIVED_HISTORY_DIR_NAME);
        if !archived.is_dir() {
            continue;
        }
        let files =
            fs::read_dir(&archived).map_err(|error| format!("读取归档窗口失败：{error}"))?;
        for file in files {
            let file = file.map_err(|error| format!("读取归档窗口条目失败：{error}"))?;
            let path = file.path();
            if path.extension().and_then(|value| value.to_str()) != Some("jsonl") {
                continue;
            }
            let bytes = fs::read(&path)
                .map_err(|error| format!("读取归档窗口 {} 失败：{error}", path.display()))?;
            collect_refs_from_bytes(&bytes, &owner, rows);
        }
    }
    Ok(())
}

/// 在文本里找 `blobs/<64 位十六进制>.blob`，命中即登记到当前 owner 名下。
fn collect_refs_from_bytes(bytes: &[u8], owner: &str, rows: &mut BTreeSet<(String, String)>) {
    let mut index = 0_usize;
    while let Some(offset) = find_bytes(&bytes[index..], ARCHIVE_REF_PREFIX) {
        let start = index.saturating_add(offset);
        let sha_start = start.saturating_add(ARCHIVE_REF_PREFIX.len());
        let sha_end = sha_start.saturating_add(SHA256_HEX_LENGTH);
        if sha_end <= bytes.len()
            && bytes.get(sha_end..sha_end.saturating_add(ARCHIVE_REF_SUFFIX.len()))
                == Some(ARCHIVE_REF_SUFFIX)
        {
            let candidate = &bytes[sha_start..sha_end];
            if candidate.iter().all(u8::is_ascii_hexdigit)
                && let Ok(sha) = std::str::from_utf8(candidate)
            {
                rows.insert((owner.to_owned(), sha.to_owned()));
            }
        }
        index = start.saturating_add(ARCHIVE_REF_PREFIX.len());
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// 分片文件名形如 `<身份十六进制>.000000.jsonl`；解不出来时退回原始名字当 owner。
fn owner_from_shard_stem(stem: &str) -> String {
    let encoded = stem.split('.').next().unwrap_or(stem);
    decode_hex(encoded).unwrap_or_else(|| format!("thread:{stem}"))
}

fn decode_hex(encoded: &str) -> Option<String> {
    if encoded.is_empty() || !encoded.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    let raw = encoded.as_bytes();
    let mut index = 0_usize;
    while index < raw.len() {
        let high = (raw[index] as char).to_digit(16)?;
        let low = (raw[index + 1] as char).to_digit(16)?;
        bytes.push(u8::try_from(high * 16 + low).ok()?);
        index += 2;
    }
    String::from_utf8(bytes).ok()
}

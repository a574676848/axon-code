//! 按交互定向读取：一页历史只需要「每条交互自己的那几帧」。
//!
//! 与 `read.rs` 的分工：整会话分页、尾部窗口与快照仍在那里，这里只放「按键取帧」这一族。
//! 它们共用同一个前提：帧索引里的交互指纹可以把解压范围收窄到某条交互自己的帧，
//! 命中后仍逐条比对归属，指纹只当粗筛。没有索引时退化为单趟顺序解压，不按轮数重复。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::error::EventLogError;
use crate::format::{FrameSpan, HEADER_FRAME_INDEX, scan_file_frames};
use crate::index;
use crate::read::{frame_records, log_len};
use crate::record::RuntimeEventRecord;

/// 每个交互在一次批量读取里最多解压的帧数。
///
/// 历史索引页要为十几轮补读数，不能因为索引缺失或指纹不可用退化成一整条会话的
/// 反复解压。触顶时返回已经取到的部分：缺读数的轮次由界面降级成「只有用时」，
/// 绝不因此挡住历史分页本身。
const MAX_READING_FRAMES: usize = 4_096;

/// 每条缺失交互预留的帧预算：一页历史补十几轮时，逐轮都要有自己的额度。
///
/// 过去的预算是全局共享的固定值，缺失轮次一多，排在后面的轮次就只能拿到「按用时」
/// 这档降级结果。这里改成按缺失条数放大，并仍用 [`MAX_READING_FRAMES_CEILING`] 封顶。
const PER_INTERACTION_FRAMES: usize = 256;

/// 一次批量补帧最多解压多少帧：放大后仍要有硬上界，避免一页历史退化成整条日志冷读。
const MAX_READING_FRAMES_CEILING: usize = 16_384;

/// 按交互取到的一条事件。
#[derive(Debug, Clone, PartialEq)]
pub struct InteractionRecord {
    /// 该事件归属的交互标识。
    pub interaction_id: String,
    /// 命中的事件记录；同一交互只取最近一条。
    pub record: RuntimeEventRecord,
}

/// 批量读取一组交互**各自最近一条**指定类型的事件。
///
/// 用途固定：历史索引页要给每条轮次一行读数（用时、token、首字、速率），权威事实是
/// 每轮收口时写下的那条 `turn_metrics`。逐轮整段回放会把一页十几轮的正文全部解压一遍，
/// 因此这里按索引里的交互指纹从尾部倒推：每条交互通常只需解压它自己的最后几帧。
///
/// 命中后仍逐条比对 `interaction_id`，指纹只是粗筛；指纹碰撞只会多解压一帧。
/// 没有索引时退化为单趟顺序解压，仍然是「一个会话一遍」，不按轮数重复。
pub fn read_latest_per_interaction(
    path: &Path,
    interaction_ids: &[&str],
    event_type: &str,
) -> Result<Vec<InteractionRecord>, EventLogError> {
    let wanted: Vec<&str> = interaction_ids
        .iter()
        .copied()
        .filter(|id| !id.is_empty())
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let Some(len) = log_len(path)? else {
        return Ok(Vec::new());
    };
    let mut file = std::fs::File::open(path)?;
    let distinct: HashSet<&str> = wanted.iter().copied().collect();
    let mut found: HashMap<&str, RuntimeEventRecord> = HashMap::new();
    let frame_budget = MAX_READING_FRAMES
        .max(wanted.len().saturating_mul(PER_INTERACTION_FRAMES))
        .min(MAX_READING_FRAMES_CEILING);
    /*
     * 页面上限是一百轮：逐条 `tags.iter().any(...)` 会把「索引条目数 × 页内轮次」放大成
     * 平方级。改成集合后每条条目只做一次哈希查找。`interaction_tag == 0` 是跨交互帧，
     * 语义与 `may_hold` 完全一致（保守候选，命中后仍逐条比对归属）。
     */
    let tags: HashSet<u32> = wanted
        .iter()
        .map(|id| index::interaction_tag(Some(id)))
        .collect();
    let mut remaining = distinct.len();
    if let Some(index) = index::load(path, len) {
        /*
         * 预扫描只读元数据：索引此时已经加载，这里是纯内存遍历，**不解压任何帧**。
         *
         * 索引里一帧都没有的交互永远找不到。若仍把它计入 `remaining`，循环就永远不满足
         * 「全部找到」，只能一路撞满帧预算——现场一条 106 轮会话因此冷开 19 至 48 秒，
         * 而且扫完仍然填不满最后几轮，工作全部作废。
         *
         * 混合帧（`interaction_tag == 0`）一帧里含多条交互，可能承载任意目标交互，
         * 只要有它就完全不剪枝，宁可慢也不漏。
         */
        let mut present_tags: HashSet<u32> = HashSet::new();
        let mut mixed_frames = false;
        for entry in index.entries() {
            if entry.interaction_tag == 0 {
                mixed_frames = true;
                break;
            }
            present_tags.insert(entry.interaction_tag);
        }
        if !mixed_frames {
            remaining = wanted
                .iter()
                .filter(|id| present_tags.contains(&index::interaction_tag(Some(*id))))
                .count();
        }
        let mut scanned = 0_usize;
        for entry in index.entries().iter().rev() {
            if remaining == 0 || scanned >= frame_budget {
                break;
            }
            if entry.interaction_tag != 0 && !tags.contains(&entry.interaction_tag) {
                continue;
            }
            let (Ok(start), Ok(end)) =
                (usize::try_from(entry.offset), usize::try_from(entry.end()))
            else {
                break;
            };
            scanned += 1;
            for record in frame_records(&mut file, &FrameSpan { start, end })? {
                remaining = collect_latest(&distinct, event_type, record, &mut found, remaining);
            }
        }
    } else {
        let scan = scan_file_frames(&mut file)?;
        let spans: Vec<FrameSpan> = scan
            .frames
            .iter()
            .skip(HEADER_FRAME_INDEX + 1)
            .rev()
            .take(frame_budget)
            .cloned()
            .collect();
        for span in spans {
            if remaining == 0 {
                break;
            }
            for record in frame_records(&mut file, &span)? {
                remaining = collect_latest(&distinct, event_type, record, &mut found, remaining);
            }
        }
    }
    let mut collected: Vec<InteractionRecord> = Vec::with_capacity(found.len());
    for id in wanted {
        if let Some(record) = found.remove(id) {
            collected.push(InteractionRecord {
                interaction_id: id.to_owned(),
                record,
            });
        }
    }
    Ok(collected)
}

/// 收下一条命中记录；返回还差几条交互没有取到。
///
/// `wanted` 用集合而不是切片：解压出来的每条记录都要按交互归属匹配一次，线性扫描会把
/// 「帧数 × 页内轮次」放大成平方级（一页一百轮、一条日志上万帧）。集合查找是 O(1)。
fn collect_latest<'a>(
    wanted: &HashSet<&'a str>,
    event_type: &str,
    record: RuntimeEventRecord,
    found: &mut HashMap<&'a str, RuntimeEventRecord>,
    remaining: usize,
) -> usize {
    if record.event_type.as_str() != event_type {
        return remaining;
    }
    let Some(id) = record.interaction_id.as_deref() else {
        return remaining;
    };
    let Some(key) = wanted.get(id).copied() else {
        return remaining;
    };
    if found.contains_key(key) {
        return remaining;
    }
    found.insert(key, record);
    remaining.saturating_sub(1)
}

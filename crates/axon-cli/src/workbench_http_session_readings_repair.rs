//! 一页历史的事件面补帧：会话级事实定向取，逐轮事实有界尾扫加定向补。
//!
//! 投影表覆盖到的轮次完全不碰事件日志。剩下的按交互定向取自己的那几帧：帧索引里的
//! 交互指纹把解压范围收窄到这条交互，缺失的轮次全部命中即停，因此代价正比于这一页
//! 真正缺的那几条交互，与一条会话跑了多久无关。
//!
//! 会话级事实（计划快照、后台作业）不属于任何一轮，因此按事件类型从尾部定向取：倒着
//! 走，碰到最近一条计划就收，作业按标识各取最新一条，另给一个帧数上界兜住异常日志。
//! 尾窗依然扫一遍，它是窗口内逐轮事实的来源，也是定向取中途失败时的会话级兜底；两边
//! 按「定向优先、尾窗补缺」合并，同一个作业不会因为两条路径都读到而出现两行。

use std::collections::HashSet;
use std::path::Path;

use axon_eventlog::{InteractionRecord, RuntimeEventKind, TurnMetrics};

use super::runtime_store;
use super::{
    PageFacts, SessionJobFact, SessionPlanFact, TurnReadings, clamp_answer_text, collect_job_fact,
    plan_snapshot, tool_call_name,
};

/// 会话级事实的兜底尾扫最多回看的帧数。
///
/// 权威来源是会话级事实投影（`session_plan` / `session_job`），这里只服务两种边缘：投影
/// 水位落后于事件水位，以及投影里还一条会话级事实都没有。两者都是「最近才发生过什么」的
/// 问题，因此与作业名册同一档窗口即可。旧口径是两万帧，那正是冷启动被拖成秒级的原因：
/// 停止条件要求两类作业各凑满 64 条，真实会话几乎凑不满，于是每次都扫满整个预算。
const SESSION_FACT_TAIL_FRAMES: usize =
    super::super::workbench_http_session_jobs::JOB_FACT_TAIL_FRAMES;

/// 补一页历史的事件面事实：会话级事实优先取投影，逐轮有界尾扫，再为仍然缺失的轮次定向补帧。
pub(super) fn fill(
    axon_root: &Path,
    session_id: &str,
    path: &Path,
    interaction_ids: &[&str],
    settled: &HashSet<&str>,
    tail_frames: usize,
    facts: &mut PageFacts,
) {
    let wanted: HashSet<&str> = interaction_ids.iter().copied().collect();
    /*
     * 会话级事实的权威来源是投影：一次主键查加一次按会话的区间查，代价与会话跑了多久无关。
     * 投影落后时不整体回源，只补它水位之后的那一段：运行中的会话每批事件都会让投影短暂
     * 落后，这条把「每次固定扫一个窗口」降到「扫刚写进去的几十帧」。
     */
    let projected = projected_session_facts(axon_root, session_id);
    /*
     * 尾窗的两个产物（页内逐轮事实、会话级事实兜底）都已由投影给出时，扫这一段纯属重复
     * 劳动：一页冷开最贵的那一项就是它。页内有任何一轮缺正文或缺读数时照旧扫，宁慢不缺。
     */
    let covered = projected.as_ref().is_some_and(|facts| facts.current)
        && page_covered_by_projection(interaction_ids, settled, facts);
    let mut tail_plan: Option<SessionPlanFact> = None;
    let mut tail_jobs: Vec<SessionJobFact> = Vec::new();
    if !covered {
        collect_tail_window(
            path,
            tail_frames,
            &wanted,
            facts,
            &mut tail_plan,
            &mut tail_jobs,
        );
    }
    match projected {
        Some(projected) => {
            facts.plan = projected.plan;
            facts.jobs = projected.jobs;
            if !projected.current {
                // 只补水位之后：扫描量正比于落后多少，而不是固定窗口宽度。
                let mut suffix_plan: Option<SessionPlanFact> = None;
                let mut suffix_jobs: Vec<SessionJobFact> = Vec::new();
                collect_session_facts(
                    path,
                    &mut suffix_plan,
                    &mut suffix_jobs,
                    projected.watermark,
                );
                merge_suffix(facts, suffix_plan, suffix_jobs);
            }
        }
        None => collect_session_facts(path, &mut facts.plan, &mut facts.jobs, 0),
    }
    absorb_fallback(&mut facts.plan, &mut facts.jobs, tail_plan, tail_jobs);
    collect_directed(axon_root, path, interaction_ids, facts);
}

/// 投影是否已经覆盖这一页：每一轮**已收口**的轮次都既有最终正文、又有逐轮读数。
///
/// 在途轮次天然没有收口正文与读数，拿它们当缺口会让每一次流式读都退回整段尾扫：运行中的
/// 会话因此每请求多付一次窗口扫描（实测 22.6 毫秒对空闲的 4.4 毫秒）。放宽不会漏轮：
/// 缺失的正文与读数仍由定向补帧按轮去补，那是逐轮有界读取，不是整窗扫描。
pub(super) fn page_covered_by_projection(
    interaction_ids: &[&str],
    settled: &HashSet<&str>,
    facts: &PageFacts,
) -> bool {
    if interaction_ids.is_empty() {
        return false;
    }
    interaction_ids
        .iter()
        .filter(|interaction_id| settled.contains(*interaction_id))
        .all(|interaction_id| {
            facts.answers.contains_key(*interaction_id)
                && facts.readings.contains_key(*interaction_id)
        })
}

/// 会话级事实的投影基线。
struct ProjectedSessionFacts {
    plan: Option<SessionPlanFact>,
    jobs: Vec<SessionJobFact>,
    /// 已投影到的序号：回源只补它之后的那一段。
    watermark: u64,
    /// 投影是否已经追上事件水位。
    current: bool,
}

/// 会话级事实的投影读法；会话行读不出来时返回 `None`，由调用方整体回源日志。
///
/// 投影落后时**不整体回源**，而是带着水位返回：调用方只需补水位之后的那一段，扫描量正比于
/// 「落后多少」。运行中的会话每批事件都会让投影短暂落后，正是这条把它从「每次固定扫一个
/// 窗口」变成「扫刚写进去的几十帧」。
fn projected_session_facts(axon_root: &Path, session_id: &str) -> Option<ProjectedSessionFacts> {
    let store = runtime_store(axon_root);
    let id = axon_domain::DaemonSessionId::new(session_id.to_owned()).ok()?;
    let current = store.session_facts_are_current(&id).ok()?;
    let plan = store.session_plan_of(&id).ok()?;
    let jobs = store.session_jobs_of(&id).ok()?;
    /*
     * 没有水位行就整体回源：既可能是这一份库还没投影过，也可能水位行与事实行不一致。
     * 两种情况下都找不到「从哪儿补起」的界，按整窗扫是唯一正确的选择。
     */
    let watermark = store.session_facts_watermark(&id).ok().flatten()?;
    /*
     * 水位与两类行都空：要么这条会话确实没有计划与作业，要么这一份库还没补回填。
     * 前者白花一次有界尾扫，后者若当成「没有」就把计划坞悄悄丢了，因此一律整体回源。
     */
    if plan.is_none() && jobs.is_empty() && watermark == 0 {
        return None;
    }
    Some(ProjectedSessionFacts {
        plan,
        jobs,
        watermark,
        current,
    })
}

/// 把水位之后的会话级事实并进基线：水位之后读到的更新，因此以它们为准。
fn merge_suffix(
    facts: &mut PageFacts,
    suffix_plan: Option<SessionPlanFact>,
    suffix_jobs: Vec<SessionJobFact>,
) {
    if suffix_plan.is_some() {
        facts.plan = suffix_plan;
    }
    for row in suffix_jobs {
        match facts
            .jobs
            .iter_mut()
            .find(|known| known.job_id == row.job_id)
        {
            Some(known) => *known = row,
            None => facts.jobs.push(row),
        }
    }
}

/// 尾部窗口：窗口内顺带读到的逐轮事实，外加定向取没给出的会话级事实。
///
/// `max_frames` 是硬上限。页内还有未收口的轮次时这里也不放大：那些轮次的答案与读数
/// 由定向补帧负责。会话级事实只往 `plan` 与 `jobs` 里写，由调用方按「定向优先」合并，
/// 因此尾窗读到同一份事实时只会补空缺字段，不会覆盖定向取已经给出的结论。
fn collect_tail_window(
    path: &Path,
    max_frames: usize,
    wanted: &HashSet<&str>,
    facts: &mut PageFacts,
    plan: &mut Option<SessionPlanFact>,
    jobs: &mut Vec<SessionJobFact>,
) {
    /*
     * 只扫到「本页最早那一轮」为止：代价正比于这一页真实占用的帧数，与日志总长无关。
     */
    let mut current: Option<String> = None;
    let mut covered: HashSet<String> = HashSet::new();
    let _ = axon_eventlog::read_tail_scan(path, max_frames, |record| {
        match record.event_type.as_str() {
            "turn_completed" => {
                let Some(interaction_id) = record
                    .payload
                    .get("interactionId")
                    .and_then(serde_json::Value::as_str)
                else {
                    current = None;
                    return true;
                };
                // 已经覆盖完整页、又遇到更早的一轮：这一页到此为止。
                if wanted.contains(interaction_id) {
                    covered.insert(interaction_id.to_owned());
                } else if !covered.is_empty() {
                    return false;
                }
                current = Some(interaction_id.to_owned());
                if let Some(answer) = record
                    .payload
                    .get("response")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                {
                    facts
                        .answers
                        .entry(interaction_id.to_owned())
                        .or_insert_with(|| clamp_answer_text(answer));
                }
            }
            "turn_metrics" => {
                let Some(owner) = current.as_deref().filter(|owner| wanted.contains(owner)) else {
                    return true;
                };
                let Ok(metrics) = serde_json::from_value::<TurnMetrics>(record.payload.clone())
                else {
                    return true;
                };
                facts
                    .readings
                    .entry(owner.to_owned())
                    .or_insert_with(|| TurnReadings::from_metrics(&metrics));
            }
            "wire_event" => {
                /*
                 * 计划是会话级事实：反向扫描遇到的第一个 `planUpdate` 就是最新那一份，
                 * 取到即止。热路径只做一次 `kind.type` 比较，非计划帧不反序列化、不分配。
                 */
                if plan.is_none()
                    && let Some(snapshot) = plan_snapshot(&record.payload)
                {
                    *plan = Some(snapshot);
                }
                let (Some(owner), Some(name)) =
                    (current.as_deref(), tool_call_name(&record.payload))
                else {
                    return true;
                };
                if !wanted.contains(owner) {
                    return true;
                }
                let names = facts.tool_names.entry(owner.to_owned()).or_default();
                if !names.iter().any(|known| known == &name) {
                    names.push(name);
                }
            }
            "job_started" | "job_completed" => {
                // 作业是会话级事实：它不属于某一轮，因此在收口边界之外单独收集。
                collect_job_fact(record, jobs);
            }
            _ => {}
        }
        true
    });
}

/// 会话级事实的兜底回源：从尾部倒着走，计划取最近一条，作业按标识各取最新一类事实。
///
/// 只有投影落后或投影里一条都没有时才会走到这里。窗口是 [`SESSION_FACT_TAIL_FRAMES`]，
/// 与作业名册同一档，因此代价是毫秒级、与会话总长度无关。
///
/// 不再设「凑满 64 条作业就收工」的提前停止：那条件在真实会话里几乎不会成立，实际效果
/// 永远是扫满整个预算，把一次翻页拖成上万帧解压。窗口本身已经是有效上界，提前停止只会
/// 让代码读起来像是省了事。读失败（索引缺失、帧解码失败）时保留已经拿到的部分，
/// 不报错，也不清空。
pub(super) fn collect_session_facts(
    path: &Path,
    plan: &mut Option<SessionPlanFact>,
    jobs: &mut Vec<SessionJobFact>,
    floor_seq: u64,
) {
    let mut started: HashSet<String> = HashSet::new();
    let mut completed: HashSet<String> = HashSet::new();
    let _ = axon_eventlog::read_tail_scan(path, SESSION_FACT_TAIL_FRAMES, |record| {
        /*
         * 水位之前的事实已经在投影里了：倒扫到水位就收工，扫描量因此正比于「落后多少」，
         * 而不是每次都重扫一个固定窗口。水位为 0 表示没有可用水位，按整窗扫。
         */
        if floor_seq > 0 && record.sequence <= floor_seq {
            return false;
        }
        match record.event_type.as_str() {
            "wire_event" => {
                // 计划只认最近一条：倒扫里第一次读到的就是最新那一份，不必再往后走。
                if plan.is_none()
                    && let Some(snapshot) = plan_snapshot(&record.payload)
                {
                    *plan = Some(snapshot);
                }
            }
            "job_started" | "job_completed" => {
                /*
                 * 同一作业的同一类事实只认最近一条：倒扫里先到的是较新的记录，重试留下
                 * 的旧记录不再覆盖它。启动与收口各留一份，`collect_job_fact` 按标识合并
                 * 成一行，与尾窗路径完全同一套规则。
                 */
                let Some(job_id) = record
                    .payload
                    .get("jobId")
                    .and_then(serde_json::Value::as_str)
                else {
                    return true;
                };
                let seen = if record.event_type.as_str() == "job_completed" {
                    &mut completed
                } else {
                    &mut started
                };
                if seen.insert(job_id.to_owned()) {
                    collect_job_fact(record, jobs);
                }
            }
            _ => {}
        }
        true
    });
}

/// 尾窗兜底：定向取已经给出的作业行与字段保持原样，尾窗只补它没读到的部分。
///
/// 定向取中途失败（索引缺失、帧解码失败）时，尾窗是唯一还能给出会话级事实的来源，
/// 因此不能因为它排在后面就整体丢弃；反过来，定向取读到的值更权威，不能被更旧的
/// 尾窗记录覆盖，否则同一个作业会凭旧记录改写终态。
fn absorb_fallback(
    plan: &mut Option<SessionPlanFact>,
    jobs: &mut Vec<SessionJobFact>,
    tail_plan: Option<SessionPlanFact>,
    tail_jobs: Vec<SessionJobFact>,
) {
    if plan.is_none() {
        *plan = tail_plan;
    }
    for row in tail_jobs {
        match jobs.iter_mut().find(|known| known.job_id == row.job_id) {
            Some(known) => {
                if known.kind.is_empty() {
                    known.kind = row.kind;
                }
                if known.started_at_ms.is_none() {
                    known.started_at_ms = row.started_at_ms;
                }
                if known.status.is_none() {
                    known.status = row.status;
                }
                if known.elapsed_ms.is_none() {
                    known.elapsed_ms = row.elapsed_ms;
                }
                if known.exit_code.is_none() {
                    known.exit_code = row.exit_code;
                }
            }
            None => jobs.push(row),
        }
    }
}

/// 按缺失的交互定向补帧：只碰这些交互自己的帧。
///
/// 只有已收口的轮次才写下 `turn_completed` 与 `turn_metrics`，在途轮次一定还没有这两条
/// 事件；把它们一并交给索引倒推，只会让索引把这条交互的帧解到自己的帧预算上，因此先
/// 按在途表排除。定向读取读失败时保持已经拿到的部分，不回退到整段尾扫。
fn collect_directed(
    axon_root: &Path,
    path: &Path,
    interaction_ids: &[&str],
    facts: &mut PageFacts,
) {
    let missing: Vec<&str> = interaction_ids
        .iter()
        .copied()
        .filter(|id| !facts.answers.contains_key(*id) || !facts.readings.contains_key(*id))
        .collect();
    if missing.is_empty() {
        return;
    }
    let in_flight = in_flight_interactions(axon_root, &missing);
    let answers: Vec<&str> = missing
        .iter()
        .copied()
        .filter(|id| !facts.answers.contains_key(*id))
        .collect();
    for entry in read_latest(path, &answers, RuntimeEventKind::TurnCompleted, &in_flight) {
        let Some(answer) = entry
            .record
            .payload
            .get("response")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        // 投影行已经在里面时保留投影值：事件日志只兜底，绝不覆盖投影的结论。
        facts
            .answers
            .entry(entry.interaction_id)
            .or_insert_with(|| clamp_answer_text(answer));
    }
    let readings: Vec<&str> = missing
        .iter()
        .copied()
        .filter(|id| !facts.readings.contains_key(*id))
        .collect();
    for entry in read_latest(path, &readings, RuntimeEventKind::TurnMetrics, &in_flight) {
        let Ok(metrics) = serde_json::from_value::<TurnMetrics>(entry.record.payload) else {
            continue;
        };
        facts
            .readings
            .entry(entry.interaction_id)
            .or_insert_with(|| TurnReadings::from_metrics(&metrics));
    }
}

/// 一次批量定向读：取每个交互各自最近一条指定类型的事件。
///
/// 在途轮次直接剔掉，它们不可能有收口事件。事件日志侧自带帧预算，索引缺失时退化为
/// 单趟顺序解压并在同一处封顶，读失败按「一条也没读到」处理。
fn read_latest(
    path: &Path,
    interaction_ids: &[&str],
    kind: RuntimeEventKind,
    in_flight: &HashSet<String>,
) -> Vec<InteractionRecord> {
    let wanted: Vec<&str> = interaction_ids
        .iter()
        .copied()
        .filter(|id| !in_flight.contains(*id))
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    axon_eventlog::read_latest_per_interaction(path, &wanted, kind.as_str()).unwrap_or_default()
}

/// 还在途（排队或运行中）的轮次。
///
/// 在途表只放排队与运行中的行，终态行搬进历史表，因此在这里读到一行就说明这一轮还没
/// 收口，不需要再看任何状态词表。
fn in_flight_interactions(axon_root: &Path, interaction_ids: &[&str]) -> HashSet<String> {
    if interaction_ids.is_empty() {
        return HashSet::new();
    }
    let store = runtime_store(axon_root);
    let Ok(in_flight) = store.with_snapshot_connection(|connection| {
        let placeholders = vec!["?"; interaction_ids.len()].join(",");
        let sql = format!("SELECT inbox_id FROM work_items WHERE inbox_id IN ({placeholders})");
        let mut statement = connection.prepare(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(interaction_ids.iter()), |row| {
                row.get::<_, Option<String>>(0)
            })?;
        let mut in_flight = HashSet::new();
        for interaction_id in rows.flatten().flatten() {
            in_flight.insert(interaction_id);
        }
        Ok(in_flight)
    }) else {
        return HashSet::new();
    };
    in_flight
}

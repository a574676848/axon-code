//! 语音双脑的后台任务注册表与安全插话器（SafeAnnouncer）。
//!
//! - [`BackgroundTaskRegistry`] 追踪当前语音会话委派出去的后台 `Interaction`，
//!   提供 15 秒语义防重、前脑系统提示快照，以及仅停止事件订阅（绝不中止后台
//!   `Agent Run`）的 [`Drop`] 保护；
//! - [`SafeAnnouncer`] 队列缓存后台任务完成与提问通知，严格等到会话处于安静的
//!   `Listening`（无用户语音识别中且前脑空闲）才出声播报。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::gateway_voice_turn::TurnPhase;
use super::voice_front_brain::{FrontBrainPendingQuestion, FrontBrainTaskSnapshot};

/// 同目标语义去重时间窗口：15 秒内正在运行同目标任务时直接复用，不重复派单。
const HANDOFF_DEDUP_WINDOW: Duration = Duration::from_secs(15);
/// 安全播报队列上限：超限时淘汰最早一条，防止长时间静默积压内存。
const MAX_SAFE_ANNOUNCEMENTS: usize = 16;

/// 后台任务生命周期状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BackgroundTaskStatus {
    /// 后台 Agent Run 正在执行中。
    Running,
    /// 后台工具发起 `ask_user_question`，等待用户口头答复。
    WaitingQuestion { call_id: String, summary: String },
    /// 后台任务已正常完成。
    Completed(String),
    /// 后台任务执行失败或订阅异常结束。
    Failed(String),
    /// 用户明确通过 `cancel_task` 中止了该后台任务。
    Cancelled,
}

impl BackgroundTaskStatus {
    const fn label(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingQuestion { .. } => "waiting_question",
            Self::Completed(_) => "completed",
            Self::Failed(_) => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::WaitingQuestion { .. })
    }
}

/// 单条后台委派任务记录。
#[derive(Debug)]
pub(super) struct BackgroundTaskEntry {
    pub(super) task_id: String,
    pub(super) interaction_id: String,
    pub(super) goal: String,
    normalized_goal: String,
    pub(super) status: BackgroundTaskStatus,
    pub(super) started_at: Instant,
    stop_flag: Arc<AtomicBool>,
}

/// 语音会话级后台任务注册表。
#[derive(Debug, Default)]
pub(super) struct BackgroundTaskRegistry {
    tasks: Vec<BackgroundTaskEntry>,
    next_seq: u32,
}

impl BackgroundTaskRegistry {
    /// 创建空任务注册表。
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 检查 15 秒窗口内是否已有同目标正在运行或等待作答的后台任务，命中时返回既有 `task_id`。
    pub(super) fn check_duplicate(&self, goal: &str, now: Instant) -> Option<String> {
        let normalized = normalize_goal(goal);
        if normalized.is_empty() {
            return None;
        }
        self.tasks.iter().rev().find_map(|entry| {
            let within_window =
                now.saturating_duration_since(entry.started_at) <= HANDOFF_DEDUP_WINDOW;
            (within_window && entry.status.is_active() && entry.normalized_goal == normalized)
                .then(|| entry.task_id.clone())
        })
    }

    /// 登记一条新委派的后台任务并分配短 ID（`task-1` 起）。
    pub(super) fn register(
        &mut self,
        interaction_id: String,
        goal: String,
        stop_flag: Arc<AtomicBool>,
        now: Instant,
    ) -> String {
        self.next_seq = self.next_seq.saturating_add(1);
        let task_id = format!("task-{}", self.next_seq);
        let normalized_goal = normalize_goal(&goal);
        self.tasks.push(BackgroundTaskEntry {
            task_id: task_id.clone(),
            interaction_id,
            goal,
            normalized_goal,
            status: BackgroundTaskStatus::Running,
            started_at: now,
            stop_flag,
        });
        task_id
    }

    /// 标记指定后台任务进入等待用户提问态，并返回对应短 `task_id`。
    pub(super) fn mark_waiting_question(
        &mut self,
        interaction_id: &str,
        call_id: String,
        summary: String,
    ) -> Option<String> {
        let entry = self
            .tasks
            .iter_mut()
            .rev()
            .find(|entry| entry.interaction_id == interaction_id)?;
        entry.status = BackgroundTaskStatus::WaitingQuestion { call_id, summary };
        Some(entry.task_id.clone())
    }

    /// 将处于等待提问的后台任务恢复为运行态（口头作答提交后调用）。
    pub(super) fn resume_after_answer(&mut self, call_id: &str) {
        if let Some(entry) = self.tasks.iter_mut().rev().find(|entry| {
            matches!(
                &entry.status,
                BackgroundTaskStatus::WaitingQuestion { call_id: cid, .. } if cid == call_id
            )
        }) {
            entry.status = BackgroundTaskStatus::Running;
        }
    }

    /// 标记后台任务正常收口，停止订阅线程并返回 `(task_id, goal)`。
    pub(super) fn mark_completed(
        &mut self,
        interaction_id: &str,
        summary: String,
    ) -> Option<(String, String)> {
        let entry = self
            .tasks
            .iter_mut()
            .rev()
            .find(|entry| entry.interaction_id == interaction_id)?;
        entry.stop_flag.store(true, Ordering::Relaxed);
        if matches!(entry.status, BackgroundTaskStatus::Cancelled) {
            return None;
        }
        entry.status = BackgroundTaskStatus::Completed(summary);
        Some((entry.task_id.clone(), entry.goal.clone()))
    }

    /// 标记后台任务意外断开或失败，停止订阅线程。
    pub(super) fn mark_failed(
        &mut self,
        interaction_id: &str,
        reason: String,
    ) -> Option<(String, String)> {
        let entry = self
            .tasks
            .iter_mut()
            .rev()
            .find(|entry| entry.interaction_id == interaction_id)?;
        entry.stop_flag.store(true, Ordering::Relaxed);
        if !entry.status.is_active() {
            return None;
        }
        entry.status = BackgroundTaskStatus::Failed(reason);
        Some((entry.task_id.clone(), entry.goal.clone()))
    }

    /// 标记匹配 `task_id`（或最新活跃任务）为已取消并停止其事件订阅线程。
    pub(super) fn mark_cancelled(&mut self, task_id: Option<&str>) -> Option<String> {
        let needle = task_id.map(str::trim).filter(|id| !id.is_empty());
        let entry = match needle {
            Some(id) => self
                .tasks
                .iter_mut()
                .rev()
                .find(|entry| entry.task_id == id),
            None => self
                .tasks
                .iter_mut()
                .rev()
                .find(|entry| entry.status.is_active()),
        }?;
        entry.stop_flag.store(true, Ordering::Relaxed);
        entry.status = BackgroundTaskStatus::Cancelled;
        Some(entry.task_id.clone())
    }

    /// 按可选 `task_id` 生成口语化任务进度摘要（供 `query_task` 返回）。
    #[must_use]
    pub(super) fn format_status_summary(&self, task_id: Option<&str>) -> String {
        let needle = task_id.map(str::trim).filter(|id| !id.is_empty());
        if let Some(id) = needle {
            if let Some(entry) = self.tasks.iter().rev().find(|entry| entry.task_id == id) {
                return format_entry_summary(entry);
            }
            return format!("没有找到编号为 {id} 的后台任务。");
        }
        if self.tasks.is_empty() {
            return "当前没有后台运行或历史委派任务。".to_owned();
        }
        self.tasks
            .iter()
            .rev()
            .take(5)
            .map(format_entry_summary)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// 导出当前后台任务快照，用于注入前脑系统提示。
    #[must_use]
    pub(super) fn snapshot(&self) -> Vec<FrontBrainTaskSnapshot> {
        self.tasks
            .iter()
            .rev()
            .take(6)
            .map(|entry| {
                let pending_question = match &entry.status {
                    BackgroundTaskStatus::WaitingQuestion { call_id, summary } => {
                        Some(FrontBrainPendingQuestion {
                            call_id: call_id.clone(),
                            summary: summary.clone(),
                        })
                    }
                    _ => None,
                };
                FrontBrainTaskSnapshot {
                    task_id: entry.task_id.clone(),
                    interaction_id: entry.interaction_id.clone(),
                    goal: entry.goal.clone(),
                    status: entry.status.label().to_owned(),
                    pending_question,
                }
            })
            .collect()
    }
}

impl Drop for BackgroundTaskRegistry {
    /// 语音 WS 会话结束时只停止后台事件订阅线程，绝不向后台 `Agent Run` 发送取消。
    fn drop(&mut self) {
        for entry in &self.tasks {
            entry.stop_flag.store(true, Ordering::Relaxed);
        }
    }
}

/// 待在安静间隙插话播报的后台通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SafeAnnouncement {
    /// 后台任务完成收口。
    TaskCompleted {
        task_id: String,
        goal: String,
        summary: String,
    },
    /// 后台任务发起用户提问，需口头转述问题。
    TaskQuestion {
        task_id: String,
        call_id: String,
        summary: String,
    },
}

impl SafeAnnouncement {
    /// 转成提交给前脑（或兜底直读）的系统播报指令文本。
    #[must_use]
    pub(super) fn into_prompt_text(self) -> String {
        match self {
            Self::TaskCompleted {
                task_id,
                goal,
                summary,
            } => {
                if summary.trim().is_empty() {
                    format!(
                        "后台任务 {task_id}（{goal}）已经完成。请用一两句简洁口语向用户汇报完成结果。"
                    )
                } else {
                    format!(
                        "后台任务 {task_id}（{goal}）已完成，结果摘要：{summary}。请用一两句简洁自然的口语向用户汇报核心结论。"
                    )
                }
            }
            Self::TaskQuestion {
                task_id,
                call_id,
                summary,
            } => format!(
                "后台任务 {task_id} 正在等待用户确认（callId={call_id}），提问内容：{summary}。请用自然简洁的口语向用户转述这个问题并等待回答。"
            ),
        }
    }
}

/// 安全插话器：只在 `Listening` 且用户未开口、前脑空闲时吐出一条待播报通知。
#[derive(Debug, Default)]
pub(super) struct SafeAnnouncer {
    queue: VecDeque<SafeAnnouncement>,
}

impl SafeAnnouncer {
    /// 创建空队列。
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 写入待播报事件；超上限时丢弃最早一条。
    pub(super) fn push(&mut self, item: SafeAnnouncement) {
        if self.queue.len() >= MAX_SAFE_ANNOUNCEMENTS {
            self.queue.pop_front();
        }
        self.queue.push_back(item);
    }

    /// 判定当前时刻是否安全可播报：仅允许安静 `Listening` 间隙插话。
    #[must_use]
    pub(super) fn can_announce(phase: TurnPhase, user_speaking: bool, front_busy: bool) -> bool {
        phase == TurnPhase::Listening && !user_speaking && !front_busy
    }

    /// 若有待播报事件且当前安静，则弹出一条；否则继续排队等待下一安全窗口。
    pub(super) fn pop_if_ready(
        &mut self,
        phase: TurnPhase,
        user_speaking: bool,
        front_busy: bool,
    ) -> Option<SafeAnnouncement> {
        if !Self::can_announce(phase, user_speaking, front_busy) {
            return None;
        }
        self.queue.pop_front()
    }
}

fn normalize_goal(goal: &str) -> String {
    goal.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn format_entry_summary(entry: &BackgroundTaskEntry) -> String {
    match &entry.status {
        BackgroundTaskStatus::Running => {
            format!("任务 {}（{}）正在后台执行中。", entry.task_id, entry.goal)
        }
        BackgroundTaskStatus::WaitingQuestion { summary, .. } => {
            format!(
                "任务 {}（{}）正在等待你的确认：{}。",
                entry.task_id, entry.goal, summary
            )
        }
        BackgroundTaskStatus::Completed(result) => {
            if result.trim().is_empty() {
                format!("任务 {}（{}）已完成。", entry.task_id, entry.goal)
            } else {
                format!(
                    "任务 {}（{}）已完成：{}。",
                    entry.task_id, entry.goal, result
                )
            }
        }
        BackgroundTaskStatus::Failed(reason) => {
            format!(
                "任务 {}（{}）未能完成：{}。",
                entry.task_id, entry.goal, reason
            )
        }
        BackgroundTaskStatus::Cancelled => {
            format!("任务 {}（{}）已取消。", entry.task_id, entry.goal)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_task_registry_deduplicates_within_fifteen_seconds() {
        let mut registry = BackgroundTaskRegistry::new();
        let now = Instant::now();
        let stop = Arc::new(AtomicBool::new(false));
        let first_id = registry.register(
            "int-1".to_owned(),
            "Run   cargo test".to_owned(),
            Arc::clone(&stop),
            now,
        );
        assert_eq!(first_id, "task-1");
        assert_eq!(
            registry.check_duplicate("  run cargo   test ", now + Duration::from_secs(5)),
            Some("task-1".to_owned())
        );
        assert_eq!(
            registry.check_duplicate("run cargo test", now + Duration::from_secs(16)),
            None
        );

        drop(registry);
        assert!(stop.load(Ordering::Relaxed));
    }

    #[test]
    fn safe_announcer_defers_when_speaking_or_busy_and_drains_when_quiet() {
        let mut announcer = SafeAnnouncer::new();
        announcer.push(SafeAnnouncement::TaskCompleted {
            task_id: "task-1".to_owned(),
            goal: "构建项目".to_owned(),
            summary: "全部通过".to_owned(),
        });
        assert!(
            announcer
                .pop_if_ready(TurnPhase::Thinking, false, false)
                .is_none()
        );
        assert!(
            announcer
                .pop_if_ready(TurnPhase::Listening, true, false)
                .is_none()
        );
        assert!(
            announcer
                .pop_if_ready(TurnPhase::Listening, false, true)
                .is_none()
        );
        let item = announcer.pop_if_ready(TurnPhase::Listening, false, false);
        assert!(matches!(item, Some(SafeAnnouncement::TaskCompleted { .. })));
        assert!(
            announcer
                .pop_if_ready(TurnPhase::Listening, false, false)
                .is_none()
        );
    }
}

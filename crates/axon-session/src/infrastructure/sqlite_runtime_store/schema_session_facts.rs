//! 会话级事实投影的表定义：计划快照、作业清单与一次性回填标记。
//!
//! 与 `schema_context_snapshot.rs`、`schema_outbox.rs` 同一分篇理由：控制面库的 DDL 已经贴到
//! 单文件行数硬限，新增的表按域各自成篇，`schema.rs` 只保留建表顺序。

/// 会话级计划快照投影：这条会话当前那一份计划。
///
/// 计划是会话级事实（不属于任何一轮），原先只能按事件类型从日志尾部倒扫出来，冷启动时
/// 一条会话要为此解压上万帧。投影之后它和逐轮事实一样是「写路径落一行、读路径查主键」。
pub(super) const SESSION_PLAN_DDL: &str = "
    CREATE TABLE IF NOT EXISTS session_plan (
        session_id TEXT PRIMARY KEY NOT NULL,
        title TEXT NOT NULL,
        steps_json TEXT NOT NULL,
        event_seq INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );
";

/// 会话级后台作业清单投影：一条作业一行，启动与收口合并成同一行的两半。
///
/// 启动与收口是两条独立事件，各自带自己的序号；`start_seq` / `completion_seq` 分开记，
/// 读侧才能判断这一行是否已经收口，也不至于用晚到的旧记录覆盖新终态。
pub(super) const SESSION_JOB_DDL: &str = "
    CREATE TABLE IF NOT EXISTS session_job (
        session_id TEXT NOT NULL,
        job_id TEXT NOT NULL,
        kind TEXT NOT NULL,
        started_at_ms INTEGER,
        status TEXT,
        elapsed_ms INTEGER,
        exit_code INTEGER,
        start_seq INTEGER,
        completion_seq INTEGER,
        updated_at_ms INTEGER NOT NULL,
        PRIMARY KEY (session_id, job_id)
    );
    CREATE INDEX IF NOT EXISTS session_job_recent
        ON session_job(session_id, start_seq DESC);
";

/// 一次性回填标记：同名投影只补一次。
///
/// 新增一张投影表时不迁移旧数据（迁移层只允许加表加索引），旧会话因此没有对应行。
/// 这里记「哪一种投影已经补到哪一版」，启动对账据此判断要不要补，补完写回，此后每次
/// 启动都直接跳过。
pub(super) const PROJECTION_EPOCH_DDL: &str = "
    CREATE TABLE IF NOT EXISTS projection_epoch (
        name TEXT PRIMARY KEY NOT NULL,
        value INTEGER NOT NULL
    );
";

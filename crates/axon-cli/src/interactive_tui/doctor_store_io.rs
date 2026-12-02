//! `axon doctor --check store-io`：写路径与 WAL 的运行态读数。
//!
//! 这一项没有「通过/失败」的判据：它回答的是「写路径有没有被队列压住」「WAL 有没有
//! 失控」，读数本身就是答案，因此状态恒为 ok、信息全放在 message 里。运行态库还没建
//! 出来时如实报「无法检查」，既不冒充通过，也不为了读数去创建库文件。
//!
//! 独立成模块而不是并入 `doctor_commands`：那一份已经接近单文件硬上限，且这两类读数
//! 与「配置 / CLI / 模型 / MCP」等体检项没有共享逻辑。

use crate::DOCTOR_CHECK_STORE_IO;

use super::DoctorCheck;

/// 写路径与 WAL 的运行态读数（`--verbose` 或 `--check store-io`）。
pub(crate) fn doctor_store_io_check() -> DoctorCheck {
    let Ok(config_path) = crate::setup_commands::resolved_setup_config_path(None) else {
        return DoctorCheck::unverifiable(DOCTOR_CHECK_STORE_IO, "无法解析配置文件路径");
    };
    let Ok(axon_root) = crate::runtime_paths::runtime_axon_root_path_static(&config_path) else {
        return DoctorCheck::unverifiable(DOCTOR_CHECK_STORE_IO, "无法解析运行态根目录");
    };
    let store_path = axon_root
        .join(axon_config::AXON_RUNTIME_DATA_DIR)
        .join("control.sqlite3");
    if !store_path.is_file() {
        return DoctorCheck::unverifiable(
            DOCTOR_CHECK_STORE_IO,
            "运行态库尚未创建（Daemon 从未启动）",
        );
    }
    let store = crate::workbench_http_adapter::runtime_store(&axon_root);
    let (flushes, frames, batched, single, max_batch, backpressure) = store.event_merge_totals();
    let pending = store.event_merge_pending_frames();
    /*
     * 合并计数是**进程内静态量**：独立 CLI 进程读到的一律是 0，只有 Daemon 自己的进程
     * 能读到真实值。因此 0 时不输出这一段，避免把「本进程没写过」误读成「写路径没有
     * 合并」；WAL 体量读的是文件，跨进程有效，恒显示。
     */
    let merge = if flushes == 0 && pending == 0 {
        String::new()
    } else {
        format!(
            "事件合并：批数={flushes} 帧数={frames}（多帧批={batched} 单帧批={single} \
             最大批={max_batch} 背压等待={backpressure}）排队帧={pending}；"
        )
    };
    match store.wal_size() {
        Ok(snapshot) => DoctorCheck::ok(
            DOCTOR_CHECK_STORE_IO,
            format!(
                "{merge}WAL={:.2} MiB 主库={:.2} MiB 放大率={:.2}",
                mib(snapshot.wal_bytes),
                mib(snapshot.database_bytes),
                snapshot.amplification()
            ),
        ),
        Err(error) => DoctorCheck::ok(
            DOCTOR_CHECK_STORE_IO,
            format!("{merge}WAL 体量读取失败：{error}"),
        ),
    }
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

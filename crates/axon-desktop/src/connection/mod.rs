//! 桌面端连接档案外壳：共享核心重导出、本机凭据库与切档重启。

pub mod commands;
pub mod desktop_secret_store;
pub mod keys;
pub mod relaunch;

pub use axon_client_core::connection::{
    HealthDot, HealthState, Runtime, active_is_cloud, active_label, display_label, endpoint, probe,
    profile, runtime, secret_store, store, tls, views,
};

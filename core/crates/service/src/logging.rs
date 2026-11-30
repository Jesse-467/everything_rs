//! Session 0 生产级结构化日志设施（tracing + 按日滚动文件）。
//! - 默认落盘目录：`%ProgramData%\RsIndex\logs`（普通权限回退 `%LOCALAPPDATA%\RsIndex\logs`）；
//! - SCM（Session 0）模式写入 JSON 结构化滚动日志（因为 Session 0 无 stdout/stderr）；
//! - 控制台模式同时输出人类可读 stderr 与滚动文件日志。

use std::{
    fs,
    path::PathBuf,
    sync::OnceLock,
};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    fmt,
    layer::SubscriberExt,
    util::SubscriberInitExt,
    EnvFilter,
};

static LOG_GUARD: OnceLock<WorkerGuard> = OnceLock::new();
static ACTIVE_LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 默认日志目录：优先 `%ProgramData%\RsIndex\logs`。
pub fn default_log_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("RsIndex").join("logs")
    }
    #[cfg(not(windows))]
    {
        std::env::temp_dir().join("rs-index").join("logs")
    }
}

fn fallback_log_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("RsIndex")
            .join("logs")
    }
    #[cfg(not(windows))]
    {
        std::env::temp_dir().join("rs-index").join("logs")
    }
}

fn resolve_writable_log_dir() -> Option<PathBuf> {
    let primary = default_log_dir();
    if fs::create_dir_all(&primary).is_ok() {
        let probe = primary.join(".write_probe");
        if fs::write(&probe, b"ok").is_ok() {
            let _ = fs::remove_file(&probe);
            return Some(primary);
        }
    }
    let fallback = fallback_log_dir();
    if fs::create_dir_all(&fallback).is_ok() {
        return Some(fallback);
    }
    None
}

/// 初始化全局结构化日志（幂等，多次调用仅首次生效）。
/// - `also_stderr = true`：控制台/调试模式，同时输出到 stderr 与滚动文件；
/// - `also_stderr = false`：Session 0 SCM 模式，仅写入 JSON 结构化滚动文件。
pub fn init(also_stderr: bool) {
    if LOG_GUARD.get().is_some() {
        return;
    }

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("rs_service=info,rs_index_core=info"));

    if let Some(dir) = resolve_writable_log_dir() {
        let _ = ACTIVE_LOG_DIR.set(dir.clone());
        let file_appender = tracing_appender::rolling::daily(&dir, "rs-service.log");
        let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
        let _ = LOG_GUARD.set(guard);

        let file_layer = fmt::layer()
            .json()
            .with_writer(non_blocking)
            .with_target(true)
            .with_thread_names(true)
            .with_current_span(false);

        if also_stderr {
            let stderr_layer = fmt::layer()
                .compact()
                .with_writer(std::io::stderr)
                .with_target(false);
            let _ = tracing_subscriber::registry()
                .with(filter)
                .with(file_layer)
                .with(stderr_layer)
                .try_init();
        } else {
            let _ = tracing_subscriber::registry()
                .with(filter)
                .with(file_layer)
                .try_init();
        }
    } else if also_stderr {
        let stderr_layer = fmt::layer()
            .compact()
            .with_writer(std::io::stderr)
            .with_target(false);
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .try_init();
    }
}

/// 返回当前生效的日志目录（若尚未初始化则返回默认路径）。
pub fn active_log_dir() -> PathBuf {
    ACTIVE_LOG_DIR
        .get()
        .cloned()
        .unwrap_or_else(default_log_dir)
}

//! 服务启动策略，供 SCM 系统服务、单文件多入口与调试控制台共用。
#![deny(unsafe_code)]

pub mod logging;
#[allow(unsafe_code)]
pub mod persist;
pub mod telemetry;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod diagnose;

#[cfg(windows)]
mod catalog;
#[cfg(windows)]
mod delta;
#[cfg(windows)]
mod hardlinks;
#[cfg(windows)]
mod records;
#[cfg(windows)]
#[allow(unsafe_code)]
mod scm;
#[cfg(windows)]
#[allow(unsafe_code)]
mod security;
#[cfg(windows)]
mod server;
#[cfg(windows)]
#[allow(unsafe_code)]
mod storage;
#[cfg(windows)]
pub use diagnose::print_diagnose;
#[cfg(windows)]
pub use logging::default_log_dir;
#[cfg(windows)]
pub use scm::{
    default_db_path, default_program_data_dir, install_service, run_scm, spawn_parent_watchdog,
    uninstall_service,
};
#[cfg(windows)]
pub use server::{console, console_with_db};

#[cfg(all(windows, feature = "integration-fixture"))]
mod fixture;
#[cfg(all(windows, feature = "integration-fixture"))]
pub use fixture::serve_test_directory;

mod page;
pub use page::fetch_page;

use rs_index_core::{Checkpoint, JournalState, VolumeIdentity};
use rs_protocol::{wire, ErrorCode, Fault, Welcome, MAX_PAGE, SNAPSHOT_IDLE_MS, VERSION};

pub const SERVICE_NAME: &str = "RsIndex";
/// 管道归 SYSTEM 所有。交互用户可收发数据、读属性和安全描述符、同步等待。
/// 创建管道实例需要的 0x4 权限仅由服务端持有。
pub const PRODUCTION_PIPE_SDDL: &str = "O:SYG:SYD:P(A;;GA;;;SY)(A;;0x00120083;;;IU)";
pub const CLIENT_PIPE_ACCESS: u32 = 0x0012_0083;

pub fn negotiate(min: u16, max: u16) -> Result<Welcome, Fault> {
    if min == 0 || min > max {
        return Err(Fault::new(ErrorCode::BAD_REQUEST, "invalid version range"));
    }
    if !(min..=max).contains(&VERSION) {
        return Err(Fault::new(
            ErrorCode::VERSION_MISMATCH,
            "no common protocol version",
        ));
    }
    Ok(Welcome {
        version: VERSION,
        max_page: MAX_PAGE,
        max_response_bytes: wire::MAX_RESPONSE_BYTES as u32,
        snapshot_idle_ms: SNAPSHOT_IDLE_MS,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Startup {
    EnumerateMft,
    Replay { next_usn: i64 },
    JournalUnavailable,
}

/// 日志参数为空表示 Windows 已明确报告日志未启用。
/// 调用者须单独报告卷访问被拒绝或读取失败。
pub fn startup(
    volume: VolumeIdentity,
    journal: Option<JournalState>,
    db: Option<Checkpoint>,
) -> Startup {
    let Some(journal) = journal else {
        return Startup::JournalUnavailable;
    };
    match db {
        Some(c) if c.can_resume(volume, journal) => Startup::Replay {
            next_usn: c.next_usn,
        },
        _ => Startup::EnumerateMft,
    }
}

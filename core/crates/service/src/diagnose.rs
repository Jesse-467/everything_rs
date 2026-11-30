//! `rs-service --diagnose` 生产诊断快照（类似 doctor）：
//! 汇总 SCM 服务状态、命名管道存活探测、`.db` RSDB v2 完整性检查、
//! 最近滚动日志尾部以及 `telemetry.json` 性能指标，以 JSON 输出便于排障。

use crate::{
    logging,
    persist::{self, DbInspection},
    scm,
    telemetry::{self, TelemetrySnapshot},
    SERVICE_NAME,
};
use rs_protocol::PIPE_NAME;
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Serialize)]
pub struct ScmHealth {
    pub service_name: &'static str,
    pub installed: bool,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct LogHealth {
    pub directory: String,
    pub latest_file: Option<String>,
    pub tail_lines: Vec<String>,
}

#[derive(Serialize)]
pub struct DiagnoseReport {
    pub pipe_name: &'static str,
    pub pipe_reachable: bool,
    pub scm: ScmHealth,
    pub db_path: String,
    pub db_health: DbInspection,
    pub telemetry_path: String,
    pub telemetry: Option<TelemetrySnapshot>,
    pub telemetry_error: Option<String>,
    pub logs: LogHealth,
}

#[cfg(windows)]
fn probe_pipe(name: &str) -> bool {
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe { WaitNamedPipeW(wide.as_ptr(), 300) != 0 }
}

#[cfg(not(windows))]
fn probe_pipe(_name: &str) -> bool {
    false
}

#[cfg(windows)]
fn query_scm_health() -> ScmHealth {
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
        SERVICE_PAUSED, SERVICE_PAUSE_PENDING, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
        SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    };

    let svc_w: Vec<u16> = SERVICE_NAME.encode_utf16().chain([0]).collect();
    unsafe {
        let scm_h = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm_h.is_null() {
            return ScmHealth {
                service_name: SERVICE_NAME,
                installed: false,
                state: "unknown".to_owned(),
                error: Some(std::io::Error::last_os_error().to_string()),
            };
        }
        let svc_h = OpenServiceW(scm_h, svc_w.as_ptr(), SERVICE_QUERY_STATUS);
        if svc_h.is_null() {
            let err = std::io::Error::last_os_error();
            CloseServiceHandle(scm_h);
            let not_installed = err.raw_os_error() == Some(1060);
            return ScmHealth {
                service_name: SERVICE_NAME,
                installed: false,
                state: if not_installed {
                    "not_installed".to_owned()
                } else {
                    "unknown".to_owned()
                },
                error: if not_installed {
                    None
                } else {
                    Some(err.to_string())
                },
            };
        }
        let mut status: SERVICE_STATUS = std::mem::zeroed();
        let ok = QueryServiceStatus(svc_h, &mut status);
        let err = if ok == 0 {
            Some(std::io::Error::last_os_error().to_string())
        } else {
            None
        };
        CloseServiceHandle(svc_h);
        CloseServiceHandle(scm_h);

        let state = match status.dwCurrentState {
            SERVICE_STOPPED => "stopped",
            SERVICE_START_PENDING => "start_pending",
            SERVICE_STOP_PENDING => "stop_pending",
            SERVICE_RUNNING => "running",
            SERVICE_PAUSE_PENDING => "pause_pending",
            SERVICE_PAUSED => "paused",
            _ => "unknown",
        }
        .to_owned();

        ScmHealth {
            service_name: SERVICE_NAME,
            installed: true,
            state,
            error: err,
        }
    }
}

#[cfg(not(windows))]
fn query_scm_health() -> ScmHealth {
    ScmHealth {
        service_name: SERVICE_NAME,
        installed: false,
        state: "unsupported_os".to_owned(),
        error: None,
    }
}

fn inspect_logs(dir: &Path) -> LogHealth {
    let mut latest: Option<(std::time::SystemTime, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    if latest.as_ref().is_none_or(|(t, _)| modified > *t) {
                        latest = Some((modified, path));
                    }
                }
            }
        }
    }
    let Some((_, file)) = latest else {
        return LogHealth {
            directory: dir.display().to_string(),
            latest_file: None,
            tail_lines: Vec::new(),
        };
    };
    let tail_lines = fs::read_to_string(&file)
        .map(|content| {
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.len().saturating_sub(15);
            lines[start..].iter().map(|s| (*s).to_owned()).collect()
        })
        .unwrap_or_default();

    LogHealth {
        directory: dir.display().to_string(),
        latest_file: Some(file.display().to_string()),
        tail_lines,
    }
}

pub fn collect_report(db_path: Option<&Path>) -> DiagnoseReport {
    let db = db_path
        .map(Path::to_path_buf)
        .unwrap_or_else(scm::default_db_path);
    let telemetry_path = telemetry::default_telemetry_path();
    let (telemetry, telemetry_error) = match telemetry::Telemetry::load_from_file(&telemetry_path) {
        Ok(snap) => (Some(snap), None),
        Err(e) => (None, Some(e.to_string())),
    };
    DiagnoseReport {
        pipe_name: PIPE_NAME,
        pipe_reachable: probe_pipe(PIPE_NAME),
        scm: query_scm_health(),
        db_path: db.display().to_string(),
        db_health: persist::inspect_db(&db),
        telemetry_path: telemetry_path.display().to_string(),
        telemetry,
        telemetry_error,
        logs: inspect_logs(&logging::active_log_dir()),
    }
}

pub fn print_diagnose(db_path: Option<&Path>) -> std::io::Result<()> {
    let report = collect_report(db_path);
    let json = serde_json::to_string_pretty(&report)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    println!("{json}");
    Ok(())
}

//! Windows Service Control Manager (SCM) 注册、卸载、运行与父进程看门狗。
//! - 服务名：`RsIndex`（LocalSystem，自动启动）
//! - 机器级数据与服务副本目录：`C:\ProgramData\RsSearch\`（防下载目录被删与提权篡改）

use std::{
    ffi::c_void,
    fs, io,
    path::{Path, PathBuf},
    ptr,
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};
use tokio::sync::oneshot;
use windows_sys::Win32::{
    Foundation::{CloseHandle, NO_ERROR},
    System::{
        Services::{
            ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW,
            DeleteService, OpenSCManagerW, OpenServiceW, RegisterServiceCtrlHandlerExW,
            SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW, SC_MANAGER_ALL_ACCESS,
            SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
            SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
            SERVICE_ERROR_NORMAL, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
            SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW,
            SERVICE_WIN32_OWN_PROCESS,
        },
        Threading::{OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE},
    },
};

use crate::{server, SERVICE_NAME};

const DISPLAY_NAME: &str = "RsSearch NTFS Index Service";

struct ScmArgs {
    drive: Option<String>,
    db_path: Option<PathBuf>,
}

static SCM_ARGS: OnceLock<ScmArgs> = OnceLock::new();
static STOP_TX: OnceLock<Mutex<Option<oneshot::Sender<()>>>> = OnceLock::new();
static STATUS_HANDLE: OnceLock<Mutex<usize>> = OnceLock::new();

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// 机器级数据目录（默认 `C:\ProgramData\RsSearch`）。
pub fn default_program_data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("RsSearch")
}

/// 默认 `.db` 索引落盘路径（`C:\ProgramData\RsSearch\index.db`）。
pub fn default_db_path() -> PathBuf {
    default_program_data_dir().join("index.db")
}

/// 便携模式看门狗：监听普通权限父 GUI 进程，无论正常退出或 taskkill /F 强杀均在 1ms 内退出服务。
pub fn spawn_parent_watchdog(pid: u32) {
    thread::Builder::new()
        .name("rs-parent-watchdog".into())
        .spawn(move || unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                std::process::exit(0);
            }
            WaitForSingleObject(handle, INFINITE);
            CloseHandle(handle);
            std::process::exit(0);
        })
        .expect("failed to spawn parent watchdog thread");
}

/// 将单文件 `.exe` 复制到受保护目录 `C:\ProgramData\RsSearch\rs-search.exe`，注册并启动 `RsIndex` 系统服务。
pub fn install_service(
    source_exe: &Path,
    drive: Option<&str>,
    db_path: Option<&Path>,
) -> io::Result<String> {
    let install_dir = default_program_data_dir();
    fs::create_dir_all(&install_dir)?;
    let target_exe = install_dir.join("rs-search.exe");

    // 若服务已运行，先停止以便更新副本
    let _ = stop_existing_service();

    if source_exe != target_exe {
        fs::copy(source_exe, &target_exe)?;
    }

    let db = db_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_db_path);
    let scope_arg = match drive {
        Some(v) => format!("--volume \"{v}\""),
        None => "--all-fixed".to_owned(),
    };
    let bin_path = format!(
        "\"{}\" --service-scm {} --db-path \"{}\"",
        target_exe.display(),
        scope_arg,
        db.display()
    );

    let svc_name_w = to_wide_null(SERVICE_NAME);
    let disp_name_w = to_wide_null(DISPLAY_NAME);
    let bin_path_w = to_wide_null(&bin_path);

    unsafe {
        let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS);
        if scm.is_null() {
            return Err(io::Error::last_os_error());
        }

        let existing = OpenServiceW(scm, svc_name_w.as_ptr(), SERVICE_ALL_ACCESS);
        let svc = if !existing.is_null() {
            if ChangeServiceConfigW(
                existing,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                bin_path_w.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                disp_name_w.as_ptr(),
            ) == 0
            {
                let err = io::Error::last_os_error();
                CloseServiceHandle(existing);
                CloseServiceHandle(scm);
                return Err(err);
            }
            existing
        } else {
            let created = CreateServiceW(
                scm,
                svc_name_w.as_ptr(),
                disp_name_w.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                bin_path_w.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(), // LocalSystem
                ptr::null(),
            );
            if created.is_null() {
                let err = io::Error::last_os_error();
                CloseServiceHandle(scm);
                return Err(err);
            }
            created
        };

        if StartServiceW(svc, 0, ptr::null()) == 0 {
            let err = io::Error::last_os_error();
            // 1056 = ERROR_SERVICE_ALREADY_RUNNING
            if err.raw_os_error() != Some(1056) {
                CloseServiceHandle(svc);
                CloseServiceHandle(scm);
                return Err(err);
            }
        }

        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
    }

    Ok(format!(
        "已安装并启动系统服务 {}（索引缓存：{}）",
        SERVICE_NAME,
        db.display()
    ))
}

fn stop_existing_service() -> io::Result<()> {
    let svc_name_w = to_wide_null(SERVICE_NAME);
    unsafe {
        let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS);
        if scm.is_null() {
            return Err(io::Error::last_os_error());
        }
        let svc = OpenServiceW(scm, svc_name_w.as_ptr(), SERVICE_ALL_ACCESS);
        if svc.is_null() {
            CloseServiceHandle(scm);
            return Ok(());
        }
        let mut status: SERVICE_STATUS = std::mem::zeroed();
        let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
    }
    thread::sleep(Duration::from_millis(600));
    Ok(())
}

/// 停止并卸载 `RsIndex` 系统服务；可选清理 `C:\ProgramData\RsSearch\index.db`。
pub fn uninstall_service(remove_data: bool) -> io::Result<String> {
    let svc_name_w = to_wide_null(SERVICE_NAME);
    unsafe {
        let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS);
        if scm.is_null() {
            return Err(io::Error::last_os_error());
        }
        let svc = OpenServiceW(scm, svc_name_w.as_ptr(), SERVICE_ALL_ACCESS);
        if svc.is_null() {
            let err = io::Error::last_os_error();
            CloseServiceHandle(scm);
            // 1060 = ERROR_SERVICE_DOES_NOT_EXIST
            if err.raw_os_error() == Some(1060) {
                return Ok("系统服务未安装，无需卸载".to_owned());
            }
            return Err(err);
        }
        let mut status: SERVICE_STATUS = std::mem::zeroed();
        let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
        thread::sleep(Duration::from_millis(500));
        if DeleteService(svc) == 0 {
            let err = io::Error::last_os_error();
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
            return Err(err);
        }
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
    }

    if remove_data {
        let _ = fs::remove_file(default_db_path());
    }
    Ok(format!("已停止并卸载系统服务 {SERVICE_NAME}"))
}

/// 由 Windows SCM 拉起的主入口（`--service-scm`）。
pub fn run_scm(drive: Option<String>, db_path: Option<PathBuf>) -> io::Result<()> {
    crate::logging::init(false);
    tracing::info!(?drive, ?db_path, "启动 Windows SCM 服务 (Session 0)");
    let _ = SCM_ARGS.set(ScmArgs { drive, db_path });
    let mut name_w = to_wide_null(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name_w.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    unsafe {
        if StartServiceCtrlDispatcherW(table.as_ptr()) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn report_status(state: u32, controls_accepted: u32, exit_code: u32) {
    let raw = STATUS_HANDLE
        .get()
        .and_then(|m| m.lock().ok())
        .map(|g| *g)
        .unwrap_or(0);
    if raw == 0 {
        return;
    }
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls_accepted,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 3000,
    };
    unsafe {
        SetServiceStatus(raw as SERVICE_STATUS_HANDLE, &status);
    }
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report_status(SERVICE_STOP_PENDING, 0, NO_ERROR);
            if let Some(tx) = STOP_TX
                .get()
                .and_then(|lock| lock.lock().ok())
                .and_then(|mut guard| guard.take())
            {
                let _ = tx.send(());
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => NO_ERROR,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name_w = to_wide_null(SERVICE_NAME);
    let handle = RegisterServiceCtrlHandlerExW(
        name_w.as_ptr(),
        Some(service_ctrl_handler),
        ptr::null_mut(),
    );
    if handle.is_null() {
        return;
    }
    let _ = STATUS_HANDLE.set(Mutex::new(handle as usize));
    report_status(SERVICE_START_PENDING, 0, NO_ERROR);

    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let _ = STOP_TX.set(Mutex::new(Some(stop_tx)));

    let (drive, db_path) = SCM_ARGS
        .get()
        .map(|a| (a.drive.clone(), a.db_path.clone()))
        .unwrap_or((None, Some(default_db_path())));

    report_status(
        SERVICE_RUNNING,
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        NO_ERROR,
    );

    let exit_code = match server::run_with_stop(drive.as_deref(), db_path, async {
        let _ = stop_rx.await;
    }) {
        Ok(()) => NO_ERROR,
        Err(_) => 1,
    };

    report_status(SERVICE_STOPPED, 0, exit_code);
}

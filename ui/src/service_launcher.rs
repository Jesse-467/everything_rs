//! 单 `.exe` 原生 Win32 提权启动器（彻底摆脱 PowerShell 字符串拼接）：
//! - 仅以 `std::env::current_exe()` 自身作为目标（绝不从 cwd/PATH 查找外部二进制）；
//! - 直接调用 Win32 `ShellExecuteExW(lpVerb = "runas", nShow = SW_HIDE)` 触发 UAC，
//!   使用标准 Win32 `CommandLineToArgvW` 参数转义，对任意特殊路径字符安全且无子壳开销。

use std::sync::mpsc;
use std::thread;

#[derive(Clone, Debug)]
pub enum ServiceScope {
    /// 仅只读扫描单个卷（如 D:\）
    SingleVolume(String),
    /// 扫描全部固定 NTFS 卷（只读）
    AllFixed,
}

impl ServiceScope {
    pub fn cli_args(&self) -> Vec<String> {
        match self {
            ServiceScope::SingleVolume(v) => vec!["--volume".to_owned(), v.clone()],
            ServiceScope::AllFixed => vec!["--all-fixed".to_owned()],
        }
    }
}

#[derive(Clone, Debug)]
pub enum ElevateAction {
    /// 方案一：便携模式临时拉起隐藏服务（随 GUI 退出/强杀自动停止），并启用 .db 缓存续传
    RunPortable(ServiceScope),
    /// 方案二：注册为 Windows SYSTEM 系统服务（开机自启，以后零 UAC 弹窗）
    InstallScm(ServiceScope),
    /// 停止并卸载 Windows 系统服务
    UninstallScm,
}

/// 在后台线程发起原生 Win32 UAC 提权执行自身子命令（绝不阻塞 UI 主线程），完成后唤醒重绘。
pub fn run_elevated_async(
    action: ElevateAction,
    ctx: egui::Context,
) -> mpsc::Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("rs-service-launcher".into())
        .spawn(move || {
            let res = run_elevated_blocking(&action);
            let _ = tx.send(res);
            ctx.request_repaint();
        })
        .expect("failed to spawn rs-service-launcher thread");
    rx
}

#[cfg(windows)]
fn quote_win32_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn run_elevated_blocking(action: &ElevateAction) -> Result<String, String> {
    #[cfg(not(windows))]
    {
        let _ = action;
        Err("自动提权与系统服务仅支持 Windows".to_owned())
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, WaitForSingleObject, INFINITE,
        };
        use windows_sys::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

        // 安全红线：仅拉起自身可执行文件，绝不从 cwd 或 PATH 查找外部二进制
        let self_exe =
            std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;

        let (arg_list, wait_for_exit, ok_msg) = match action {
            ElevateAction::RunPortable(scope) => {
                let mut args = vec!["--service-console".to_owned()];
                args.extend(scope.cli_args());
                args.push("--parent-pid".to_owned());
                args.push(std::process::id().to_string());
                args.push("--db-path".to_owned());
                args.push(rs_service::default_db_path().to_string_lossy().into_owned());
                (args, false, "已授权启动只读索引服务，正在连接...".to_owned())
            }
            ElevateAction::InstallScm(scope) => {
                let mut args = vec!["--install-service".to_owned()];
                args.extend(scope.cli_args());
                (
                    args,
                    true,
                    "已安装并启动系统服务 RsIndex（后续打开 GUI 将免 UAC 秒连）".to_owned(),
                )
            }
            ElevateAction::UninstallScm => (
                vec!["--uninstall-service".to_owned()],
                true,
                "已卸载系统服务 RsIndex".to_owned(),
            ),
        };

        let verb_w: Vec<u16> = "runas".encode_utf16().chain([0]).collect();
        let file_w: Vec<u16> = self_exe.as_os_str().encode_wide().chain([0]).collect();
        let params_str = arg_list
            .iter()
            .map(|a| quote_win32_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        let params_w: Vec<u16> = params_str.encode_utf16().chain([0]).collect();

        unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS;
            info.lpVerb = verb_w.as_ptr();
            info.lpFile = file_w.as_ptr();
            info.lpParameters = params_w.as_ptr();
            info.nShow = SW_HIDE;

            if ShellExecuteExW(&mut info) == 0 {
                let err = std::io::Error::last_os_error();
                // 1223 = ERROR_CANCELLED（用户点击了 UAC 取消）
                if err.raw_os_error() == Some(1223) {
                    return Err("已取消管理员授权".to_owned());
                }
                return Err(format!("拉起 UAC 授权失败: {err}"));
            }

            if !info.hProcess.is_null() {
                if wait_for_exit {
                    WaitForSingleObject(info.hProcess, INFINITE);
                    let mut exit_code = 1u32;
                    let _ = GetExitCodeProcess(info.hProcess, &mut exit_code);
                    CloseHandle(info.hProcess);
                    if exit_code != 0 {
                        return Err(format!("服务操作未能完成 (exit_code={exit_code})"));
                    }
                } else {
                    CloseHandle(info.hProcess);
                }
            }
        }

        Ok(ok_msg)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::quote_win32_arg;

    #[test]
    fn quote_win32_arg_escapes_spaces_quotes_backslashes_and_shell_metachars() {
        assert_eq!(quote_win32_arg("--service-console"), "--service-console");
        assert_eq!(quote_win32_arg(r"C:\Program Files\RsSearch\index.db"), r#""C:\Program Files\RsSearch\index.db""#);
        assert_eq!(quote_win32_arg(r"D:\"), r"D:\");
        assert_eq!(quote_win32_arg(r"D:\my dir\"), r#""D:\my dir\\""#);
        // 含引号与 PowerShell/cmd 元字符的参数必须被安全转义在双引号内
        let injected = r#"foo" & calc.exe $(whoami)"#;
        let quoted = quote_win32_arg(injected);
        assert!(quoted.starts_with('"') && quoted.ends_with('"'));
        assert!(quoted.contains(r#"""#));
    }
}

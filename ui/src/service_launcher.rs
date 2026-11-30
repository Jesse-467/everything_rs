//! 单 `.exe` 提权启动器（安全加固版）：
//! - 严禁扫描当前工作目录（cwd）查找外部 exe，彻底杜绝同名提权劫持；
//! - 始终以 `std::env::current_exe()` 自身作为唯一目标，按参数分流：
//!   1. 便携临时模式：`--service-console ... --parent-pid <GUI_PID> --db-path <ProgramData\RsSearch\index.db>`
//!   2. 系统服务安装：`--install-service ...`（一次 UAC 后永久开机自启、免弹窗）
//!   3. 系统服务卸载：`--uninstall-service`

use std::sync::mpsc;
use std::thread;

#[derive(Clone, Debug)]
pub enum ServiceScope {
    /// 开发联调默认仅只读扫描单个卷（如 D:\），速度快且不影响工作盘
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

/// 在后台线程发起 UAC 提权执行自身子命令（绝不阻塞 UI 主线程），完成后唤醒重绘。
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

fn run_elevated_blocking(action: &ElevateAction) -> Result<String, String> {
    #[cfg(not(windows))]
    {
        let _ = action;
        Err("自动提权与系统服务仅支持 Windows".to_owned())
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

        let escaped_exe = self_exe.to_string_lossy().replace('\'', "''");
        let escaped_args: Vec<String> = arg_list
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "''")))
            .collect();
        let wait_flag = if wait_for_exit { " -Wait" } else { "" };

        let ps_cmd = format!(
            "Start-Process -FilePath '{escaped_exe}' -ArgumentList @({}) -Verb RunAs -WindowStyle Hidden{wait_flag}",
            escaped_args.join(",")
        );

        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps_cmd,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("拉起 UAC 授权失败: {e}"))?;

        if output.status.success() {
            Ok(ok_msg)
        } else {
            Err("已取消管理员授权，或操作未能完成".to_owned())
        }
    }
}

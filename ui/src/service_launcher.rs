//! 按需 UAC 授权拉起后台只读索引服务（rs-service.exe），并绑定当前 GUI 的 PID：
//! - GUI 自身始终保持普通用户权限（asInvoker）运行；
//! - 通过 Windows `RunAs` 以隐藏窗口方式拉起 `rs-service.exe --console ... --parent-pid <GUI_PID>`；
//! - 当 GUI 正常退出、崩溃或被 taskkill /F 强杀时，服务内核看门狗立即感知并自动退出。

use std::path::PathBuf;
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

/// 在常见发布路径与开发工作区路径中定位 `rs-service.exe`。
pub fn locate_service_exe() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // 1. 发布形态：rs-service.exe 与 rs-search-ui.exe 同目录
            candidates.push(dir.join("rs-service.exe"));
            // 2. 开发形态：rs_tool/ui/target/release/rs-search-ui.exe -> rs_tool/core/target/release/rs-service.exe
            if let Some(repo_root) = dir.parent().and_then(|p| p.parent()).and_then(|p| p.parent())
            {
                candidates.push(repo_root.join("core").join("target").join("release").join("rs-service.exe"));
                candidates.push(repo_root.join("core").join("target").join("debug").join("rs-service.exe"));
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("rs-service.exe"));
        candidates.push(cwd.join("core").join("target").join("release").join("rs-service.exe"));
        candidates.push(cwd.join("..").join("core").join("target").join("release").join("rs-service.exe"));
        candidates.push(cwd.join("..").join("core").join("target").join("debug").join("rs-service.exe"));
    }

    candidates.into_iter().find(|p| p.is_file())
}

/// 在后台线程发起 UAC 授权拉起服务（绝不阻塞 UI 主线程），完成后回调唤醒重绘。
pub fn launch_elevated_async(
    scope: ServiceScope,
    ctx: egui::Context,
) -> mpsc::Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("rs-service-launcher".into())
        .spawn(move || {
            let res = launch_elevated_blocking(&scope);
            let _ = tx.send(res);
            ctx.request_repaint();
        })
        .expect("failed to spawn rs-service-launcher thread");
    rx
}

fn launch_elevated_blocking(scope: &ServiceScope) -> Result<String, String> {
    #[cfg(not(windows))]
    {
        let _ = scope;
        Err("自动提权启动仅支持 Windows".to_owned())
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let Some(exe_path) = locate_service_exe() else {
            return Err(
                "未找到 rs-service.exe，请先在 core 目录执行 cargo build --release -p rs-service"
                    .to_owned(),
            );
        };

        let gui_pid = std::process::id();
        let mut arg_list = vec!["--console".to_owned()];
        arg_list.extend(scope.cli_args());
        arg_list.push("--parent-pid".to_owned());
        arg_list.push(gui_pid.to_string());

        let escaped_exe = exe_path.to_string_lossy().replace('\'', "''");
        let escaped_args: Vec<String> = arg_list
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "''")))
            .collect();

        let ps_cmd = format!(
            "Start-Process -FilePath '{escaped_exe}' -ArgumentList @({}) -Verb RunAs -WindowStyle Hidden",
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
            Ok("已授权启动只读索引服务，正在连接...".to_owned())
        } else {
            Err("已取消管理员授权，或服务启动失败".to_owned())
        }
    }
}

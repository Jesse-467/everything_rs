//! 基础文件操作与安全红线守卫。
//! - 严格以普通用户权限运行（无 UAC 提权）；
//! - 内置 SAFE_READONLY_MODE 开关，开发期默认开启，严禁对宿主机文件产生误删风险；
//! - 删除操作仅允许经由 `trash` crate 安全移至系统回收站。

use std::path::Path;
use std::process::Command;

/// 安全红线开关：开发期默认为 true，拦截所有删除操作，防止误删宿主机文件。
/// 联调完成并确认无误后，方可按需关闭。
pub const SAFE_READONLY_MODE: bool = true;

/// 复制完整路径到系统剪贴板。
pub fn copy_paths_to_clipboard(paths: &[String]) -> Result<String, String> {
    if paths.is_empty() {
        return Err("未选中任何条目".to_owned());
    }
    let joined = paths.join("\r\n");
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("剪贴板不可用: {e}"))?;
    clipboard
        .set_text(joined)
        .map_err(|e| format!("写入剪贴板失败: {e}"))?;
    Ok(format!("已复制 {} 条路径", paths.len()))
}

/// 打开文件或目录（普通用户权限默认关联程序）。
pub fn open_entry(full_path: &str) -> Result<String, String> {
    if !Path::new(full_path).exists() {
        return Err(format!("路径不存在（Mock 虚拟数据或已移动）: {full_path}"));
    }

    #[cfg(target_os = "windows")]
    {
        // 使用 explorer.exe 以普通用户上下文打开默认关联程序，无需 cmd 窗口闪烁
        Command::new("explorer.exe")
            .arg(full_path)
            .spawn()
            .map_err(|e| format!("打开失败: {e}"))?;
        Ok(format!("已打开: {full_path}"))
    }

    #[cfg(not(target_os = "windows"))]
    {
        Err(format!("非 Windows 环境跳过打开: {full_path}"))
    }
}

/// 在资源管理器中定位并选中目标文件/目录。
pub fn open_parent_dir(full_path: &str) -> Result<String, String> {
    let path = Path::new(full_path);
    if !path.exists() {
        return Err(format!("路径不存在（Mock 虚拟数据或已移动）: {full_path}"));
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .arg(format!("/select,{full_path}"))
            .spawn()
            .map_err(|e| format!("打开目录失败: {e}"))?;
        Ok(format!("已在资源管理器中定位: {full_path}"))
    }

    #[cfg(not(target_os = "windows"))]
    {
        Err(format!("非 Windows 环境跳过定位: {full_path}"))
    }
}

/// 安全移至系统回收站（严禁永久删除，且受 SAFE_READONLY_MODE 硬性保护）。
pub fn move_to_recycle_bin(paths: &[String]) -> Result<String, String> {
    if SAFE_READONLY_MODE {
        return Err(
            "安全保护：SAFE_READONLY_MODE 已开启，已拦截删除操作（仅允许浏览与复制）".to_owned(),
        );
    }
    if paths.is_empty() {
        return Err("未选中任何条目".to_owned());
    }
    let existing: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|p| Path::new(p).exists())
        .collect();
    if existing.is_empty() {
        return Err("选中路径在本地磁盘不存在，已跳过".to_owned());
    }
    trash::delete_all(&existing).map_err(|e| format!("移至回收站失败: {e}"))?;
    Ok(format!("已安全移至回收站: {} 项", existing.len()))
}
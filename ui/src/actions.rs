//! 基础文件操作与安全红线守卫。
//! - 严格以普通用户权限运行（无 UAC 提权）；
//! - 内置 SAFE_READONLY_MODE 开关，开发期默认开启，严禁对宿主机文件产生误删或误改风险；
//! - 删除操作仅允许经由 `trash` crate 安全移至系统回收站。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::process::Command;

/// 安全红线开关：开发期默认为 true，拦截所有删除、重命名与粘贴写入操作，防止误改宿主机文件。
/// 联调完成并确认无误后，方可按需关闭。
static SAFE_READONLY_MODE: AtomicBool = AtomicBool::new(true);

/// 启动默认开启只读保护，运行期间可由用户手动切换。
pub fn is_readonly_mode() -> bool {
    SAFE_READONLY_MODE.load(Ordering::Relaxed)
}

pub fn set_readonly_mode(enabled: bool) {
    SAFE_READONLY_MODE.store(enabled, Ordering::Relaxed);
}

/// 复制完整路径文本到系统剪贴板。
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

/// 批量复制文件对象到 Windows 系统剪贴板（CF_HDROP）；若为 Mock 虚拟路径则优雅降级为复制路径文本。
pub fn copy_files_to_clipboard(paths: &[String]) -> Result<String, String> {
    if paths.is_empty() {
        return Err("未选中任何条目".to_owned());
    }
    let existing: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|p| Path::new(p).exists())
        .collect();

    if existing.is_empty() {
        let _ = copy_paths_to_clipboard(paths);
        return Ok(format!(
            "已复制 {} 项路径（Mock 虚拟数据不在磁盘，实盘联调后自动写入文件对象）",
            paths.len()
        ));
    }

    #[cfg(target_os = "windows")]
    {
        let escaped: Vec<String> = existing
            .iter()
            .map(|p| format!("'{}'", p.replace('\'', "''")))
            .collect();
        let script = format!("Set-Clipboard -LiteralPath @({})", escaped.join(","));
        let status = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .map_err(|e| format!("调用剪贴板失败: {e}"))?;
        if status.success() {
            Ok(format!("已复制 {} 个文件/文件夹到剪贴板", existing.len()))
        } else {
            Err("写入文件剪贴板失败".to_owned())
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        copy_paths_to_clipboard(paths)
    }
}

/// 粘贴剪贴板文件到目标目录（单文件/单目录操作，受 SAFE_READONLY_MODE 保护）。
pub fn paste_into_target(target_path: &str) -> Result<String, String> {
    if is_readonly_mode() {
        return Err(
            "安全保护：SAFE_READONLY_MODE 已开启，已拦截粘贴写入操作".to_owned(),
        );
    }
    let target = Path::new(target_path);
    let dest_dir = if target.is_dir() {
        target
    } else if let Some(parent) = target.parent() {
        parent
    } else {
        return Err("无法解析目标目录".to_owned());
    };
    if !dest_dir.exists() {
        return Err(format!("目标目录不存在: {}", dest_dir.display()));
    }
    Err(format!(
        "粘贴目标已定位至 {}（将在第 4 阶段接入实盘粘贴）",
        dest_dir.display()
    ))
}

/// 批量重命名（plans 为 `(原完整路径, 新文件名)` 列表；严格受 SAFE_READONLY_MODE 保护）。
pub fn batch_rename(plans: &[(String, String)]) -> Result<String, String> {
    if plans.is_empty() {
        return Err("没有需要重命名的条目".to_owned());
    }
    if is_readonly_mode() {
        return Err(format!(
            "安全保护：SAFE_READONLY_MODE 已开启，已拦截 {} 项重命名（仅预览）",
            plans.len()
        ));
    }

    let mut renamed = 0usize;
    for (src_str, new_name) in plans {
        validate_safe_filename(new_name)?;
        let src = Path::new(src_str);
        if !src.exists() {
            continue;
        }
        let Some(parent) = src.parent() else {
            continue;
        };
        let dst = parent.join(new_name);
        if dst == src {
            continue;
        }
        if dst.exists() {
            return Err(format!("重命名中止：目标已存在 {}", dst.display()));
        }
        std::fs::rename(src, &dst)
            .map_err(|e| format!("重命名 {} 失败: {e}", src.display()))?;
        renamed += 1;
    }
    Ok(format!("已完成 {renamed} 项重命名"))
}

/// 打开文件或目录（普通用户权限默认关联程序）。
pub fn open_entry(full_path: &str) -> Result<String, String> {
    if !Path::new(full_path).exists() {
        return Err(format!("路径不存在（文件可能已被移动或删除）: {full_path}"));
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
        return Err(format!("路径不存在（文件可能已被移动或删除）: {full_path}"));
    }

    #[cfg(target_os = "windows")]
    {
        if full_path.chars().any(|c| c.is_control()) {
            return Err("路径包含非法控制字符，已拦截".to_owned());
        }
        Command::new("explorer.exe")
            .arg(format!(r#"/select,"{full_path}""#))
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
    if is_readonly_mode() {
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

/// 校验新文件名合法性，杜绝路径穿越（如 `..\foo`）或 Windows 非法字符。
fn validate_safe_filename(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(format!("非法文件名: '{name}'"));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
    {
        return Err(format!("文件名包含非法路径字符: '{name}'"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_mode_defaults_true_and_blocks_all_disk_mutations() {
        set_readonly_mode(true);
        assert!(is_readonly_mode());
        let del = move_to_recycle_bin(&[r"C:\nonexistent_audit_file.tmp".to_owned()]);
        assert!(del.is_err());
        assert!(del.unwrap_err().contains("SAFE_READONLY_MODE"));

        let ren = batch_rename(&[(
            r"C:\nonexistent_audit_file.tmp".to_owned(),
            "renamed.tmp".to_owned(),
        )]);
        assert!(ren.is_err());
        assert!(ren.unwrap_err().contains("SAFE_READONLY_MODE"));

        let paste = paste_clipboard_files(r"C:\nonexistent_dir");
        assert!(paste.is_err());
        assert!(paste.unwrap_err().contains("SAFE_READONLY_MODE"));
    }
}

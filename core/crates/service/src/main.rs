#[cfg(windows)]
fn spawn_parent_watchdog(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    };

    std::thread::Builder::new()
        .name("rs-parent-watchdog".into())
        .spawn(move || unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                // 父 GUI 进程已不存在，立即结束服务进程
                std::process::exit(0);
            }
            WaitForSingleObject(handle, INFINITE);
            CloseHandle(handle);
            // 父 GUI 进程已退出（含正常关闭、崩溃或 taskkill /F），内核唤醒后立即自动退出服务
            std::process::exit(0);
        })
        .expect("failed to spawn parent watchdog thread");
}

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut console_mode = false;
    let mut volume: Option<String> = None;
    let mut all_fixed = false;
    let mut parent_pid: Option<u32> = None;

    let mut i = 0;
    while i < raw_args.len() {
        match raw_args[i].as_str() {
            "--console" => {
                console_mode = true;
                i += 1;
            }
            "--all-fixed" => {
                all_fixed = true;
                i += 1;
            }
            "--volume" => {
                let Some(drive) = raw_args.get(i + 1) else {
                    return Err(usage());
                };
                volume = Some(drive.clone());
                i += 2;
            }
            "--parent-pid" => {
                let Some(val) = raw_args.get(i + 1) else {
                    return Err(usage());
                };
                let pid: u32 = val.parse().map_err(|_| usage())?;
                if pid == 0 {
                    return Err(usage());
                }
                parent_pid = Some(pid);
                i += 2;
            }
            _ => return Err(usage()),
        }
    }

    if !console_mode || (all_fixed == volume.is_some()) {
        return Err(usage());
    }

    if let Some(pid) = parent_pid {
        spawn_parent_watchdog(pid);
    }

    rs_service::console(volume.as_deref())
}

#[cfg(windows)]
fn usage() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "用法：rs-service --console (--volume D:\\ | --all-fixed) [--parent-pid <PID>]",
    )
}

#[cfg(not(windows))]
fn main() {
    eprintln!("命名管道控制台服务需要 Windows");
    std::process::exit(2)
}

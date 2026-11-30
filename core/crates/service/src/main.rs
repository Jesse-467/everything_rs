#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::path::PathBuf;

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut console_mode = false;
    let mut scm_mode = false;
    let mut install_mode = false;
    let mut uninstall_mode = false;
    let mut diagnose_mode = false;
    let mut volume: Option<String> = None;
    let mut all_fixed = false;
    let mut parent_pid: Option<u32> = None;
    let mut db_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < raw_args.len() {
        match raw_args[i].as_str() {
            "--console" => {
                console_mode = true;
                i += 1;
            }
            "--service-scm" | "--scm" => {
                scm_mode = true;
                i += 1;
            }
            "--install-service" => {
                install_mode = true;
                i += 1;
            }
            "--uninstall-service" => {
                uninstall_mode = true;
                i += 1;
            }
            "--diagnose" => {
                diagnose_mode = true;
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
            "--db-path" => {
                let Some(p) = raw_args.get(i + 1) else {
                    return Err(usage());
                };
                db_path = Some(PathBuf::from(p));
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

    if diagnose_mode {
        return rs_service::print_diagnose(db_path.as_deref());
    }
    if install_mode {
        let exe = std::env::current_exe()?;
        let msg = rs_service::install_service(&exe, volume.as_deref(), db_path.as_deref())?;
        println!("{msg}");
        return Ok(());
    }
    if uninstall_mode {
        let msg = rs_service::uninstall_service(false)?;
        println!("{msg}");
        return Ok(());
    }
    if scm_mode {
        return rs_service::run_scm(volume, db_path.or_else(|| Some(rs_service::default_db_path())));
    }
    if !console_mode || (all_fixed == volume.is_some()) {
        return Err(usage());
    }

    if let Some(pid) = parent_pid {
        rs_service::spawn_parent_watchdog(pid);
    }

    rs_service::logging::init(true);
    rs_service::console_with_db(volume.as_deref(), db_path)
}

#[cfg(windows)]
fn usage() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "用法：rs-service (--console (--volume D:\\ | --all-fixed) [--db-path <path>] [--parent-pid <PID>] | --service-scm | --install-service | --uninstall-service | --diagnose [--db-path <path>])",
    )
}

#[cfg(not(windows))]
fn main() {
    eprintln!("命名管道控制台服务需要 Windows");
    std::process::exit(2)
}

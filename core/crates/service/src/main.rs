#[cfg(windows)]
fn main() -> std::io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, flag, drive] if mode == "--console" && flag == "--volume" => {
            rs_service::console(Some(drive))
        }
        [mode, flag] if mode == "--console" && flag == "--all-fixed" => rs_service::console(None),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "用法：rs-service --console --volume D:\\ 或 --console --all-fixed",
        )),
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("命名管道控制台服务需要 Windows");
    std::process::exit(2)
}

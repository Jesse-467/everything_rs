//! 普通权限客户端，支持实盘查询、状态检查和离线握手样本。
#![forbid(unsafe_code)]

use rs_sdk::{
    protocol::{Request, VERSION},
    RequestWriter,
};
use std::io;
#[cfg(windows)]
mod live;

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args != ["wire-example"] {
        #[cfg(windows)]
        return live::run(&args);
        #[cfg(not(windows))]
        return Err(io::Error::other("实盘查询需要 Windows"));
    }
    let mut writer = RequestWriter::new(Vec::new());
    writer.send(&Request::Hello {
        min: VERSION,
        max: VERSION,
    })?;
    let frame = writer.into_inner();
    let hex: Vec<_> = frame.iter().map(|byte| format!("{byte:02x}")).collect();
    println!("{}", hex.join(" "));
    Ok(())
}

//! 离线联调入口，将握手帧以十六进制输出到标准输出。
#![forbid(unsafe_code)]

use rs_sdk::{
    protocol::{Request, VERSION},
    RequestWriter,
};
use std::io;

fn main() -> io::Result<()> {
    if std::env::args().skip(1).collect::<Vec<_>>() != ["wire-example"] {
        eprintln!("usage: rs-cli wire-example");
        std::process::exit(2);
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

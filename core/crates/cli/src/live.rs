use rs_sdk::{protocol::*, PipeClient};
use std::{
    io,
    time::{Duration, Instant},
};
fn usage() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput,"用法：rs-cli status | search <关键词> [--kind file|dir] [--sort name|path|extension|size|modified] [--desc] [--offset N] [--limit 1..512]")
}
fn fault(f: Fault) -> io::Error {
    io::Error::other(format!("协议错误 {}：{}", f.code.0, f.message))
}
pub fn run(args: &[String]) -> io::Result<()> {
    let mut args = args.iter().map(String::as_str);
    let cmd = args.next().ok_or_else(usage)?;
    let text = match cmd {
        "status" => "",
        "search" => args.next().ok_or_else(usage)?,
        _ => return Err(usage()),
    };
    let mut field = SortField::IndexOrder;
    let mut direction = Direction::Asc;
    let mut kind = None;
    let mut limit = 30u16;
    let mut offset = 0u64;
    let mut name = PIPE_NAME;
    let mut pid = None;
    while let Some(a) = args.next() {
        match a {
            "--limit" => {
                limit = args
                    .next()
                    .ok_or_else(usage)?
                    .parse()
                    .map_err(|_| usage())?
            }
            "--offset" => {
                offset = args
                    .next()
                    .ok_or_else(usage)?
                    .parse()
                    .map_err(|_| usage())?
            }
            "--desc" => direction = Direction::Desc,
            "--sort" => {
                field = match args.next() {
                    Some("name") => SortField::Name,
                    Some("path") => SortField::FullPath,
                    Some("extension") => SortField::Extension,
                    Some("size") => SortField::Size,
                    Some("modified") => SortField::Modified,
                    _ => return Err(usage()),
                }
            }
            "--kind" => {
                kind = Some(match args.next() {
                    Some("file") => EntryKind::File,
                    Some("dir") => EntryKind::Directory,
                    _ => return Err(usage()),
                })
            }
            "--pipe" => name = args.next().ok_or_else(usage)?,
            "--server-pid" => {
                pid = Some(
                    args.next()
                        .ok_or_else(usage)?
                        .parse()
                        .map_err(|_| usage())?,
                )
            }
            _ => return Err(usage()),
        }
    }
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(usage());
    }
    let client = match pid {
        Some(p) => PipeClient::for_local_process(name, p),
        None if name == PIPE_NAME => PipeClient::connect(),
        _ => return Err(usage()),
    }
    .map_err(fault)?;
    if cmd == "status" {
        let s = client.status(2).map_err(fault)?;
        println!("generation={}", s.generation);
        for v in s.volumes.iter() {
            println!(
                "{} {:?} metadata_complete={} issue={:?}",
                String::from_utf16_lossy(&v.mount),
                v.phase,
                v.metadata_complete,
                v.issue
            )
        }
        return Ok(());
    }
    let mut ops = Vec::new();
    if !text.is_empty() {
        ops.push(Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: text.into(),
        })
    }
    if let Some(kind) = kind {
        ops.push(Op::Where(Filter::Kind(kind)));
        if !text.is_empty() {
            ops.push(Op::And)
        }
    }
    let q = Search {
        volumes: VolumeIds::default(),
        program: ops.try_into().unwrap(),
        case_sensitive: false,
        sort: Sort { field, direction },
        duplicates: Duplicates::Off,
    };
    let until = Instant::now() + Duration::from_secs(90);
    let ready = loop {
        match client.search(3, q.clone()) {
            Err(e) if e.code == ErrorCode::INDEX_NOT_READY && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(350))
            }
            other => break other.map_err(fault)?,
        }
    };
    println!(
        "total={} generation={} incomplete={}",
        ready.total,
        ready.generation,
        ready.incomplete_volumes.len()
    );
    let page = client.fetch_page(
        4,
        FetchPage {
            snapshot: ready.snapshot,
            offset,
            limit,
        },
    );
    let released = client.release(5, ready.snapshot);
    for row in page.map_err(fault)?.rows.iter() {
        println!(
            "{:?}\t{}\t{}",
            row.kind,
            row.size_bytes.map_or_else(|| "?".into(), |s| s.to_string()),
            String::from_utf16_lossy(&row.full_path)
        );
    }
    released.map_err(fault)
}

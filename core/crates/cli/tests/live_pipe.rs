#![cfg(windows)]
use rs_sdk::{protocol::*, PipeClient};
use std::{
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

fn spawn_server(name: &str, root: &Path) -> (oneshot::Sender<()>, thread::JoinHandle<()>) {
    let (tx, rx) = oneshot::channel();
    let (name, root) = (name.to_owned(), root.to_owned());
    let handle = thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(rs_service::serve_test_directory(&name, &root, async {
            let _ = rx.await;
        }))
        .unwrap();
    });
    (tx, handle)
}
fn connect(name: &str) -> PipeClient {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match PipeClient::for_local_process(name, std::process::id()) {
            Ok(c) => return c,
            Err(e) if Instant::now() >= until => panic!("{e:?}"),
            _ => thread::sleep(Duration::from_millis(20)),
        }
    }
}
fn query() -> Search {
    Search {
        volumes: VolumeIds::default(),
        program: Program::default(),
        case_sensitive: false,
        sort: Sort {
            field: SortField::Size,
            direction: Direction::Desc,
        },
        duplicates: Duplicates::Off,
    }
}
#[test]
fn cancel_reaches_an_outstanding_search_on_the_same_pipe() {
    let name = format!(r"\\.\pipe\RsIndex.test.cancel.{}", std::process::id());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("protocol");
    let (stop, done) = oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let address = name.clone();
    let worker = thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        // 控制测试工作线程的启动次序，管道的读写与取消始终可以正常调度。
        rt.spawn_blocking(move || {
            let _ = gate.recv();
        });
        rt.block_on(rs_service::serve_test_directory(&address, &root, async {
            let _ = done.await;
        }))
        .unwrap();
    });
    let client = connect(&name);
    let pending = client.start_search(38, query()).unwrap();
    client.cancel(39, 38).unwrap();
    release.send(()).unwrap();
    assert_eq!(pending.wait().unwrap_err().code, ErrorCode::CANCELLED);
    stop.send(()).unwrap();
    worker.join().unwrap();
}
#[test]
fn real_cli_and_sdk_share_the_windows_pipe_and_reconnect() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("protocol");
    let name = format!(r"\\.\pipe\RsIndex.test.{}", std::process::id());
    let (stop, worker) = spawn_server(&name, &root);
    let client = connect(&name);
    assert_eq!(client.status(2).unwrap().volumes[0].phase, Phase::Ready);
    let ready = client.search(3, query()).unwrap();
    assert!(ready.total >= 4);
    let req = FetchPage {
        snapshot: ready.snapshot,
        offset: 0,
        limit: 100,
    };
    let rows = client.fetch_page(4, req.clone()).unwrap().rows;
    let src = rows
        .iter()
        .find(|r| {
            r.kind == EntryKind::Directory
                && String::from_utf16_lossy(&r.full_path).ends_with(r"\src")
        })
        .unwrap();
    let expected: u64 = std::fs::read_dir(root.join("src"))
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    assert_eq!(src.size_bytes, Some(expected));
    let other = connect(&name);
    assert_eq!(
        other.fetch_page(2, req.clone()).unwrap_err().code,
        ErrorCode::SNAPSHOT_EXPIRED
    );
    let cli = Command::new(env!("CARGO_BIN_EXE_rs-cli"))
        .args([
            "search",
            "wire",
            "--pipe",
            &name,
            "--server-pid",
            &std::process::id().to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let stdout = String::from_utf8(cli.stdout).unwrap();
    assert!(stdout.contains("wire.rs"), "{stdout}");
    println!("{stdout}");
    client.cancel(5, 999).unwrap();
    client.release(6, ready.snapshot).unwrap();
    assert_eq!(
        client.fetch_page(7, req.clone()).unwrap_err().code,
        ErrorCode::SNAPSHOT_EXPIRED
    );
    stop.send(()).unwrap();
    worker.join().unwrap();
    assert!(client.status(8).is_err());
    let (stop, worker) = spawn_server(&name, &root);
    let _other = connect(&name);
    assert_eq!(client.status(9).unwrap().volumes[0].phase, Phase::Ready);
    assert_eq!(
        client.fetch_page(10, req).unwrap_err().code,
        ErrorCode::SNAPSHOT_EXPIRED
    );
    stop.send(()).unwrap();
    worker.join().unwrap();
}

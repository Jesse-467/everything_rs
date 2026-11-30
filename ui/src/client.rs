//! 对齐 rs-protocol 契约的搜索客户端抽象与后台异步分页调度器。
//!
//! 关键并发与分页保障：
//! - 全局单调原子请求号（next_req_id）：避免 Cancel 与在途 Search/FetchPage 请求号碰撞；
//! - 独立非阻塞取消线程（rs-search-cancel）：UI 主线程打字取消旧请求零阻塞；
//! - 短页按 next_offset 自动续拉（fetch_full_page）：当长路径受 1 MiB 帧上限截断时补齐整页，杜绝漏行。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

use rs_protocol::{
    ErrorCode, Fault, FetchPage, FileEntry, Page, RequestId, Search, SearchReady, SnapshotId,
    Status, Welcome, VERSION,
};

/// 单页拉取行数（遵循 rs_protocol::MAX_PAGE <= 512 约束，256 兼顾吞吐与延迟）。
pub const PAGE_SIZE: u16 = 256;
/// 前端内存中保留的最大页缓存数量（64 * 256 = 16,384 行，约几 MB 内存）。
const MAX_CACHED_PAGES: usize = 64;

/// 面向命名管道联调解耦的核心客户端 Trait。
/// 所有方法均严格对齐 rs-protocol::Request / Response 契约。
pub trait SearchClient: Send + Sync + 'static {
    fn backend_label(&self) -> &'static str;

    fn hello(&self, request_id: RequestId) -> Result<Welcome, Fault>;

    fn search(&self, request_id: RequestId, query: Search) -> Result<SearchReady, Fault>;

    fn fetch_page(&self, request_id: RequestId, req: FetchPage) -> Result<Page, Fault>;

    fn release(&self, request_id: RequestId, snapshot: SnapshotId) -> Result<(), Fault>;

    fn cancel(&self, request_id: RequestId, target: RequestId) -> Result<(), Fault>;

    fn status(&self, request_id: RequestId) -> Result<Status, Fault>;
}

/// UI 发往后台工作线程的指令。
enum WorkerCmd {
    Search {
        seq: u64,
        query: Search,
        prev_snapshot: Option<SnapshotId>,
    },
    FetchPage {
        seq: u64,
        snapshot: SnapshotId,
        page_index: u64,
    },
    Release {
        snapshot: SnapshotId,
    },
    Status,
}

/// 后台工作线程回传给 UI 的事件。
pub enum WorkerEvent {
    SearchReady {
        seq: u64,
        ready: SearchReady,
        first_page_rows: Vec<FileEntry>,
        elapsed_ms: u64,
    },
    PageLoaded {
        seq: u64,
        page_index: u64,
        rows: Vec<FileEntry>,
    },
    SnapshotExpired {
        seq: u64,
    },
    Error {
        seq: u64,
        fault: Fault,
    },
    Status(Status),
}

fn alloc_req_id(counter: &AtomicU64) -> RequestId {
    loop {
        let id = counter.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// 按 `next_offset` 持续拉取，确保即使长路径触发 1 MiB 帧上限也能凑齐本页（最多 `target_count` 行），避免漏行。
fn fetch_full_page(
    client: &dyn SearchClient,
    req_counter: &AtomicU64,
    latest_seq: &AtomicU64,
    seq: u64,
    snapshot: SnapshotId,
    start_offset: u64,
    target_count: usize,
) -> Result<Vec<FileEntry>, Fault> {
    let mut rows = Vec::with_capacity(target_count);
    let mut offset = start_offset;

    while rows.len() < target_count {
        if seq < latest_seq.load(Ordering::Acquire) {
            return Err(Fault::new(ErrorCode::CANCELLED, "page fetch superseded"));
        }
        let remaining = (target_count - rows.len()).min(PAGE_SIZE as usize) as u16;
        let page = client.fetch_page(
            alloc_req_id(req_counter),
            FetchPage {
                snapshot,
                offset,
                limit: remaining.max(1),
            },
        )?;
        let fetched = page.rows.len();
        rows.extend_from_slice(&page.rows);

        match page.next_offset {
            Some(next) if next > offset && fetched > 0 => offset = next,
            _ => break,
        }
    }
    Ok(rows)
}

/// 异步搜索调度器：管理请求序列号、非阻塞旧请求取消、快照分页缓存。
pub struct SearchController {
    cmd_tx: mpsc::Sender<WorkerCmd>,
    cancel_tx: mpsc::Sender<RequestId>,
    event_rx: mpsc::Receiver<WorkerEvent>,
    latest_seq: Arc<AtomicU64>,
    in_flight_req_id: Arc<AtomicU64>,
    client: Arc<dyn SearchClient>,

    pub active_seq: u64,
    pub snapshot: Option<SnapshotId>,
    pub total: u64,
    pub generation: u64,
    pub last_elapsed_ms: u64,
    pub is_searching: bool,
    pub last_error: Option<String>,
    pub last_error_code: Option<ErrorCode>,
    pub last_status: Option<Status>,

    /// 缓存：page_index -> Vec<FileEntry>
    pages: HashMap<u64, Vec<FileEntry>>,
    lru: VecDeque<u64>,
    pending_pages: HashSet<u64>,
}

impl SearchController {
    pub fn new(client: Arc<dyn SearchClient>, ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (cancel_tx, cancel_rx) = mpsc::channel::<RequestId>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let latest_seq = Arc::new(AtomicU64::new(0));
        let in_flight_req_id = Arc::new(AtomicU64::new(0));
        // 所有请求共享同一个原子递增 ID 计数器（起始值 2，避开 SDK 内部握手用的 1）
        let req_id_counter = Arc::new(AtomicU64::new(2));

        // 独立后台取消线程：确保 UI 线程永远不因发送 Cancel 管道帧而卡顿
        {
            let cancel_client = Arc::clone(&client);
            let cancel_counter = Arc::clone(&req_id_counter);
            thread::Builder::new()
                .name("rs-search-cancel".into())
                .spawn(move || {
                    while let Ok(target_id) = cancel_rx.recv() {
                        let _ = cancel_client.cancel(alloc_req_id(&cancel_counter), target_id);
                    }
                })
                .expect("failed to spawn rs-search-cancel thread");
        }

        let worker_client = Arc::clone(&client);
        let worker_latest_seq = Arc::clone(&latest_seq);
        let worker_in_flight = Arc::clone(&in_flight_req_id);
        let worker_counter = Arc::clone(&req_id_counter);

        thread::Builder::new()
            .name("rs-search-worker".into())
            .spawn(move || {
                // 启动时静默尝试一次握手与状态查询（服务未开时不阻塞）
                let _ = worker_client.hello(alloc_req_id(&worker_counter));
                if let Ok(st) = worker_client.status(alloc_req_id(&worker_counter)) {
                    let _ = event_tx.send(WorkerEvent::Status(st));
                    ctx.request_repaint();
                }

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        WorkerCmd::Search {
                            seq,
                            query,
                            prev_snapshot,
                        } => {
                            if seq < worker_latest_seq.load(Ordering::Acquire) {
                                continue;
                            }
                            if let Some(old) = prev_snapshot {
                                let _ = worker_client.release(alloc_req_id(&worker_counter), old);
                            }

                            let req_id = alloc_req_id(&worker_counter);
                            worker_in_flight.store(req_id, Ordering::Release);
                            let started = std::time::Instant::now();
                            let res = worker_client.search(req_id, query);
                            worker_in_flight.store(0, Ordering::Release);

                            if seq < worker_latest_seq.load(Ordering::Acquire) {
                                if let Ok(ready) = res {
                                    let _ = worker_client
                                        .release(alloc_req_id(&worker_counter), ready.snapshot);
                                }
                                continue;
                            }

                            match res {
                                Ok(ready) => {
                                    // 顺手按 next_offset 完整预取第 0 页，保证首屏零额外往返且不漏行
                                    let first_page_rows = if ready.total > 0 {
                                        let want = ready.total.min(PAGE_SIZE as u64) as usize;
                                        fetch_full_page(
                                            worker_client.as_ref(),
                                            &worker_counter,
                                            &worker_latest_seq,
                                            seq,
                                            ready.snapshot,
                                            0,
                                            want,
                                        )
                                        .unwrap_or_default()
                                    } else {
                                        Vec::new()
                                    };
                                    let elapsed_ms = started.elapsed().as_millis() as u64;
                                    let _ = event_tx.send(WorkerEvent::SearchReady {
                                        seq,
                                        ready,
                                        first_page_rows,
                                        elapsed_ms,
                                    });
                                }
                                Err(fault) if fault.code == ErrorCode::CANCELLED => {}
                                Err(fault) => {
                                    let _ = event_tx.send(WorkerEvent::Error { seq, fault });
                                }
                            }
                            ctx.request_repaint();
                        }
                        WorkerCmd::FetchPage {
                            seq,
                            snapshot,
                            page_index,
                        } => {
                            if seq < worker_latest_seq.load(Ordering::Acquire) {
                                continue;
                            }
                            let offset = page_index.saturating_mul(PAGE_SIZE as u64);
                            let res = fetch_full_page(
                                worker_client.as_ref(),
                                &worker_counter,
                                &worker_latest_seq,
                                seq,
                                snapshot,
                                offset,
                                PAGE_SIZE as usize,
                            );
                            if seq < worker_latest_seq.load(Ordering::Acquire) {
                                continue;
                            }
                            match res {
                                Ok(rows) => {
                                    let _ = event_tx.send(WorkerEvent::PageLoaded {
                                        seq,
                                        page_index,
                                        rows,
                                    });
                                }
                                Err(fault) if fault.code == ErrorCode::SNAPSHOT_EXPIRED => {
                                    let _ = event_tx.send(WorkerEvent::SnapshotExpired { seq });
                                }
                                Err(fault) if fault.code == ErrorCode::CANCELLED => {}
                                Err(fault) => {
                                    let _ = event_tx.send(WorkerEvent::Error { seq, fault });
                                }
                            }
                            ctx.request_repaint();
                        }
                        WorkerCmd::Release { snapshot } => {
                            let _ = worker_client.release(alloc_req_id(&worker_counter), snapshot);
                        }
                        WorkerCmd::Status => {
                            if let Ok(st) = worker_client.status(alloc_req_id(&worker_counter)) {
                                let _ = event_tx.send(WorkerEvent::Status(st));
                                ctx.request_repaint();
                            }
                        }
                    }
                }
            })
            .expect("failed to spawn rs-search-worker thread");

        Self {
            cmd_tx,
            cancel_tx,
            event_rx,
            latest_seq,
            in_flight_req_id,
            client,
            active_seq: 0,
            snapshot: None,
            total: 0,
            generation: 0,
            last_elapsed_ms: 0,
            is_searching: false,
            last_error: None,
            last_error_code: None,
            last_status: None,
            pages: HashMap::new(),
            lru: VecDeque::new(),
            pending_pages: HashSet::new(),
        }
    }

    pub fn client_arc(&self) -> Arc<dyn SearchClient> {
        Arc::clone(&self.client)
    }

    pub fn backend_label(&self) -> &'static str {
        self.client.backend_label()
    }

    /// 发起新搜索，在后台非阻塞取消当前在途旧请求。
    pub fn submit_search(&mut self, query: Search) {
        if let Err(fault) = query.validate() {
            self.last_error = Some(format!(
                "查询无效 (code={}): {}",
                fault.code.0, fault.message
            ));
            return;
        }

        let new_seq = self.latest_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.active_seq = new_seq;
        self.is_searching = true;
        self.last_error = None;
        self.last_error_code = None;

        // 仅向独立取消线程投递目标请求号，绝不在 UI 主线程同步做管道 I/O
        let prev_in_flight = self.in_flight_req_id.load(Ordering::Acquire);
        if prev_in_flight != 0 {
            let _ = self.cancel_tx.send(prev_in_flight);
        }

        let prev_snapshot = self.snapshot.take();
        self.pending_pages.clear();

        let _ = self.cmd_tx.send(WorkerCmd::Search {
            seq: new_seq,
            query,
            prev_snapshot,
        });
    }

    /// 请求加载指定页（带去重，避免重复拉取）。
    pub fn ensure_page(&mut self, page_index: u64) {
        if self.pages.contains_key(&page_index) || self.pending_pages.contains(&page_index) {
            return;
        }
        let Some(snapshot) = self.snapshot else {
            return;
        };
        if page_index.saturating_mul(PAGE_SIZE as u64) >= self.total {
            return;
        }
        self.pending_pages.insert(page_index);
        let _ = self.cmd_tx.send(WorkerCmd::FetchPage {
            seq: self.active_seq,
            snapshot,
            page_index,
        });
    }

    /// 获取全局行号对应的缓存条目；若缺失则返回 None（需先调用 ensure_page）。
    pub fn get_row(&self, global_row: u64) -> Option<&FileEntry> {
        let page_index = global_row / (PAGE_SIZE as u64);
        let row_in_page = (global_row % (PAGE_SIZE as u64)) as usize;
        self.pages.get(&page_index).and_then(|rows| rows.get(row_in_page))
    }

    /// 排空后台事件队列；返回 true 表示快照已过期需要重新发起查询。
    pub fn poll_events(&mut self) -> bool {
        let mut need_resubmit = false;
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                WorkerEvent::SearchReady {
                    seq,
                    ready,
                    first_page_rows,
                    elapsed_ms,
                } => {
                    if seq != self.active_seq {
                        continue;
                    }
                    self.is_searching = false;
                    self.snapshot = Some(ready.snapshot);
                    self.total = ready.total;
                    self.generation = ready.generation;
                    self.last_elapsed_ms = elapsed_ms;
                    self.last_error = None;
                    self.last_error_code = None;
                    self.pages.clear();
                    self.lru.clear();
                    self.pending_pages.clear();

                    if !first_page_rows.is_empty() {
                        self.insert_page(0, first_page_rows);
                    }
                }
                WorkerEvent::PageLoaded {
                    seq,
                    page_index,
                    rows,
                } => {
                    if seq != self.active_seq {
                        continue;
                    }
                    self.pending_pages.remove(&page_index);
                    self.insert_page(page_index, rows);
                }
                WorkerEvent::SnapshotExpired { seq } => {
                    if seq == self.active_seq {
                        self.snapshot = None;
                        self.pending_pages.clear();
                        need_resubmit = true;
                    }
                }
                WorkerEvent::Error { seq, fault } => {
                    if seq == self.active_seq {
                        self.is_searching = false;
                        self.last_error_code = Some(fault.code);
                        self.last_error = Some(match fault.code {
                            ErrorCode::VOLUME_UNAVAILABLE => {
                                "搜索服务未连接（请先在管理员终端启动 rs-service）".to_owned()
                            }
                            ErrorCode::INDEX_NOT_READY => {
                                "索引正在初始化，请稍候按回车重试...".to_owned()
                            }
                            _ => format!("后端错误 (code={}): {}", fault.code.0, fault.message),
                        });
                    }
                }
                WorkerEvent::Status(st) => {
                    self.last_status = Some(st);
                }
            }
        }
        need_resubmit
    }

    #[allow(dead_code)]
    pub fn refresh_status(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::Status);
    }

    pub fn release_active_snapshot(&mut self) {
        if let Some(snapshot) = self.snapshot.take() {
            let _ = self.cmd_tx.send(WorkerCmd::Release { snapshot });
        }
    }

    fn insert_page(&mut self, page_index: u64, rows: Vec<FileEntry>) {
        if !self.pages.contains_key(&page_index) {
            if self.lru.len() >= MAX_CACHED_PAGES {
                if let Some(evicted) = self.lru.pop_front() {
                    self.pages.remove(&evicted);
                }
            }
            self.lru.push_back(page_index);
        }
        self.pages.insert(page_index, rows);
    }

    pub fn protocol_version() -> u16 {
        VERSION
    }
}
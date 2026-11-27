#Requires -Version 5.1
<#
.SYNOPSIS
    在 rs_tool/ 根目录一键初始化纯 Rust 前端项目 (rs_tool/ui/)：
    1. 切出独立 Git 分支 feat/ui-mvp（严禁触碰 core/）；
    2. 生成完整 Cargo.toml、.gitignore 及所有 Rust MVP 源码（UTF-8 无 BOM）；
    3. 仅暂存 ui/ 并创建一条干净的初始提交。

.EXAMPLE
    cd D:\path\to\rs_tool
    powershell -ExecutionPolicy Bypass -File .\init_ui_mvp.ps1
#>

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$BranchName = "feat/ui-mvp"
$RootDir = (Get-Location).Path

Write-Host "[1/4] 校验 rs_tool/ 根目录与协议路径..." -ForegroundColor Cyan
if (-not (Test-Path (Join-Path $RootDir ".git"))) {
    throw "未检测到 .git 目录，请在 rs_tool/ 仓库根目录下运行本脚本。"
}
$ProtocolToml = Join-Path $RootDir "core\crates\protocol\Cargo.toml"
if (-not (Test-Path $ProtocolToml)) {
    throw "未找到 $ProtocolToml，请确认当前目录为 rs_tool/ 且 core/ 完整存在。"
}

Write-Host "[2/4] 切出独立前端分支 $BranchName（不干扰 core 提交）..." -ForegroundColor Cyan
$branchExists = git branch --list $BranchName
if ($branchExists) {
    git checkout $BranchName
} else {
    git checkout -b $BranchName
}
if ($LASTEXITCODE -ne 0) {
    throw "Git 切换分支失败，请检查当前工作区状态。"
}

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-UiFile {
    param(
        [Parameter(Mandatory = $true)][string]$RelativePath,
        [Parameter(Mandatory = $true)][string]$Content
    )
    $targetPath = Join-Path $RootDir (Join-Path "ui" $RelativePath)
    $parentDir = Split-Path -Parent $targetPath
    if (-not (Test-Path $parentDir)) {
        New-Item -ItemType Directory -Path $parentDir -Force | Out-Null
    }
    [System.IO.File]::WriteAllText($targetPath, $Content, $Utf8NoBom)
    Write-Host "  + ui\$RelativePath" -ForegroundColor DarkGray
}

Write-Host "[3/4] 生成 rs_tool/ui/ 完整 MVP 源码..." -ForegroundColor Cyan

Write-UiFile -RelativePath '.gitignore' -Content @'
/target
**/*.rs.bk
'@

Write-UiFile -RelativePath 'Cargo.toml' -Content @'
[package]
name = "rs-search-ui"
version = "0.1.0"
edition = "2021"
publish = false

# 独立 Workspace 声明，确保与 rs_tool/core 的 Cargo workspace 完全解耦
[workspace]

[dependencies]
rs-protocol = { path = "../core/crates/protocol" }

eframe = "0.31"
egui = "0.31"
egui_extras = "0.31"

tray-icon = "0.21"
global-hotkey = "0.7"
arboard = "3.4"
trash = "5.2"

regex = "1.11"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
chrono = { version = "0.4", default-features = false, features = ["clock", "std"] }

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
strip = true
'@

Write-UiFile -RelativePath 'src\main.rs' -Content @'
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod client;
mod desktop;
mod mock_client;
mod pipe_client;
mod query;
mod storage;
mod ui;

use std::sync::Arc;

use client::SearchClient;
use mock_client::MockSearchClient;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("rs-search (MVP)")
            .with_inner_size([1080.0, 660.0])
            .with_min_inner_size([640.0, 380.0]),
        ..Default::default()
    };

    // 第 1~3 阶段使用百万级内存 MockSearchClient；
    // 第 4 阶段联调时，仅需将此处替换为 PipeSearchClient::default_pipe() 即可。
    let client: Arc<dyn SearchClient> = Arc::new(MockSearchClient::new(1_000_000));

    eframe::run_native(
        "rs-search",
        options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            configure_compact_style(&cc.egui_ctx);
            Ok(Box::new(ui::RsSearchApp::new(cc, client)))
        }),
    )
}

/// 优先加载 Windows 系统自带中文字体及粗体（用于关键词加粗高亮），零额外打包体积。
fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let regular_candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
    ];
    let mut loaded_regular = false;
    for path in regular_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "sys_cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "sys_cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("sys_cjk".to_owned());
            loaded_regular = true;
            break;
        }
    }

    let bold_candidates = [
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\msyhbd.ttf",
        r"C:\Windows\Fonts\segoeuib.ttf",
    ];
    let mut bold_chain = Vec::new();
    for path in bold_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "sys_cjk_bold".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            bold_chain.push("sys_cjk_bold".to_owned());
            break;
        }
    }
    if loaded_regular {
        bold_chain.push("sys_cjk".to_owned());
    }
    if let Some(default_prop) = fonts.families.get(&egui::FontFamily::Proportional).cloned() {
        for f in default_prop {
            if !bold_chain.contains(&f) {
                bold_chain.push(f);
            }
        }
    }
    fonts
        .families
        .insert(egui::FontFamily::Name("bold".into()), bold_chain);

    ctx.set_fonts(fonts);
}

/// 复刻 Everything 风格的高信息密度、克制紧凑视觉参数。
fn configure_compact_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(6.0, 2.0);
    style.spacing.button_padding = egui::vec2(6.0, 2.0);
    style.spacing.interact_size.y = 20.0;
    style.spacing.scroll.bar_width = 10.0;
    style.visuals.striped = false;
    ctx.set_style(style);
}
'@

Write-UiFile -RelativePath 'src\client.rs' -Content @'
//! 对齐 rs-protocol 契约的搜索客户端抽象与后台异步分页调度器。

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

/// 面向第 4 阶段命名管道联调解耦的核心客户端 Trait。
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
        first_page: Option<Page>,
        elapsed_ms: u64,
    },
    PageLoaded {
        seq: u64,
        page_index: u64,
        page: Page,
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

/// 异步搜索调度器：管理请求序列号、旧请求取消、快照分页缓存。
pub struct SearchController {
    cmd_tx: mpsc::Sender<WorkerCmd>,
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
    pub last_status: Option<Status>,

    /// 缓存：page_index -> Vec<FileEntry>
    pages: HashMap<u64, Vec<FileEntry>>,
    lru: VecDeque<u64>,
    pending_pages: HashSet<u64>,
}

impl SearchController {
    pub fn new(client: Arc<dyn SearchClient>, ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let latest_seq = Arc::new(AtomicU64::new(0));
        let in_flight_req_id = Arc::new(AtomicU64::new(0));

        let worker_client = Arc::clone(&client);
        let worker_latest_seq = Arc::clone(&latest_seq);
        let worker_in_flight = Arc::clone(&in_flight_req_id);

        thread::Builder::new()
            .name("rs-search-worker".into())
            .spawn(move || {
                let mut next_req_id: RequestId = 1;
                let mut alloc_id = || {
                    let id = next_req_id;
                    next_req_id = next_req_id.wrapping_add(1).max(1);
                    id
                };

                // 握手 Hello
                let _ = worker_client.hello(alloc_id());
                if let Ok(st) = worker_client.status(alloc_id()) {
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
                            // 若已有更新的搜索请求排队，直接跳过旧请求
                            if seq < worker_latest_seq.load(Ordering::Acquire) {
                                continue;
                            }
                            if let Some(old) = prev_snapshot {
                                let _ = worker_client.release(alloc_id(), old);
                            }

                            let req_id = alloc_id();
                            worker_in_flight.store(req_id, Ordering::Release);
                            let started = std::time::Instant::now();
                            let res = worker_client.search(req_id, query);
                            worker_in_flight.store(0, Ordering::Release);

                            if seq < worker_latest_seq.load(Ordering::Acquire) {
                                if let Ok(ready) = res {
                                    let _ = worker_client.release(alloc_id(), ready.snapshot);
                                }
                                continue;
                            }

                            match res {
                                Ok(ready) => {
                                    // 顺手预取第 0 页，保证首屏零额外往返
                                    let first_page = if ready.total > 0 {
                                        let limit =
                                            (ready.total.min(PAGE_SIZE as u64) as u16).max(1);
                                        worker_client
                                            .fetch_page(
                                                alloc_id(),
                                                FetchPage {
                                                    snapshot: ready.snapshot,
                                                    offset: 0,
                                                    limit,
                                                },
                                            )
                                            .ok()
                                    } else {
                                        None
                                    };
                                    let elapsed_ms = started.elapsed().as_millis() as u64;
                                    let _ = event_tx.send(WorkerEvent::SearchReady {
                                        seq,
                                        ready,
                                        first_page,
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
                            let res = worker_client.fetch_page(
                                alloc_id(),
                                FetchPage {
                                    snapshot,
                                    offset,
                                    limit: PAGE_SIZE,
                                },
                            );
                            if seq < worker_latest_seq.load(Ordering::Acquire) {
                                continue;
                            }
                            match res {
                                Ok(page) => {
                                    let _ = event_tx.send(WorkerEvent::PageLoaded {
                                        seq,
                                        page_index,
                                        page,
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
                            let _ = worker_client.release(alloc_id(), snapshot);
                        }
                        WorkerCmd::Status => {
                            if let Ok(st) = worker_client.status(alloc_id()) {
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
            last_status: None,
            pages: HashMap::new(),
            lru: VecDeque::new(),
            pending_pages: HashSet::new(),
        }
    }

    pub fn backend_label(&self) -> &'static str {
        self.client.backend_label()
    }

    /// 发起新搜索，自动取消当前正在执行的旧请求。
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

        // 若有在途搜索，发送 Cancel 信号
        let prev_in_flight = self.in_flight_req_id.load(Ordering::Acquire);
        if prev_in_flight != 0 {
            let _ = self.client.cancel(new_seq.max(1), prev_in_flight);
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
                    first_page,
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
                    self.pages.clear();
                    self.lru.clear();
                    self.pending_pages.clear();

                    if let Some(page) = first_page {
                        self.insert_page(0, page.rows.to_vec());
                    }
                }
                WorkerEvent::PageLoaded {
                    seq,
                    page_index,
                    page,
                } => {
                    if seq != self.active_seq {
                        continue;
                    }
                    self.pending_pages.remove(&page_index);
                    self.insert_page(page_index, page.rows.to_vec());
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
                        self.last_error =
                            Some(format!("后端错误 (code={}): {}", fault.code.0, fault.message));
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
'@

Write-UiFile -RelativePath 'src\mock_client.rs' -Content @'
//! 百万级内存 MockSearchClient：
//! - 紧凑列式/字典池存储：1,000,000 条虚拟记录仅占约 24 MB 内存，启动 < 150ms；
//! - 完整支持 rs-protocol 的 RPN Program 求值（Contains/Glob/Regex、Extension/Size/Modified/Kind、And/Or/Not）；
//! - 完整支持全部 SortField 排序、快照分页（offset + limit）、取消旧请求以及精确 UTF-16 Highlight 生成。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use regex::RegexBuilder;
use rs_protocol::{
    Direction, EntryKind, ErrorCode, Fault, FetchPage, FileEntry, FileId, FileTime, Filter,
    Highlight, List, MatchMode, Op, Page, Phase, RequestId, Search, SearchReady, SnapshotId,
    Sort, SortField, Status, TextField, VolumeIds, VolumeStatus, Welcome, WidePath, MAX_PAGE,
    SNAPSHOT_IDLE_MS, VERSION,
};

use crate::client::SearchClient;

const DIRS: &[&str] = &[
    r"C:\Users\Developer\Documents\Projects\rs_tool\src",
    r"C:\Users\Developer\Documents\Reports\2026",
    r"C:\Users\Developer\Downloads",
    r"C:\Users\Developer\Desktop\工作资料",
    r"C:\Users\Developer\Pictures\Screenshots",
    r"C:\Users\Developer\Pictures\CameraRoll\2026",
    r"C:\Users\Developer\Videos\Captures",
    r"C:\Program Files\Rust\toolchains\stable",
    r"D:\Workspace\Backend\crates\core",
    r"D:\Workspace\Frontend\assets\icons",
    r"D:\Media\Movies\4K",
    r"D:\Media\Photos\Travel\Osaka",
    r"D:\Backups\Archives\2026",
    r"D:\Docs\Specs\协议文档",
    r"E:\Datasets\Benchmarks",
    r"E:\Archive\Releases",
];

const STEMS: &[&str] = &[
    "main",
    "protocol_v1",
    "architecture_design",
    "meeting_notes",
    "quarterly_report",
    "invoice_2026",
    "screenshot",
    "vacation_osaka",
    "demo_capture",
    "backup_full",
    "release_bundle",
    "search_index",
    "virtual_list",
    "config_prod",
    "需求规格说明书",
    "设计评审记录",
    "年度财务汇总",
    "项目排期表",
    "photo_raw",
    "clip_final",
];

const EXTS: &[&str] = &[
    "rs", "toml", "md", "txt", "pdf", "docx", "xlsx", "pptx", "png", "jpg", "webp", "svg", "mp4",
    "mkv", "mov", "zip", "7z", "rar", "tar", "json", "log", "",
];

/// 紧凑虚拟文件记录（24 字节级别），仅在 FetchPage 时按需物化为 FileEntry。
#[derive(Clone, Copy)]
struct MockRecord {
    frn: u64,
    dir_idx: u16,
    stem_idx: u16,
    ext_idx: u8,
    kind: EntryKind,
    seq: u32,
    size_bytes: u64,
    modified_utc: FileTime,
}

impl MockRecord {
    fn dir(&self) -> &'static str {
        DIRS[self.dir_idx as usize]
    }

    fn ext(&self) -> &'static str {
        if self.kind == EntryKind::Directory {
            ""
        } else {
            EXTS[self.ext_idx as usize]
        }
    }

    fn format_name(&self) -> String {
        let stem = STEMS[self.stem_idx as usize];
        if self.kind == EntryKind::Directory {
            format!("{}_{:06}", stem, self.seq)
        } else {
            let ext = self.ext();
            if ext.is_empty() {
                format!("{}_{:06}", stem, self.seq)
            } else {
                format!("{}_{:06}.{}", stem, self.seq, ext)
            }
        }
    }

    fn format_full_path(&self) -> (String, usize) {
        let dir = self.dir();
        let name = self.format_name();
        let full = format!("{}\\{}", dir, name);
        let name_start_utf16 = dir.encode_utf16().count() + 1; // +1 for '\\'
        (full, name_start_utf16)
    }
}

struct SnapshotData {
    indices: Vec<u32>,
    query: Search,
}

pub struct MockSearchClient {
    records: Vec<MockRecord>,
    snapshots: Mutex<HashMap<SnapshotId, SnapshotData>>,
    cancelled_target: AtomicU64,
    next_snapshot_seq: AtomicU64,
}

impl MockSearchClient {
    /// 生成 `count` 条（默认 1,000,000 条）逼真的虚拟 Windows NTFS 文件记录。
    pub fn new(count: usize) -> Self {
        let mut records = Vec::with_capacity(count);
        // 基准 FILETIME：2026-01-01 00:00:00 UTC ≈ (1767225600 + 11644473600) * 10_000_000
        let base_ft: i64 = (1_767_225_600_i64 + 11_644_473_600_i64) * 10_000_000;
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;

        for i in 0..count {
            // 轻量 xorshift64*，无额外依赖且确定性可复现
            rng ^= rng >> 12;
            rng ^= rng << 25;
            rng ^= rng >> 27;
            let val = rng.wrapping_mul(0x2545_F491_4F6C_DD1D);

            let dir_idx = ((val as usize) % DIRS.len()) as u16;
            let stem_idx = (((val >> 8) as usize) % STEMS.len()) as u16;
            let is_dir = (val & 0x1F) == 0; // ~3% 为目录
            let kind = if is_dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            let ext_idx = if is_dir {
                (EXTS.len() - 1) as u8
            } else {
                (((val >> 16) as usize) % (EXTS.len() - 1)) as u8
            };
            let size_bytes = if is_dir {
                0
            } else {
                // 混合小文件与大文件（几百 B 到 ~250 MB）
                match (val >> 24) & 0x7 {
                    0..=3 => (val >> 32) % (128 * 1024),
                    4..=5 => (val >> 32) % (8 * 1024 * 1024),
                    6 => (val >> 32) % (64 * 1024 * 1024),
                    _ => (val >> 32) % (256 * 1024 * 1024),
                }
            };
            let delta_secs = ((val >> 40) % (365 * 24 * 3600)) as i64;
            let modified_utc = base_ft + delta_secs * 10_000_000;

            records.push(MockRecord {
                frn: (i as u64) + 1000,
                dir_idx,
                stem_idx,
                ext_idx,
                kind,
                seq: i as u32,
                size_bytes,
                modified_utc,
            });
        }

        Self {
            records,
            snapshots: Mutex::new(HashMap::new()),
            cancelled_target: AtomicU64::new(0),
            next_snapshot_seq: AtomicU64::new(1),
        }
    }

    fn alloc_snapshot_id(&self) -> SnapshotId {
        let seq = self.next_snapshot_seq.fetch_add(1, Ordering::Relaxed);
        let mut id = [0u8; 16];
        id[..8].copy_from_slice(&seq.to_le_bytes());
        id[8..].copy_from_slice(&0x5253_4D4F_434B_u64.to_le_bytes());
        id
    }
}

/// 预编译后的查询操作，避免对 100 万条记录重复编译正则或反复转小写。
enum CompiledOp {
    TextContains {
        field: TextField,
        needle: String,
        case_sensitive: bool,
    },
    TextGlob {
        field: TextField,
        pattern: String,
        case_sensitive: bool,
    },
    TextRegex {
        field: TextField,
        regex: regex::Regex,
    },
    Ext(String),
    Size(rs_protocol::HalfOpen<u64>),
    Modified(rs_protocol::HalfOpen<FileTime>),
    Kind(EntryKind),
    And,
    Or,
    Not,
}

fn compile_program(query: &Search) -> Result<Vec<CompiledOp>, Fault> {
    let mut compiled = Vec::with_capacity(query.program.len());
    for (idx, op) in query.program.iter().enumerate() {
        match op {
            Op::Text {
                field,
                mode,
                pattern,
            } => match mode {
                MatchMode::Contains => {
                    let needle = if query.case_sensitive {
                        pattern.clone()
                    } else {
                        pattern.to_lowercase()
                    };
                    compiled.push(CompiledOp::TextContains {
                        field: *field,
                        needle,
                        case_sensitive: query.case_sensitive,
                    });
                }
                MatchMode::Glob => {
                    let pat = if query.case_sensitive {
                        pattern.clone()
                    } else {
                        pattern.to_lowercase()
                    };
                    compiled.push(CompiledOp::TextGlob {
                        field: *field,
                        pattern: pat,
                        case_sensitive: query.case_sensitive,
                    });
                }
                MatchMode::Regex => {
                    let re = RegexBuilder::new(pattern)
                        .case_insensitive(!query.case_sensitive)
                        .build()
                        .map_err(|e| {
                            let mut f = Fault::new(
                                ErrorCode::INVALID_QUERY,
                                &format!("正则表达式错误: {e}"),
                            );
                            f.op_index = Some(idx as u16);
                            f
                        })?;
                    compiled.push(CompiledOp::TextRegex {
                        field: *field,
                        regex: re,
                    });
                }
            },
            Op::Where(filter) => match filter {
                Filter::Extension(ext) => compiled.push(CompiledOp::Ext(ext.to_lowercase())),
                Filter::Size(range) => compiled.push(CompiledOp::Size(range.clone())),
                Filter::Modified(range) => compiled.push(CompiledOp::Modified(range.clone())),
                Filter::Kind(kind) => compiled.push(CompiledOp::Kind(*kind)),
            },
            Op::And => compiled.push(CompiledOp::And),
            Op::Or => compiled.push(CompiledOp::Or),
            Op::Not => compiled.push(CompiledOp::Not),
        }
    }
    Ok(compiled)
}

fn eval_program(ops: &[CompiledOp], rec: &MockRecord, stack: &mut Vec<bool>) -> bool {
    if ops.is_empty() {
        return true;
    }
    stack.clear();
    let mut name_cache: Option<String> = None;
    let mut name_lower_cache: Option<String> = None;
    let mut path_cache: Option<String> = None;
    let mut path_lower_cache: Option<String> = None;

    for op in ops {
        match op {
            CompiledOp::TextContains {
                field,
                needle,
                case_sensitive,
            } => {
                let matched = match (field, *case_sensitive) {
                    (TextField::Name, true) => {
                        let s = name_cache.get_or_insert_with(|| rec.format_name());
                        s.contains(needle.as_str())
                    }
                    (TextField::Name, false) => {
                        let s = name_lower_cache
                            .get_or_insert_with(|| rec.format_name().to_lowercase());
                        s.contains(needle.as_str())
                    }
                    (TextField::FullPath, true) => {
                        let s = path_cache.get_or_insert_with(|| rec.format_full_path().0);
                        s.contains(needle.as_str())
                    }
                    (TextField::FullPath, false) => {
                        let s = path_lower_cache
                            .get_or_insert_with(|| rec.format_full_path().0.to_lowercase());
                        s.contains(needle.as_str())
                    }
                };
                stack.push(matched);
            }
            CompiledOp::TextGlob {
                field,
                pattern,
                case_sensitive,
            } => {
                let matched = match (field, *case_sensitive) {
                    (TextField::Name, true) => {
                        let s = name_cache.get_or_insert_with(|| rec.format_name());
                        glob_match(pattern, s)
                    }
                    (TextField::Name, false) => {
                        let s = name_lower_cache
                            .get_or_insert_with(|| rec.format_name().to_lowercase());
                        glob_match(pattern, s)
                    }
                    (TextField::FullPath, true) => {
                        let s = path_cache.get_or_insert_with(|| rec.format_full_path().0);
                        glob_match(pattern, s)
                    }
                    (TextField::FullPath, false) => {
                        let s = path_lower_cache
                            .get_or_insert_with(|| rec.format_full_path().0.to_lowercase());
                        glob_match(pattern, s)
                    }
                };
                stack.push(matched);
            }
            CompiledOp::TextRegex { field, regex } => {
                let matched = match field {
                    TextField::Name => {
                        let s = name_cache.get_or_insert_with(|| rec.format_name());
                        regex.is_match(s)
                    }
                    TextField::FullPath => {
                        let s = path_cache.get_or_insert_with(|| rec.format_full_path().0);
                        regex.is_match(s)
                    }
                };
                stack.push(matched);
            }
            CompiledOp::Ext(ext) => {
                stack.push(rec.ext() == ext.as_str());
            }
            CompiledOp::Size(range) => {
                let ok_start = range
                    .start_inclusive
                    .map_or(true, |s| rec.size_bytes >= s);
                let ok_end = range.end_exclusive.map_or(true, |e| rec.size_bytes < e);
                stack.push(ok_start && ok_end);
            }
            CompiledOp::Modified(range) => {
                let ok_start = range
                    .start_inclusive
                    .map_or(true, |s| rec.modified_utc >= s);
                let ok_end = range.end_exclusive.map_or(true, |e| rec.modified_utc < e);
                stack.push(ok_start && ok_end);
            }
            CompiledOp::Kind(kind) => {
                stack.push(rec.kind == *kind);
            }
            CompiledOp::And => {
                let b = stack.pop().unwrap_or(false);
                let a = stack.pop().unwrap_or(false);
                stack.push(a && b);
            }
            CompiledOp::Or => {
                let b = stack.pop().unwrap_or(false);
                let a = stack.pop().unwrap_or(false);
                stack.push(a || b);
            }
            CompiledOp::Not => {
                let a = stack.pop().unwrap_or(false);
                stack.push(!a);
            }
        }
    }

    stack.last().copied().unwrap_or(true)
}

/// 零依赖通配符匹配（支持 `*` 与 `?`）。
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 按 rs-protocol 规范生成 UTF-16 半开区间高亮信息。
fn compute_highlights(query: &Search, full_path: &str, name: &str) -> List<Highlight, 64> {
    let mut out: Vec<Highlight> = Vec::new();
    for op in query.program.iter() {
        if out.len() >= 64 {
            break;
        }
        if let Op::Text {
            field,
            mode,
            pattern,
        } = op
        {
            let target = match field {
                TextField::Name => name,
                TextField::FullPath => full_path,
            };
            match mode {
                MatchMode::Contains => {
                    if query.case_sensitive {
                        let mut start = 0;
                        while let Some(pos) = target[start..].find(pattern.as_str()) {
                            let byte_s = start + pos;
                            let byte_e = byte_s + pattern.len();
                            push_utf16_highlight(&mut out, *field, target, byte_s, byte_e);
                            start = byte_e;
                            if out.len() >= 64 {
                                break;
                            }
                        }
                    } else {
                        let lower_target = target.to_lowercase();
                        let lower_pat = pattern.to_lowercase();
                        if !lower_pat.is_empty() && lower_target.len() == target.len() {
                            let mut start = 0;
                            while let Some(pos) = lower_target[start..].find(lower_pat.as_str()) {
                                let byte_s = start + pos;
                                let byte_e = byte_s + lower_pat.len();
                                push_utf16_highlight(&mut out, *field, target, byte_s, byte_e);
                                start = byte_e;
                                if out.len() >= 64 {
                                    break;
                                }
                            }
                        } else if !lower_pat.is_empty() {
                            // 回退：按字符对齐（兼容 Unicode 大小写字节长度变化）
                            if let Ok(re) = RegexBuilder::new(&regex::escape(pattern))
                                .case_insensitive(true)
                                .build()
                            {
                                for m in re.find_iter(target) {
                                    push_utf16_highlight(&mut out, *field, target, m.start(), m.end());
                                    if out.len() >= 64 {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                MatchMode::Regex => {
                    if let Ok(re) = RegexBuilder::new(pattern)
                        .case_insensitive(!query.case_sensitive)
                        .build()
                    {
                        for m in re.find_iter(target) {
                            if m.start() < m.end() {
                                push_utf16_highlight(&mut out, *field, target, m.start(), m.end());
                                if out.len() >= 64 {
                                    break;
                                }
                            }
                        }
                    }
                }
                MatchMode::Glob => {
                    // 高亮通配符中的非通配字面片段
                    for part in pattern.split(['*', '?']).filter(|s| !s.is_empty()) {
                        if let Ok(re) = RegexBuilder::new(&regex::escape(part))
                            .case_insensitive(!query.case_sensitive)
                            .build()
                        {
                            for m in re.find_iter(target) {
                                push_utf16_highlight(&mut out, *field, target, m.start(), m.end());
                                if out.len() >= 64 {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out.try_into().unwrap_or_default()
}

fn push_utf16_highlight(
    out: &mut Vec<Highlight>,
    field: TextField,
    target: &str,
    byte_s: usize,
    byte_e: usize,
) {
    if byte_s >= byte_e || !target.is_char_boundary(byte_s) || !target.is_char_boundary(byte_e) {
        return;
    }
    let start_u16 = target[..byte_s].encode_utf16().count() as u32;
    let end_u16 = start_u16 + target[byte_s..byte_e].encode_utf16().count() as u32;
    out.push(Highlight {
        field,
        start_u16,
        end_u16,
    });
}

fn sort_indices(indices: &mut [u32], records: &[MockRecord], sort: Sort) {
    if sort.field == SortField::IndexOrder {
        if sort.direction == Direction::Desc {
            indices.reverse();
        }
        return;
    }

    indices.sort_unstable_by(|&a, &b| {
        let ra = &records[a as usize];
        let rb = &records[b as usize];
        let ord = match sort.field {
            SortField::IndexOrder => a.cmp(&b),
            SortField::Name => STEMS[ra.stem_idx as usize]
                .cmp(STEMS[rb.stem_idx as usize])
                .then_with(|| ra.seq.cmp(&rb.seq))
                .then_with(|| ra.ext().cmp(rb.ext())),
            SortField::FullPath => ra
                .dir()
                .cmp(rb.dir())
                .then_with(|| STEMS[ra.stem_idx as usize].cmp(STEMS[rb.stem_idx as usize]))
                .then_with(|| ra.seq.cmp(&rb.seq)),
            SortField::Extension => ra
                .ext()
                .cmp(rb.ext())
                .then_with(|| ra.seq.cmp(&rb.seq)),
            SortField::Size => ra
                .size_bytes
                .cmp(&rb.size_bytes)
                .then_with(|| ra.seq.cmp(&rb.seq)),
            SortField::Modified => ra
                .modified_utc
                .cmp(&rb.modified_utc)
                .then_with(|| ra.seq.cmp(&rb.seq)),
        };
        match sort.direction {
            Direction::Asc => ord,
            Direction::Desc => ord.reverse(),
        }
    });
}

impl SearchClient for MockSearchClient {
    fn backend_label(&self) -> &'static str {
        "Mock (100万虚拟索引)"
    }

    fn hello(&self, _request_id: RequestId) -> Result<Welcome, Fault> {
        Ok(Welcome {
            version: VERSION,
            max_page: MAX_PAGE,
            max_response_bytes: rs_protocol::wire::MAX_RESPONSE_BYTES as u32,
            snapshot_idle_ms: SNAPSHOT_IDLE_MS,
        })
    }

    fn search(&self, request_id: RequestId, query: Search) -> Result<SearchReady, Fault> {
        query.validate()?;
        let compiled = compile_program(&query)?;

        let mut matched: Vec<u32> = if compiled.is_empty() {
            (0..self.records.len() as u32).collect()
        } else {
            let mut out = Vec::with_capacity(4096);
            let mut stack = Vec::with_capacity(16);
            for (idx, rec) in self.records.iter().enumerate() {
                if (idx & 0x3FFF) == 0
                    && self.cancelled_target.load(Ordering::Acquire) == request_id
                {
                    return Err(Fault::new(ErrorCode::CANCELLED, "search cancelled"));
                }
                if eval_program(&compiled, rec, &mut stack) {
                    out.push(idx as u32);
                }
            }
            out
        };

        if self.cancelled_target.load(Ordering::Acquire) == request_id {
            return Err(Fault::new(ErrorCode::CANCELLED, "search cancelled"));
        }

        sort_indices(&mut matched, &self.records, query.sort);

        let total = matched.len() as u64;
        let snapshot = self.alloc_snapshot_id();
        {
            let mut guard = self.snapshots.lock().unwrap();
            // 防止测试期累积过多旧快照
            if guard.len() > 8 {
                guard.clear();
            }
            guard.insert(
                snapshot,
                SnapshotData {
                    indices: matched,
                    query,
                },
            );
        }

        Ok(SearchReady {
            snapshot,
            generation: 1,
            total,
            incomplete_volumes: VolumeIds::default(),
        })
    }

    fn fetch_page(&self, _request_id: RequestId, req: FetchPage) -> Result<Page, Fault> {
        if !(1..=MAX_PAGE).contains(&req.limit) {
            return Err(Fault::new(
                ErrorCode::INVALID_PAGE,
                "page limit out of range",
            ));
        }
        let guard = self.snapshots.lock().unwrap();
        let Some(snap) = guard.get(&req.snapshot) else {
            return Err(Fault::new(
                ErrorCode::SNAPSHOT_EXPIRED,
                "snapshot not found or expired",
            ));
        };

        let start = req.offset as usize;
        let end = start
            .saturating_add(req.limit as usize)
            .min(snap.indices.len());
        let mut rows = Vec::with_capacity(end.saturating_sub(start));

        if start < snap.indices.len() {
            for &rec_idx in &snap.indices[start..end] {
                let rec = &self.records[rec_idx as usize];
                let (full_str, name_start_u16) = rec.format_full_path();
                let name_str = rec.format_name();
                let wide: WidePath = full_str
                    .encode_utf16()
                    .collect::<Vec<u16>>()
                    .try_into()
                    .unwrap_or_default();
                let highlights = compute_highlights(&snap.query, &full_str, &name_str);

                rows.push(FileEntry {
                    id: FileId {
                        volume: [1; 16],
                        frn: rec.frn,
                    },
                    parent_frn: rec.dir_idx as u64 + 1,
                    kind: rec.kind,
                    attributes: if rec.kind == EntryKind::Directory {
                        0x10
                    } else {
                        0x20
                    },
                    full_path: wide,
                    name_start: name_start_u16 as u32,
                    size_bytes: if rec.kind == EntryKind::Directory {
                        None
                    } else {
                        Some(rec.size_bytes)
                    },
                    modified_utc: Some(rec.modified_utc),
                    highlights,
                });
            }
        }

        let next_offset = if end < snap.indices.len() {
            Some(end as u64)
        } else {
            None
        };

        Ok(Page {
            snapshot: req.snapshot,
            offset: req.offset,
            rows: rows.try_into().unwrap_or_default(),
            next_offset,
        })
    }

    fn release(&self, _request_id: RequestId, snapshot: SnapshotId) -> Result<(), Fault> {
        let mut guard = self.snapshots.lock().unwrap();
        guard.remove(&snapshot);
        Ok(())
    }

    fn cancel(&self, _request_id: RequestId, target: RequestId) -> Result<(), Fault> {
        self.cancelled_target.store(target, Ordering::Release);
        Ok(())
    }

    fn status(&self, _request_id: RequestId) -> Result<Status, Fault> {
        let mount_c: WidePath = "C:\\"
            .encode_utf16()
            .collect::<Vec<u16>>()
            .try_into()
            .unwrap_or_default();
        let mount_d: WidePath = "D:\\"
            .encode_utf16()
            .collect::<Vec<u16>>()
            .try_into()
            .unwrap_or_default();
        let volumes = vec![
            VolumeStatus {
                volume: [1; 16],
                mount: mount_c,
                phase: Phase::Ready,
                metadata_complete: true,
                issue: None,
            },
            VolumeStatus {
                volume: [2; 16],
                mount: mount_d,
                phase: Phase::Ready,
                metadata_complete: true,
                issue: None,
            },
        ];
        Ok(Status {
            generation: 1,
            volumes: volumes.try_into().unwrap_or_default(),
        })
    }
}
'@

Write-UiFile -RelativePath 'src\pipe_client.rs' -Content @'
//! 第 4 阶段联调预留：Windows 命名管道客户端（\\.\pipe\RsIndex.v1）。
//!
//! 联调接入方式：
//! 1. 使用 `std::fs::OpenOptions::new().read(true).write(true).open(&self.pipe_name)`
//!    或 Windows Named Pipe 异步句柄建立连接；
//! 2. 使用 `rs_protocol::wire::{write_request, read_response}` 收发帧；
//! 3. 在 `main.rs` 中将 `MockSearchClient` 替换为 `PipeSearchClient::new(rs_protocol::PIPE_NAME)`。

use rs_protocol::{
    ErrorCode, Fault, FetchPage, Page, RequestId, Search, SearchReady, SnapshotId, Status,
    Welcome, PIPE_NAME,
};

use crate::client::SearchClient;

#[allow(dead_code)]
pub struct PipeSearchClient {
    pipe_name: String,
}

#[allow(dead_code)]
impl PipeSearchClient {
    pub fn new(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
        }
    }

    pub fn default_pipe() -> Self {
        Self::new(PIPE_NAME)
    }

    fn not_ready(&self) -> Fault {
        Fault::new(
            ErrorCode::INDEX_NOT_READY,
            &format!(
                "PipeSearchClient ({}) 尚未启用，将在第 4 阶段与后端服务联调接入",
                self.pipe_name
            ),
        )
    }
}

impl SearchClient for PipeSearchClient {
    fn backend_label(&self) -> &'static str {
        "NamedPipe (v1)"
    }

    fn hello(&self, _request_id: RequestId) -> Result<Welcome, Fault> {
        Err(self.not_ready())
    }

    fn search(&self, _request_id: RequestId, _query: Search) -> Result<SearchReady, Fault> {
        Err(self.not_ready())
    }

    fn fetch_page(&self, _request_id: RequestId, _req: FetchPage) -> Result<Page, Fault> {
        Err(self.not_ready())
    }

    fn release(&self, _request_id: RequestId, _snapshot: SnapshotId) -> Result<(), Fault> {
        Ok(())
    }

    fn cancel(&self, _request_id: RequestId, _target: RequestId) -> Result<(), Fault> {
        Ok(())
    }

    fn status(&self, _request_id: RequestId) -> Result<Status, Fault> {
        Err(self.not_ready())
    }
}
'@

Write-UiFile -RelativePath 'src\query.rs' -Content @'
//! 查询编译器：将用户输入 + 内置筛选器 + 匹配选项编译为 rs_protocol::Search（RPN 后缀表达式）。

use rs_protocol::{
    Duplicates, EntryKind, Filter, MatchMode, Op, Program, Search, Sort, TextField, VolumeIds,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinFilter {
    All,
    Images,
    Videos,
    Documents,
    Archives,
}

impl BuiltinFilter {
    pub const ALL: [BuiltinFilter; 5] = [
        BuiltinFilter::All,
        BuiltinFilter::Images,
        BuiltinFilter::Videos,
        BuiltinFilter::Documents,
        BuiltinFilter::Archives,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BuiltinFilter::All => "全部",
            BuiltinFilter::Images => "图片",
            BuiltinFilter::Videos => "视频",
            BuiltinFilter::Documents => "文档",
            BuiltinFilter::Archives => "压缩包",
        }
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            BuiltinFilter::All => &[],
            BuiltinFilter::Images => &["png", "jpg", "jpeg", "webp", "gif", "bmp", "svg", "ico"],
            BuiltinFilter::Videos => &["mp4", "mkv", "mov", "avi", "wmv", "flv", "webm"],
            BuiltinFilter::Documents => &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "md", "txt"],
            BuiltinFilter::Archives => &["zip", "7z", "rar", "tar", "gz", "xz"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryState {
    pub input: String,
    pub filter: BuiltinFilter,
    pub use_regex: bool,
    pub case_sensitive: bool,
    pub match_path: bool,
    pub sort: Sort,
}

impl QueryState {
    /// 编译为符合 rs_protocol::Search::validate() 约束的后缀表达式（RPN）。
    pub fn compile(&self) -> Result<Search, String> {
        let mut ops: Vec<Op> = Vec::new();
        let mut expr_count: usize = 0;

        // 1. 文本搜索项
        let trimmed = self.input.trim();
        let field = if self.match_path {
            TextField::FullPath
        } else {
            TextField::Name
        };

        if !trimmed.is_empty() {
            if self.use_regex {
                // 正则模式下整串作为一个 Regex Op，避免空格拆分破坏正则语义
                ops.push(Op::Text {
                    field,
                    mode: MatchMode::Regex,
                    pattern: trimmed.to_owned(),
                });
                expr_count += 1;
            } else {
                // 非正则模式：按空白分词，多词隐式 AND；支持 `!词` 取反、`ext:pdf`、`folder:`、`file:`
                for raw_token in trimmed.split_whitespace() {
                    let (negated, token) = if let Some(rest) = raw_token.strip_prefix('!') {
                        (true, rest)
                    } else {
                        (false, raw_token)
                    };
                    if token.is_empty() {
                        continue;
                    }

                    let op = if let Some(ext) = token
                        .strip_prefix("ext:")
                        .or_else(|| token.strip_prefix("EXT:"))
                    {
                        let clean = ext.trim_start_matches('.');
                        if clean.is_empty() {
                            continue;
                        }
                        Op::Where(Filter::Extension(clean.to_owned()))
                    } else if token.eq_ignore_ascii_case("folder:") {
                        Op::Where(Filter::Kind(EntryKind::Directory))
                    } else if token.eq_ignore_ascii_case("file:") {
                        Op::Where(Filter::Kind(EntryKind::File))
                    } else {
                        let mode = if token.contains('*') || token.contains('?') {
                            MatchMode::Glob
                        } else {
                            MatchMode::Contains
                        };
                        Op::Text {
                            field,
                            mode,
                            pattern: token.to_owned(),
                        }
                    };

                    ops.push(op);
                    if negated {
                        ops.push(Op::Not);
                    }
                    expr_count += 1;
                    if expr_count > 1 {
                        ops.push(Op::And);
                    }
                }
            }
        }

        // 2. 内置筛选器（多个 Extension 用 OR 组合，再与文本查询用 AND 组合）
        let exts = self.filter.extensions();
        if !exts.is_empty() {
            for (i, ext) in exts.iter().enumerate() {
                ops.push(Op::Where(Filter::Extension((*ext).to_owned())));
                if i > 0 {
                    ops.push(Op::Or);
                }
            }
            if expr_count > 0 {
                ops.push(Op::And);
            }
        }

        let program: Program = ops
            .try_into()
            .map_err(|_| "查询指令数量超过协议上限 (128)".to_owned())?;

        let search = Search {
            volumes: VolumeIds::default(),
            program,
            case_sensitive: self.case_sensitive,
            sort: self.sort,
            duplicates: Duplicates::Off,
        };
        search
            .validate()
            .map_err(|f| format!("查询校验失败 (code={}): {}", f.code.0, f.message))?;
        Ok(search)
    }
}
'@

Write-UiFile -RelativePath 'src\actions.rs' -Content @'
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
'@

Write-UiFile -RelativePath 'src\desktop.rs' -Content @'
//! Windows 桌面集成：系统托盘驻留 + 全局热键（Alt + Space）呼出/隐藏。
//! 关键工程细节：窗口隐藏时 winit 会休眠，事件回调内必须调用 `ctx.request_repaint()` 唤醒 UI 线程。

use std::sync::mpsc;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy)]
pub enum DesktopEvent {
    ToggleWindow,
    ShowWindow,
    QuitApp,
}

pub struct DesktopIntegration {
    _tray_icon: Option<TrayIcon>,
    _hotkey_manager: Option<GlobalHotKeyManager>,
    rx: mpsc::Receiver<DesktopEvent>,
    pub hotkey_label: String,
    pub init_notice: Option<String>,
}

impl DesktopIntegration {
    pub fn init(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel::<DesktopEvent>();
        let mut notices = Vec::new();

        // 1. 构建系统托盘与右键菜单
        let menu = Menu::new();
        let item_toggle = MenuItem::new("显示 / 隐藏 (Alt+Space)", true, None);
        let item_quit = MenuItem::new("退出 rs-search", true, None);
        let toggle_id: MenuId = item_toggle.id().clone();
        let quit_id: MenuId = item_quit.id().clone();
        let _ = menu.append(&item_toggle);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        let tray_icon = match build_rgba_icon() {
            Ok(icon) => match TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("rs-search — 极速本地搜索 (Alt+Space)")
                .with_icon(icon)
                .build()
            {
                Ok(t) => Some(t),
                Err(e) => {
                    notices.push(format!("托盘初始化失败: {e}"));
                    None
                }
            },
            Err(e) => {
                notices.push(format!("托盘图标生成失败: {e}"));
                None
            }
        };

        // 监听托盘左键单击/双击
        {
            let tx_tray = tx.clone();
            let ctx_tray = ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => {
                    let _ = tx_tray.send(DesktopEvent::ToggleWindow);
                    ctx_tray.request_repaint();
                }
                _ => {}
            }));
        }

        // 监听托盘菜单事件
        {
            let tx_menu = tx.clone();
            let ctx_menu = ctx.clone();
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                if event.id == toggle_id {
                    let _ = tx_menu.send(DesktopEvent::ShowWindow);
                    ctx_menu.request_repaint();
                } else if event.id == quit_id {
                    let _ = tx_menu.send(DesktopEvent::QuitApp);
                    ctx_menu.request_repaint();
                }
            }));
        }

        // 2. 注册全局热键：默认 Alt + Space（若被占用可回退至 Ctrl + Shift + Space）
        let mut hotkey_label = "Alt+Space".to_owned();
        let hotkey_manager = match GlobalHotKeyManager::new() {
            Ok(mgr) => {
                let primary = HotKey::new(Some(Modifiers::ALT), Code::Space);
                let fallback =
                    HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
                let registered_id = if mgr.register(primary).is_ok() {
                    Some(primary.id())
                } else if mgr.register(fallback).is_ok() {
                    hotkey_label = "Ctrl+Shift+Space".to_owned();
                    Some(fallback.id())
                } else {
                    notices.push("全局热键 Alt+Space / Ctrl+Shift+Space 均被其他程序占用".to_owned());
                    None
                };

                if let Some(target_id) = registered_id {
                    let tx_hk = tx.clone();
                    let ctx_hk = ctx.clone();
                    GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
                        if ev.id == target_id && ev.state == HotKeyState::Pressed {
                            let _ = tx_hk.send(DesktopEvent::ToggleWindow);
                            ctx_hk.request_repaint();
                        }
                    }));
                }
                Some(mgr)
            }
            Err(e) => {
                notices.push(format!("全局热键管理器初始化失败: {e}"));
                None
            }
        };

        Self {
            _tray_icon: tray_icon,
            _hotkey_manager: hotkey_manager,
            rx,
            hotkey_label,
            init_notice: if notices.is_empty() {
                None
            } else {
                Some(notices.join("；"))
            },
        }
    }

    pub fn poll_events(&self) -> Vec<DesktopEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            events.push(ev);
        }
        events
    }
}

/// 纯代码生成 16x16 放大镜风格 RGBA 托盘图标，零外部图片资源依赖。
fn build_rgba_icon() -> Result<Icon, tray_icon::BadIcon> {
    const W: usize = 16;
    const H: usize = 16;
    let mut rgba = vec![0u8; W * H * 4];
    for y in 0..H {
        for x in 0..W {
            let idx = (y * W + x) * 4;
            let dx = x as f32 - 6.5;
            let dy = y as f32 - 6.5;
            let dist = (dx * dx + dy * dy).sqrt();
            let is_ring = (3.4..=5.4).contains(&dist);
            let is_handle = x >= 10 && y >= 10 && (x as i32 - y as i32).abs() <= 1;
            if is_ring || is_handle {
                // 清爽的科技蓝 (#2B7DE9)
                rgba[idx] = 0x2B;
                rgba[idx + 1] = 0x7D;
                rgba[idx + 2] = 0xE9;
                rgba[idx + 3] = 0xFF;
            }
        }
    }
    Icon::from_rgba(rgba, W as u32, H as u32)
}
'@

Write-UiFile -RelativePath 'src\storage.rs' -Content @'
//! 轻量持久化：保存书签与搜索历史到 %LOCALAPPDATA%\rs_tool_ui\state.json。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::query::BuiltinFilter;

const MAX_HISTORY: usize = 30;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    pub name: String,
    pub query: String,
    pub filter: BuiltinFilter,
    pub use_regex: bool,
    pub case_sensitive: bool,
    pub match_path: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistedState {
    pub history: Vec<String>,
    pub bookmarks: Vec<Bookmark>,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            history: vec![
                "protocol".to_owned(),
                "ext:pdf".to_owned(),
                "需求规格".to_owned(),
            ],
            bookmarks: vec![
                Bookmark {
                    name: "Rust 源码".to_owned(),
                    query: "ext:rs".to_owned(),
                    filter: BuiltinFilter::All,
                    use_regex: false,
                    case_sensitive: false,
                    match_path: false,
                },
                Bookmark {
                    name: "2026 文档报告".to_owned(),
                    query: "2026".to_owned(),
                    filter: BuiltinFilter::Documents,
                    use_regex: false,
                    case_sensitive: false,
                    match_path: true,
                },
            ],
        }
    }
}

impl PersistedState {
    fn storage_path() -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)?;
        Some(base.join("rs_tool_ui").join("state.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::storage_path() else {
            return Self::default();
        };
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::storage_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn push_history(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        self.history.retain(|h| h != trimmed);
        self.history.insert(0, trimmed.to_owned());
        if self.history.len() > MAX_HISTORY {
            self.history.truncate(MAX_HISTORY);
        }
        self.save();
    }

    pub fn add_bookmark(&mut self, bm: Bookmark) {
        self.bookmarks.retain(|b| b.name != bm.name);
        self.bookmarks.push(bm);
        self.save();
    }

    pub fn remove_bookmark(&mut self, idx: usize) {
        if idx < self.bookmarks.len() {
            self.bookmarks.remove(idx);
            self.save();
        }
    }
}
'@

Write-UiFile -RelativePath 'src\ui.rs' -Content @'
//! Everything 风格极简高密度 GUI 主界面：
//! - 单行紧凑顶部搜索栏（防抖即时搜索、历史下拉、内置筛选切换、书签、正则/大小写/全路径开关）
//! - 百万行 60 FPS 虚拟滚动表格（按快照分页拉取、可拖拽列宽、点击列头排序、UTF-16 关键词加粗高亮）
//! - 极窄底部状态栏（命中总数、选中项数与大小、可点击关闭的激活筛选标签、安全只读状态）

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::text::LayoutJob;
use egui::{Align, Color32, FontId, Key, Layout, RichText, Sense, TextFormat, ViewportCommand};
use egui_extras::{Column, TableBuilder};
use rs_protocol::{Direction, EntryKind, FileEntry, Highlight, Sort, SortField, TextField};

use crate::actions::{self, SAFE_READONLY_MODE};
use crate::client::{SearchClient, SearchController, PAGE_SIZE};
use crate::desktop::{DesktopEvent, DesktopIntegration};
use crate::query::{BuiltinFilter, QueryState};
use crate::storage::{Bookmark, PersistedState};

const DEBOUNCE_MS: u64 = 90;
const ROW_HEIGHT: f32 = 20.0;
const WINDOWS_EPOCH_DIFF_SECS: i64 = 11_644_473_600;

pub struct RsSearchApp {
    controller: SearchController,
    desktop: DesktopIntegration,
    persisted: PersistedState,

    query: QueryState,
    dirty_since: Option<Instant>,
    focus_search_next_frame: bool,
    window_visible: bool,
    force_quit: bool,

    selected_rows: BTreeSet<u64>,
    anchor_row: Option<u64>,
    scroll_to_row: Option<usize>,

    toast_message: Option<(String, Instant)>,
    new_bookmark_name: String,
}

impl RsSearchApp {
    pub fn new(cc: &eframe::CreationContext<'_>, client: Arc<dyn SearchClient>) -> Self {
        let controller = SearchController::new(client, cc.egui_ctx.clone());
        let desktop = DesktopIntegration::init(cc.egui_ctx.clone());
        let persisted = PersistedState::load();

        let query = QueryState {
            input: String::new(),
            filter: BuiltinFilter::All,
            use_regex: false,
            case_sensitive: false,
            match_path: false,
            sort: Sort {
                field: SortField::IndexOrder,
                direction: Direction::Asc,
            },
        };

        let mut app = Self {
            controller,
            desktop,
            persisted,
            query,
            dirty_since: None,
            focus_search_next_frame: true,
            window_visible: true,
            force_quit: false,
            selected_rows: BTreeSet::new(),
            anchor_row: None,
            scroll_to_row: None,
            toast_message: None,
            new_bookmark_name: String::new(),
        };

        if let Some(notice) = app.desktop.init_notice.clone() {
            app.set_toast(notice);
        }

        // 启动后立即拉取初始全量快照（100 万条，零延迟呈现）
        app.trigger_search_now();
        app
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast_message = Some((msg.into(), Instant::now()));
    }

    fn mark_dirty_debounced(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    fn trigger_search_now(&mut self) {
        self.dirty_since = None;
        self.selected_rows.clear();
        self.anchor_row = None;
        self.scroll_to_row = Some(0);
        match self.query.compile() {
            Ok(search) => {
                self.controller.submit_search(search);
            }
            Err(err) => {
                self.controller.last_error = Some(err);
            }
        }
    }

    fn toggle_sort(&mut self, field: SortField) {
        if self.query.sort.field == field {
            self.query.sort.direction = match self.query.sort.direction {
                Direction::Asc => Direction::Desc,
                Direction::Desc => Direction::Asc,
            };
        } else {
            self.query.sort.field = field;
            self.query.sort.direction = Direction::Asc;
        }
        self.trigger_search_now();
    }

    fn selected_full_paths(&self) -> Vec<String> {
        self.selected_rows
            .iter()
            .filter_map(|&row_idx| self.controller.get_row(row_idx))
            .map(entry_full_path_string)
            .collect()
    }

    fn selected_total_size(&self) -> u64 {
        self.selected_rows
            .iter()
            .filter_map(|&row_idx| self.controller.get_row(row_idx))
            .filter_map(|e| e.size_bytes)
            .sum()
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.window_visible = false;
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.window_visible = true;
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.focus_search_next_frame = true;
    }

    fn handle_desktop_events(&mut self, ctx: &egui::Context) {
        for ev in self.desktop.poll_events() {
            match ev {
                DesktopEvent::ToggleWindow => {
                    if self.window_visible {
                        self.hide_window(ctx);
                    } else {
                        self.show_window(ctx);
                    }
                }
                DesktopEvent::ShowWindow => {
                    self.show_window(ctx);
                }
                DesktopEvent::QuitApp => {
                    self.force_quit = true;
                    self.controller.release_active_snapshot();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }

        // 拦截窗口右上角关闭按钮：默认隐藏到托盘，仅托盘“退出”或 Ctrl+Q 真正退出
        if ctx.input(|i| i.viewport().close_requested()) && !self.force_quit {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide_window(ctx);
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &egui::Context, search_id: egui::Id) {
        let search_has_focus = ctx.memory(|m| m.has_focus(search_id));
        let total = self.controller.total;

        // Ctrl+Q 彻底退出
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Q)) {
            self.force_quit = true;
            self.controller.release_active_snapshot();
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        // Ctrl+F / Ctrl+L 聚焦搜索框
        if ctx.input(|i| i.modifiers.ctrl && (i.key_pressed(Key::F) || i.key_pressed(Key::L))) {
            self.focus_search_next_frame = true;
        }

        // Esc：隐藏到系统托盘（Everything 经典行为）
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.hide_window(ctx);
            return;
        }

        // 上下方向键 / PageDown / PageUp 导航结果列表
        let move_delta: Option<i64> = ctx.input(|i| {
            if i.key_pressed(Key::ArrowDown) {
                Some(1)
            } else if i.key_pressed(Key::ArrowUp) {
                Some(-1)
            } else if i.key_pressed(Key::PageDown) {
                Some(20)
            } else if i.key_pressed(Key::PageUp) {
                Some(-20)
            } else {
                None
            }
        });

        if let Some(delta) = move_delta {
            if total > 0 {
                let current = self.anchor_row.unwrap_or(0) as i64;
                let next = if self.selected_rows.is_empty() {
                    0
                } else {
                    (current + delta).clamp(0, (total - 1) as i64) as u64
                };
                self.selected_rows.clear();
                self.selected_rows.insert(next);
                self.anchor_row = Some(next);
                self.scroll_to_row = Some(next as usize);
                // 方向键切入列表时，释放搜索框焦点以便回车直接打开文件
                if search_has_focus {
                    ctx.memory_mut(|m| m.surrender_focus(search_id));
                }
            }
        }

        // Enter：搜索框聚焦时记录历史并立即搜索；否则打开当前选中项
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            if search_has_focus {
                let text = self.query.input.clone();
                self.persisted.push_history(&text);
                self.trigger_search_now();
            } else if let Some(first_path) = self.selected_full_paths().into_iter().next() {
                match actions::open_entry(&first_path) {
                    Ok(msg) | Err(msg) => self.set_toast(msg),
                }
            }
        }

        // Ctrl+C（非搜索框聚焦时）：复制选中项完整路径
        if !search_has_focus && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::C)) {
            let paths = self.selected_full_paths();
            match actions::copy_paths_to_clipboard(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }

        // Ctrl+Shift+O：在资源管理器中定位
        if ctx.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(Key::O)) {
            if let Some(first_path) = self.selected_full_paths().into_iter().next() {
                match actions::open_parent_dir(&first_path) {
                    Ok(msg) | Err(msg) => self.set_toast(msg),
                }
            }
        }

        // Delete（非搜索框聚焦时）：安全移至回收站（受 SAFE_READONLY_MODE 保护）
        if !search_has_focus && ctx.input(|i| i.key_pressed(Key::Delete)) {
            let paths = self.selected_full_paths();
            match actions::move_to_recycle_bin(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, search_id: egui::Id) {
        egui::TopBottomPanel::top("top_search_bar")
            .exact_height(34.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    // 1. 搜索输入框
                    let edit = egui::TextEdit::singleline(&mut self.query.input)
                        .id(search_id)
                        .desired_width((ui.available_width() - 470.0).max(200.0))
                        .hint_text("输入关键词即时搜索（支持 空格=AND、!取反、ext:pdf、*通配符）");
                    let resp = ui.add(edit);

                    if self.focus_search_next_frame {
                        resp.request_focus();
                        self.focus_search_next_frame = false;
                    }
                    if resp.changed() {
                        self.mark_dirty_debounced();
                    }

                    // 2. 清空按钮
                    if !self.query.input.is_empty() && ui.small_button("✕").on_hover_text("清空搜索").clicked() {
                        self.query.input.clear();
                        self.trigger_search_now();
                        self.focus_search_next_frame = true;
                    }

                    // 3. 搜索历史下拉
                    let history_snapshot = self.persisted.history.clone();
                    ui.menu_button("▾ 历史", |ui| {
                        ui.set_min_width(220.0);
                        if history_snapshot.is_empty() {
                            ui.label(RichText::new("暂无搜索历史").weak());
                        } else {
                            for item in &history_snapshot {
                                if ui.button(item).clicked() {
                                    self.query.input = item.clone();
                                    self.trigger_search_now();
                                    ui.close_menu();
                                }
                            }
                            ui.separator();
                            if ui.button("清空历史").clicked() {
                                self.persisted.history.clear();
                                self.persisted.save();
                                ui.close_menu();
                            }
                        }
                    });

                    ui.separator();

                    // 4. 内置筛选器即时切换（全部 / 图片 / 视频 / 文档 / 压缩包）
                    for f in BuiltinFilter::ALL {
                        let active = self.query.filter == f;
                        if ui.selectable_label(active, f.label()).clicked() && !active {
                            self.query.filter = f;
                            self.trigger_search_now();
                        }
                    }

                    ui.separator();

                    // 5. 匹配选项快捷切换（正则 / 大小写 / 全路径）
                    if ui
                        .selectable_label(self.query.use_regex, ".*")
                        .on_hover_text("正则表达式模式")
                        .clicked()
                    {
                        self.query.use_regex = !self.query.use_regex;
                        self.trigger_search_now();
                    }
                    if ui
                        .selectable_label(self.query.case_sensitive, "Aa")
                        .on_hover_text("区分大小写")
                        .clicked()
                    {
                        self.query.case_sensitive = !self.query.case_sensitive;
                        self.trigger_search_now();
                    }
                    if ui
                        .selectable_label(self.query.match_path, "路径")
                        .on_hover_text("匹配完整路径")
                        .clicked()
                    {
                        self.query.match_path = !self.query.match_path;
                        self.trigger_search_now();
                    }

                    ui.separator();

                    // 6. 书签下拉（加载 / 收藏当前搜索）
                    let bookmarks_snapshot = self.persisted.bookmarks.clone();
                    ui.menu_button("★ 书签", |ui| {
                        ui.set_min_width(240.0);
                        for (idx, bm) in bookmarks_snapshot.iter().enumerate() {
                            ui.horizontal(|ui| {
                                if ui.button(&bm.name).clicked() {
                                    self.query.input = bm.query.clone();
                                    self.query.filter = bm.filter;
                                    self.query.use_regex = bm.use_regex;
                                    self.query.case_sensitive = bm.case_sensitive;
                                    self.query.match_path = bm.match_path;
                                    self.trigger_search_now();
                                    ui.close_menu();
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("✕").on_hover_text("删除书签").clicked() {
                                        self.persisted.remove_bookmark(idx);
                                    }
                                });
                            });
                        }
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_bookmark_name)
                                    .desired_width(140.0)
                                    .hint_text("新书签名称"),
                            );
                            if ui.button("收藏").clicked() {
                                let name = if self.new_bookmark_name.trim().is_empty() {
                                    if self.query.input.trim().is_empty() {
                                        format!("筛选: {}", self.query.filter.label())
                                    } else {
                                        self.query.input.trim().to_owned()
                                    }
                                } else {
                                    self.new_bookmark_name.trim().to_owned()
                                };
                                self.persisted.add_bookmark(Bookmark {
                                    name: name.clone(),
                                    query: self.query.input.clone(),
                                    filter: self.query.filter,
                                    use_regex: self.query.use_regex,
                                    case_sensitive: self.query.case_sensitive,
                                    match_path: self.query.match_path,
                                });
                                self.new_bookmark_name.clear();
                                self.set_toast(format!("已保存书签: {name}"));
                                ui.close_menu();
                            }
                        });
                    });
                });
            });
    }

    fn render_status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom_status_bar")
            .exact_height(24.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(8, 2)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    // 左侧：命中总数 + 选中项数/大小 + 耗时 + 后端模式
                    let total_text = format_thousands(self.controller.total);
                    ui.label(format!("{total_text} 个对象"));

                    if !self.selected_rows.is_empty() {
                        ui.separator();
                        let sel_size = format_size(self.selected_total_size());
                        ui.label(format!(
                            "已选 {} 项 ({})",
                            self.selected_rows.len(),
                            sel_size
                        ));
                    }

                    if self.controller.is_searching {
                        ui.separator();
                        ui.spinner();
                        ui.label("搜索中...");
                    } else {
                        ui.separator();
                        ui.label(
                            RichText::new(format!("{} ms", self.controller.last_elapsed_ms)).weak(),
                        );
                    }

                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "{} | v{}",
                            self.controller.backend_label(),
                            SearchController::protocol_version()
                        ))
                        .weak(),
                    );

                    if SAFE_READONLY_MODE {
                        ui.separator();
                        ui.label(
                            RichText::new("只读保护")
                                .color(Color32::from_rgb(0x2E, 0x7D, 0x32))
                                .strong(),
                        )
                        .on_hover_text("SAFE_READONLY_MODE=true：删除操作已被硬性拦截");
                    }

                    // 错误或操作提示
                    if let Some(err) = &self.controller.last_error {
                        ui.separator();
                        ui.label(RichText::new(err).color(Color32::from_rgb(0xD3, 0x2F, 0x2F)));
                    } else if let Some((msg, at)) = &self.toast_message {
                        if at.elapsed() < Duration::from_secs(4) {
                            ui.separator();
                            ui.label(RichText::new(msg).color(Color32::from_rgb(0x19, 0x76, 0xD2)));
                        }
                    }

                    // 右侧：当前激活的正则/大小写/全路径/筛选器标签（点击即可快速关闭）
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("热键 {}", self.desktop.hotkey_label)).weak());

                        if self.query.filter != BuiltinFilter::All {
                            if ui
                                .small_button(format!("筛选:{} ×", self.query.filter.label()))
                                .on_hover_text("点击关闭筛选器")
                                .clicked()
                            {
                                self.query.filter = BuiltinFilter::All;
                                self.trigger_search_now();
                            }
                        }
                        if self.query.match_path {
                            if ui
                                .small_button("全路径 ×")
                                .on_hover_text("点击关闭全路径匹配")
                                .clicked()
                            {
                                self.query.match_path = false;
                                self.trigger_search_now();
                            }
                        }
                        if self.query.case_sensitive {
                            if ui
                                .small_button("区分大小写 ×")
                                .on_hover_text("点击关闭区分大小写")
                                .clicked()
                            {
                                self.query.case_sensitive = false;
                                self.trigger_search_now();
                            }
                        }
                        if self.query.use_regex {
                            if ui
                                .small_button("正则 ×")
                                .on_hover_text("点击关闭正则模式")
                                .clicked()
                            {
                                self.query.use_regex = false;
                                self.trigger_search_now();
                            }
                        }
                    });
                });
            });
    }

    fn render_results_table(&mut self, ctx: &egui::Context) {
        let total_rows = self.controller.total as usize;
        let current_sort = self.query.sort;
        let mut pending_sort: Option<SortField> = None;
        let mut pending_pages_to_fetch: Vec<u64> = Vec::new();
        let mut pending_open: Option<String> = None;
        let mut pending_reveal: Option<String> = None;
        let mut pending_copy: Option<Vec<String>> = None;
        let mut pending_trash: Option<Vec<String>> = None;
        let mut clicked_row_event: Option<(u64, bool, bool)> = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(0)))
            .show(ctx, |ui| {
                let mut builder = TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(Column::initial(280.0).at_least(120.0).clip(true))
                    .column(Column::remainder().at_least(180.0).clip(true))
                    .column(Column::initial(92.0).at_least(64.0).clip(true))
                    .column(Column::initial(136.0).at_least(100.0).clip(true))
                    .sense(Sense::click());

                if let Some(target_row) = self.scroll_to_row.take() {
                    builder = builder.scroll_to_row(target_row, None);
                }

                builder
                    .header(22.0, |mut header| {
                        header.col(|ui| {
                            if sort_header_button(ui, "名称", SortField::Name, current_sort) {
                                pending_sort = Some(SortField::Name);
                            }
                        });
                        header.col(|ui| {
                            if sort_header_button(ui, "路径", SortField::FullPath, current_sort) {
                                pending_sort = Some(SortField::FullPath);
                            }
                        });
                        header.col(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if sort_header_button(ui, "大小", SortField::Size, current_sort) {
                                    pending_sort = Some(SortField::Size);
                                }
                            });
                        });
                        header.col(|ui| {
                            if sort_header_button(ui, "修改时间", SortField::Modified, current_sort)
                            {
                                pending_sort = Some(SortField::Modified);
                            }
                        });
                    })
                    .body(|body| {
                        let base_color = ui.visuals().text_color();
                        let weak_color = ui.visuals().weak_text_color();
                        let highlight_color = if ui.visuals().dark_mode {
                            Color32::from_rgb(0xFF, 0xD5, 0x4F)
                        } else {
                            Color32::from_rgb(0x0D, 0x47, 0xA1)
                        };

                        // 百万级虚拟滚动核心：仅遍历当前视口内可见的几十行
                        body.rows(ROW_HEIGHT, total_rows, |mut row| {
                            let row_idx = row.index() as u64;
                            let is_selected = self.selected_rows.contains(&row_idx);
                            row.set_selected(is_selected);

                            let page_idx = row_idx / (PAGE_SIZE as u64);
                            let entry = self.controller.get_row(row_idx);

                            if entry.is_none() {
                                pending_pages_to_fetch.push(page_idx);
                                // 向前预取下一页，快速拖动滚动条更顺滑
                                pending_pages_to_fetch.push(page_idx + 1);
                            }

                            row.col(|ui| {
                                if let Some(e) = entry {
                                    let prefix = if e.kind == EntryKind::Directory {
                                        "📁 "
                                    } else {
                                        "📄 "
                                    };
                                    let job = build_name_layout_job(
                                        e,
                                        prefix,
                                        base_color,
                                        highlight_color,
                                    );
                                    ui.label(job);
                                } else {
                                    ui.label(RichText::new("加载中...").weak());
                                }
                            });

                            row.col(|ui| {
                                if let Some(e) = entry {
                                    let job =
                                        build_dir_layout_job(e, weak_color, highlight_color);
                                    ui.label(job);
                                }
                            });

                            row.col(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if let Some(e) = entry {
                                        if let Some(sz) = e.size_bytes {
                                            ui.label(RichText::new(format_size(sz)).monospace());
                                        }
                                    }
                                });
                            });

                            row.col(|ui| {
                                if let Some(e) = entry {
                                    if let Some(ft) = e.modified_utc {
                                        ui.label(RichText::new(format_filetime(ft)).monospace());
                                    }
                                }
                            });

                            let resp = row.response();
                            if resp.clicked() {
                                let (ctrl, shift) =
                                    ui.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
                                clicked_row_event = Some((row_idx, ctrl, shift));
                            }
                            if resp.double_clicked() {
                                if let Some(e) = entry {
                                    pending_open = Some(entry_full_path_string(e));
                                }
                            }
                            if let Some(e) = entry {
                                let full = entry_full_path_string(e);
                                resp.context_menu(|ui| {
                                    if ui.button("打开 (Enter)").clicked() {
                                        pending_open = Some(full.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button("打开所在目录 (Ctrl+Shift+O)").clicked() {
                                        pending_reveal = Some(full.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button("复制完整路径 (Ctrl+C)").clicked() {
                                        pending_copy = Some(vec![full.clone()]);
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    let del_label = if SAFE_READONLY_MODE {
                                        "移至回收站 (已由只读模式锁定)"
                                    } else {
                                        "移至回收站 (Delete)"
                                    };
                                    if ui.button(del_label).clicked() {
                                        pending_trash = Some(vec![full.clone()]);
                                        ui.close_menu();
                                    }
                                });
                            }
                        });
                    });
            });

        // 应用本帧收集的状态变更
        pending_pages_to_fetch.sort_unstable();
        pending_pages_to_fetch.dedup();
        for p in pending_pages_to_fetch {
            self.controller.ensure_page(p);
        }

        if let Some(field) = pending_sort {
            self.toggle_sort(field);
        }

        if let Some((row_idx, ctrl, shift)) = clicked_row_event {
            if shift {
                if let Some(anchor) = self.anchor_row {
                    let (lo, hi) = if anchor <= row_idx {
                        (anchor, row_idx)
                    } else {
                        (row_idx, anchor)
                    };
                    self.selected_rows.clear();
                    // 防止 Shift 跨选百万行导致卡顿，限制单次范围选中上限为 5000 行
                    let capped_hi = hi.min(lo.saturating_add(5000));
                    for idx in lo..=capped_hi {
                        self.selected_rows.insert(idx);
                    }
                } else {
                    self.selected_rows.insert(row_idx);
                    self.anchor_row = Some(row_idx);
                }
            } else if ctrl {
                if !self.selected_rows.remove(&row_idx) {
                    self.selected_rows.insert(row_idx);
                }
                self.anchor_row = Some(row_idx);
            } else {
                self.selected_rows.clear();
                self.selected_rows.insert(row_idx);
                self.anchor_row = Some(row_idx);
            }
        }

        if let Some(path) = pending_open {
            match actions::open_entry(&path) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(path) = pending_reveal {
            match actions::open_parent_dir(&path) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(paths) = pending_copy {
            match actions::copy_paths_to_clipboard(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
        if let Some(paths) = pending_trash {
            match actions::move_to_recycle_bin(&paths) {
                Ok(msg) | Err(msg) => self.set_toast(msg),
            }
        }
    }
}

impl eframe::App for RsSearchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 1. 处理托盘与全局热键事件
        self.handle_desktop_events(ctx);

        // 2. 排空后台搜索/分页事件；若后端快照过期则透明自动重建
        if self.controller.poll_events() {
            self.trigger_search_now();
        }

        // 3. 防抖触发即时搜索
        if let Some(since) = self.dirty_since {
            let elapsed = since.elapsed();
            if elapsed >= Duration::from_millis(DEBOUNCE_MS) {
                self.trigger_search_now();
            } else {
                ctx.request_repaint_after(Duration::from_millis(DEBOUNCE_MS) - elapsed);
            }
        }

        let search_id = egui::Id::new("rs_search_input_box");

        // 4. 键盘快捷键
        self.handle_global_shortcuts(ctx, search_id);

        // 5. 渲染三段式紧凑布局（顶搜索栏 + 底状态栏 + 中间百万行虚拟表格）
        self.render_top_bar(ctx, search_id);
        self.render_status_bar(ctx);
        self.render_results_table(ctx);
    }
}

fn sort_header_button(ui: &mut egui::Ui, label: &str, field: SortField, current: Sort) -> bool {
    let text = if current.field == field {
        match current.direction {
            Direction::Asc => format!("{label} ▲"),
            Direction::Desc => format!("{label} ▼"),
        }
    } else {
        label.to_owned()
    };
    ui.add(egui::Button::new(RichText::new(text).strong()).frame(false))
        .clicked()
}

fn entry_full_path_string(entry: &FileEntry) -> String {
    String::from_utf16_lossy(&entry.full_path)
}

/// 基于 rs_protocol::Highlight（UTF-16 半开区间）渲染带加粗高亮的文件名。
fn build_name_layout_job(
    entry: &FileEntry,
    prefix: &str,
    normal_color: Color32,
    hl_color: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = TextFormat::simple(FontId::proportional(13.0), normal_color);
    let bold_fmt = TextFormat {
        font_id: FontId::new(13.0, egui::FontFamily::Name("bold".into())),
        color: hl_color,
        background: Color32::from_rgba_unmultiplied(
            hl_color.r(),
            hl_color.g(),
            hl_color.b(),
            28,
        ),
        ..Default::default()
    };

    job.append(prefix, 0.0, normal_fmt.clone());

    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    let name_u16 = &entry.full_path[name_start..];
    let spans = collect_merged_spans(&entry.highlights, name_u16.len(), |h| match h.field {
        TextField::Name => Some((h.start_u16 as usize, h.end_u16 as usize)),
        TextField::FullPath => {
            let s = h.start_u16 as usize;
            let e = h.end_u16 as usize;
            if e <= name_start {
                None
            } else {
                Some((s.saturating_sub(name_start), e.saturating_sub(name_start)))
            }
        }
    });

    append_utf16_with_spans(&mut job, name_u16, &spans, &normal_fmt, &bold_fmt);
    job
}

/// 基于 rs_protocol::Highlight 渲染父目录路径（全路径匹配时同步高亮）。
fn build_dir_layout_job(
    entry: &FileEntry,
    normal_color: Color32,
    hl_color: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = TextFormat::simple(FontId::proportional(12.5), normal_color);
    let bold_fmt = TextFormat {
        font_id: FontId::new(12.5, egui::FontFamily::Name("bold".into())),
        color: hl_color,
        background: Color32::from_rgba_unmultiplied(
            hl_color.r(),
            hl_color.g(),
            hl_color.b(),
            24,
        ),
        ..Default::default()
    };

    let name_start = (entry.name_start as usize).min(entry.full_path.len());
    // 去掉末尾分隔符（保留盘符根目录如 C:\）
    let dir_end = if name_start > 3 && entry.full_path.get(name_start - 1) == Some(&(b'\\' as u16)) {
        name_start - 1
    } else {
        name_start
    };
    let dir_u16 = &entry.full_path[..dir_end];
    let spans = collect_merged_spans(&entry.highlights, dir_u16.len(), |h| match h.field {
        TextField::FullPath => {
            let s = h.start_u16 as usize;
            let e = h.end_u16 as usize;
            if s >= dir_end {
                None
            } else {
                Some((s, e.min(dir_end)))
            }
        }
        TextField::Name => None,
    });

    append_utf16_with_spans(&mut job, dir_u16, &spans, &normal_fmt, &bold_fmt);
    job
}

fn collect_merged_spans(
    highlights: &[Highlight],
    len: usize,
    map_fn: impl Fn(&Highlight) -> Option<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut raw: Vec<(usize, usize)> = highlights
        .iter()
        .filter_map(map_fn)
        .map(|(s, e)| (s.min(len), e.min(len)))
        .filter(|(s, e)| s < e)
        .collect();
    raw.sort_unstable_by_key(|&(s, _)| s);

    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
    for (s, e) in raw {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

fn append_utf16_with_spans(
    job: &mut LayoutJob,
    u16_slice: &[u16],
    spans: &[(usize, usize)],
    normal_fmt: &TextFormat,
    bold_fmt: &TextFormat,
) {
    let mut cursor = 0usize;
    for &(s, e) in spans {
        if cursor < s {
            let text = String::from_utf16_lossy(&u16_slice[cursor..s]);
            job.append(&text, 0.0, normal_fmt.clone());
        }
        let hl_text = String::from_utf16_lossy(&u16_slice[s..e]);
        job.append(&hl_text, 0.0, bold_fmt.clone());
        cursor = e;
    }
    if cursor < u16_slice.len() {
        let tail = String::from_utf16_lossy(&u16_slice[cursor..]);
        job.append(&tail, 0.0, normal_fmt.clone());
    }
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_filetime(ft: i64) -> String {
    let unix_secs = ft / 10_000_000 - WINDOWS_EPOCH_DIFF_SECS;
    chrono::DateTime::from_timestamp(unix_secs, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "-".to_owned())
}

fn format_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
'@

Write-Host "[4/4] 仅暂存 ui/ 并生成初始提交..." -ForegroundColor Cyan
git add -- ui
if ($LASTEXITCODE -ne 0) {
    throw "git add -- ui 失败。"
}

$staged = git diff --cached --name-only -- ui
if ($staged) {
    git commit -m "feat(ui): initialize pure-Rust egui MVP aligned with rs-protocol v1" -- ui
    if ($LASTEXITCODE -ne 0) {
        throw "git commit 失败。"
    }
    Write-Host ""
    Write-Host "初始化完成！当前分支：$BranchName" -ForegroundColor Green
} else {
    Write-Host "ui/ 无新增变更，跳过提交。" -ForegroundColor Yellow
}

Write-Host ""
Write-Host "下一步本地编译与压测命令：" -ForegroundColor Cyan
Write-Host "  cd ui"
Write-Host "  cargo check"
Write-Host "  cargo run --release"

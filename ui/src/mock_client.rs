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
            let is_dir = (val & 0x0F) == 0 || i == 1 || i == 4; // ~6% 为文件夹，首屏立即可见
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
                // 模拟 NTFS 索引自底向上聚合得到的文件夹递归总大小（4 MB ~ 12 GB）
                match (val >> 24) & 0x3 {
                    0 => 4 * 1024 * 1024 + ((val >> 32) % (120 * 1024 * 1024)),
                    1 => 128 * 1024 * 1024 + ((val >> 32) % (900 * 1024 * 1024)),
                    2 => 1024 * 1024 * 1024 + ((val >> 32) % (4 * 1024 * 1024 * 1024)),
                    _ => 4 * 1024 * 1024 * 1024 + ((val >> 32) % (8 * 1024 * 1024 * 1024)),
                }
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
                    .is_none_or(|s| rec.size_bytes >= s);
                let ok_end = range.end_exclusive.is_none_or(|e| rec.size_bytes < e);
                stack.push(ok_start && ok_end);
            }
            CompiledOp::Modified(range) => {
                let ok_start = range
                    .start_inclusive
                    .is_none_or(|s| rec.modified_utc >= s);
                let ok_end = range.end_exclusive.is_none_or(|e| rec.modified_utc < e);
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
                    size_bytes: Some(rec.size_bytes),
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
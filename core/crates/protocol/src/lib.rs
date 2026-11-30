//! 本地搜索协议 v1。Postcard 按结构体字段和枚举变体的声明顺序编码。
#![forbid(unsafe_code)]

#[cfg(feature = "async-wire")]
pub mod async_wire;
mod list;
pub mod wire;
pub use list::{List, TooManyItems};
use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 1;
pub const PIPE_NAME: &str = r"\\.\pipe\RsIndex.v1";
pub const MAX_PAGE: u16 = 512;
pub const SNAPSHOT_IDLE_MS: u32 = 30_000;
pub const MAX_PATTERN_BYTES: usize = 4096;
pub type RequestId = u64;
/// 卷 GUID 按规范文本从左到右每两位十六进制取一个字节。
pub type VolumeId = [u8; 16];
/// 服务端为结果快照生成的随机标识，仅对创建它的已认证连接有效。
pub type SnapshotId = [u8; 16];
pub type WidePath = List<u16, 32767>;
pub type VolumeIds = List<VolumeId, 256>;
pub type Program = List<Op, 128>;
pub type Rows = List<FileEntry, { MAX_PAGE as usize }>;
/// Windows FILETIME。自 UTC 1601 年 1 月 1 日零点起，每个计数为 100 纳秒。
pub type FileTime = i64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Hello { min: u16, max: u16 },
    Search(Search),
    FetchPage(FetchPage),
    Release { snapshot: SnapshotId },
    Cancel { target: RequestId },
    Status,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Search {
    /// 空列表表示调用者可见的全部本机固定 NTFS 卷。
    pub volumes: VolumeIds,
    /// 后缀表达式。空表达式匹配全部条目。
    pub program: Program,
    pub case_sensitive: bool,
    pub sort: Sort,
    pub duplicates: Duplicates,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    Text {
        field: TextField,
        mode: MatchMode,
        pattern: String,
    },
    Where(Filter),
    And,
    Or,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextField {
    Name,
    FullPath,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchMode {
    Contains,
    Glob,
    Regex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Filter {
    Extension(String),
    Size(HalfOpen<u64>),
    Modified(HalfOpen<FileTime>),
    Kind(EntryKind),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HalfOpen<T> {
    /// 范围包含下界，缺省表示无下界。
    pub start_inclusive: Option<T>,
    /// 范围排除上界，缺省表示无上界。
    pub end_exclusive: Option<T>,
}

impl<T: Ord> HalfOpen<T> {
    fn valid(&self) -> bool {
        match (&self.start_inclusive, &self.end_exclusive) {
            (Some(start), Some(end)) => start < end,
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sort {
    pub field: SortField,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortField {
    IndexOrder,
    Name,
    FullPath,
    Extension,
    Size,
    Modified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Asc,
    Desc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Duplicates {
    Off,
    SameName,
    SameSize,
    SameNameAndSize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchPage {
    pub snapshot: SnapshotId,
    /// 在该快照的稳定排序中从零开始计数。
    pub offset: u64,
    /// 每页允许申请 1 到 512 行，实际行数还受帧大小限制。
    pub limit: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Welcome(Welcome),
    SearchReady(SearchReady),
    Page(Page),
    Status(Status),
    Ack,
    Error(Fault),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub version: u16,
    pub max_page: u16,
    pub max_response_bytes: u32,
    pub snapshot_idle_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchReady {
    pub snapshot: SnapshotId,
    pub generation: u64,
    /// 该快照中调用者可见并满足全部条件的目录项数，包括不同的可见硬链接。
    pub total: u64,
    /// 查询范围里覆盖不完整的可见卷，界面可通过状态请求查询原因。
    pub incomplete_volumes: VolumeIds,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub snapshot: SnapshotId,
    pub offset: u64,
    pub rows: Rows,
    /// 仍有后续结果时等于本页起点加实际行数，结束时为空。
    pub next_offset: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileId {
    pub volume: VolumeId,
    pub frn: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub id: FileId,
    pub parent_frn: u64,
    pub kind: EntryKind,
    pub attributes: u32,
    pub full_path: WidePath,
    /// 基名在完整路径中的起点，以 UTF-16 码元计数。
    pub name_start: u32,
    pub size_bytes: Option<u64>,
    pub modified_utc: Option<FileTime>,
    pub highlights: List<Highlight, 64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlight {
    /// 文件名高亮相对基名，路径高亮相对完整路径。
    pub field: TextField,
    /// 半开区间，边界不会拆开有效代理对。
    pub start_u16: u32,
    pub end_u16: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub generation: u64,
    pub volumes: List<VolumeStatus, 256>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeStatus {
    pub volume: VolumeId,
    pub mount: WidePath,
    pub phase: Phase,
    pub metadata_complete: bool,
    pub issue: Option<ErrorCode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Enumerating,
    Hydrating,
    CatchingUp,
    Ready,
    Rebuilding,
    Polling,
    Offline,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    pub code: ErrorCode,
    pub message: String,
    /// 正则或查询指令出错时，指向后缀表达式中的指令。
    pub op_index: Option<u16>,
    pub retry_after_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ErrorCode(pub u16);

impl ErrorCode {
    pub const VERSION_MISMATCH: Self = Self(1);
    pub const BAD_REQUEST: Self = Self(2);
    pub const INVALID_QUERY: Self = Self(3);
    pub const INVALID_PAGE: Self = Self(4);
    pub const ACCESS_DENIED: Self = Self(5);
    pub const INDEX_NOT_READY: Self = Self(6);
    pub const SNAPSHOT_EXPIRED: Self = Self(7);
    pub const CANCELLED: Self = Self(8);
    pub const BUSY: Self = Self(9);
    pub const NO_JOURNAL: Self = Self(10);
    pub const UNSUPPORTED_RECORD: Self = Self(11);
    pub const RESOURCE_LIMIT: Self = Self(12);
    pub const INTERNAL: Self = Self(13);
    pub const VOLUME_UNAVAILABLE: Self = Self(14);
}

impl Fault {
    pub fn new(code: ErrorCode, message: &str) -> Self {
        Self {
            code,
            message: message.to_owned(),
            op_index: None,
            retry_after_ms: None,
        }
    }
}

impl Request {
    /// 检查请求结构。正则编译和执行预算由搜索引擎负责。
    pub fn validate(&self) -> Result<(), Fault> {
        match self {
            Self::Hello { min, max } if *min == 0 || min > max => {
                Err(Fault::new(ErrorCode::BAD_REQUEST, "invalid version range"))
            }
            Self::FetchPage(p) if !(1..=MAX_PAGE).contains(&p.limit) => Err(Fault::new(
                ErrorCode::INVALID_PAGE,
                "page limit out of range",
            )),
            Self::Cancel { target: 0 } => Err(Fault::new(
                ErrorCode::BAD_REQUEST,
                "request ID must be nonzero",
            )),
            Self::Search(s) => s.validate(),
            _ => Ok(()),
        }
    }
}

impl Search {
    pub fn validate(&self) -> Result<(), Fault> {
        let mut depth = 0usize;
        for (i, op) in self.program.iter().enumerate() {
            let invalid = |message| {
                let mut error = Fault::new(ErrorCode::INVALID_QUERY, message);
                error.op_index = Some(i as u16);
                error
            };
            match op {
                Op::And | Op::Or => {
                    if depth < 2 {
                        return Err(invalid("missing binary operand"));
                    }
                    depth -= 1;
                }
                Op::Not => {
                    if depth == 0 {
                        return Err(invalid("missing operand for NOT"));
                    }
                }
                Op::Text { pattern, .. } => {
                    if pattern.is_empty() || pattern.len() > MAX_PATTERN_BYTES {
                        return Err(invalid("invalid pattern length"));
                    }
                    depth += 1;
                }
                Op::Where(filter) => {
                    let valid = match filter {
                        Filter::Size(range) => range.valid(),
                        Filter::Modified(range) => range.valid(),
                        Filter::Kind(_) => true,
                        Filter::Extension(ext) => {
                            ext.encode_utf16().count() <= 255
                                && !ext.contains(['.', '/', '\\', '\0'])
                        }
                    };
                    if !valid {
                        return Err(invalid("invalid filter"));
                    }
                    depth += 1;
                }
            }
        }
        if !self.program.is_empty() && depth != 1 {
            return Err(Fault::new(ErrorCode::INVALID_QUERY, "uncombined operands"));
        }
        Ok(())
    }
}

//! 索引快照持久化 (.db) 与 USN 断点续传（v2：CRC32 校验 + 原子替换）。
//! - 格式：4B 魔数 `RSDB` + 4B 小端版本号 (2) + 4B IEEE CRC32 + postcard 载荷；
//! - 原子写盘：先写入同目录 `.db.tmp` 并 `sync_all()`，再通过 Win32
//!   `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` 原子替换目标文件，
//!   不再存在“先删后重命名”的崩溃丢档窗口；
//! - 损坏告警：魔数/版本/CRC32 校验失败或反序列化失败时输出明确诊断日志并回退全量扫描。

use rs_index_core::{DirMap, DirectoryBlock, Volume};
use rs_protocol::VolumeId;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    sync::Arc,
};

const MAGIC: [u8; 4] = *b"RSDB";
const FORMAT_VERSION: u32 = 2;
const HEADER_LEN: usize = 12;

#[derive(Serialize, Deserialize)]
struct DbFile {
    volumes: Vec<PersistedVolume>,
}

#[derive(Serialize, Deserialize)]
pub struct PersistedVolume {
    pub id: VolumeId,
    pub root: u64,
    pub journal_id: u64,
    pub next_usn: i64,
    pub dirs: Vec<(u64, Vec<PersistedItem>)>,
}

#[derive(Serialize, Deserialize)]
pub struct PersistedItem {
    pub frn: u64,
    pub name: Vec<u16>,
    pub attributes: u32,
    pub size: Option<u64>,
    pub modified: Option<i64>,
}

impl PersistedVolume {
    pub fn from_live(vol: &Volume, journal_id: u64, next_usn: i64) -> Self {
        let mut dirs = Vec::with_capacity(vol.dirs.len());
        for (&dir_frn, block) in vol.dirs.iter() {
            let mut items = Vec::with_capacity(block.rows.len());
            for (row_idx, item) in block.rows.iter().enumerate() {
                items.push(PersistedItem {
                    frn: item.frn,
                    name: block.name(row_idx),
                    attributes: item.attributes,
                    size: item.file_size(),
                    modified: item.modified(),
                });
            }
            dirs.push((dir_frn, items));
        }
        Self {
            id: vol.id,
            root: vol.root,
            journal_id,
            next_usn,
            dirs,
        }
    }

    pub fn into_volume(self, mount: Vec<u16>) -> io::Result<(Volume, u64, i64)> {
        let mut dirs = DirMap::with_capacity(self.dirs.len());
        for (dir_frn, items) in self.dirs {
            let mut block = DirectoryBlock::default();
            for item in items {
                block
                    .push(
                        item.frn,
                        &item.name,
                        item.attributes,
                        item.size,
                        item.modified,
                    )
                    .map_err(|f| io::Error::new(io::ErrorKind::InvalidData, f.message))?;
            }
            dirs.insert(dir_frn, Arc::new(block));
        }
        Ok((
            Volume {
                id: self.id,
                mount,
                root: self.root,
                dirs,
            },
            self.journal_id,
            self.next_usn,
        ))
    }
}

/// 标准 IEEE 802.3 CRC32（零外部依赖，用于检测 .db 截断或静默位翻转）。
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn load_all(path: &Path) -> HashMap<VolumeId, PersistedVolume> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return HashMap::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "读取索引缓存失败，将回退全量扫描");
            return HashMap::new();
        }
    };
    if bytes.len() < HEADER_LEN || bytes[..4] != MAGIC {
        tracing::warn!(path = %path.display(), "索引缓存文件头无效，将忽略并重建索引");
        return HashMap::new();
    }
    let ver = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if ver != FORMAT_VERSION {
        tracing::warn!(path = %path.display(), actual = ver, expected = FORMAT_VERSION, "索引缓存版本不匹配，将重建索引");
        return HashMap::new();
    }
    let expected_crc = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let payload = &bytes[HEADER_LEN..];
    let actual_crc = crc32_ieee(payload);
    if actual_crc != expected_crc {
        tracing::warn!(path = %path.display(), actual_crc = format_args!("0x{actual_crc:08x}"), expected_crc = format_args!("0x{expected_crc:08x}"), "索引缓存 CRC32 校验失败，文件可能已损坏，将回退全量扫描");
        return HashMap::new();
    }
    match postcard::from_bytes::<DbFile>(payload) {
        Ok(db) => db.volumes.into_iter().map(|v| (v.id, v)).collect(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "索引缓存反序列化失败，将回退全量扫描");
            HashMap::new()
        }
    }
}

pub fn save_all(path: &Path, volumes: Vec<PersistedVolume>) -> io::Result<()> {
    if volumes.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = postcard::to_allocvec(&DbFile { volumes })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let crc = crc32_ieee(&payload);

    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&payload);

    let tmp = path.with_extension("db.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&out)?;
        f.sync_all()?;
    }

    atomic_replace(&tmp, path)
}

#[cfg(windows)]
pub(crate) fn atomic_replace(tmp: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let src_w: Vec<u16> = tmp.as_os_str().encode_wide().chain([0]).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain([0]).collect();
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn atomic_replace(tmp: &Path, dst: &Path) -> io::Result<()> {
    fs::rename(tmp, dst)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DbInspection {
    pub exists: bool,
    pub size_bytes: u64,
    pub version: Option<u32>,
    pub crc_valid: bool,
    pub volume_count: usize,
    pub error: Option<String>,
}

/// 供 `rs-service --diagnose` 与安全测试校验 `.db` 文件魔数、版本、CRC32 与反序列化完整性。
pub fn inspect_db(path: &Path) -> DbInspection {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return DbInspection {
                exists: false,
                size_bytes: 0,
                version: None,
                crc_valid: false,
                volume_count: 0,
                error: None,
            };
        }
        Err(e) => {
            return DbInspection {
                exists: false,
                size_bytes: 0,
                version: None,
                crc_valid: false,
                volume_count: 0,
                error: Some(e.to_string()),
            };
        }
    };
    let size_bytes = bytes.len() as u64;
    if bytes.len() < HEADER_LEN || bytes[..4] != MAGIC {
        return DbInspection {
            exists: true,
            size_bytes,
            version: None,
            crc_valid: false,
            volume_count: 0,
            error: Some("invalid RSDB header magic or truncated file".to_owned()),
        };
    }
    let ver = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if ver != FORMAT_VERSION {
        return DbInspection {
            exists: true,
            size_bytes,
            version: Some(ver),
            crc_valid: false,
            volume_count: 0,
            error: Some(format!("unsupported version v{ver} (expected v{FORMAT_VERSION})")),
        };
    }
    let expected_crc = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let payload = &bytes[HEADER_LEN..];
    let actual_crc = crc32_ieee(payload);
    if actual_crc != expected_crc {
        return DbInspection {
            exists: true,
            size_bytes,
            version: Some(ver),
            crc_valid: false,
            volume_count: 0,
            error: Some(format!(
                "CRC32 mismatch (actual=0x{actual_crc:08x}, expected=0x{expected_crc:08x})"
            )),
        };
    }
    match postcard::from_bytes::<DbFile>(payload) {
        Ok(db) => DbInspection {
            exists: true,
            size_bytes,
            version: Some(ver),
            crc_valid: true,
            volume_count: db.volumes.len(),
            error: None,
        },
        Err(e) => DbInspection {
            exists: true,
            size_bytes,
            version: Some(ver),
            crc_valid: true,
            volume_count: 0,
            error: Some(format!("postcard decode failed: {e}")),
        },
    }
}

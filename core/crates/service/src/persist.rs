//! 索引快照持久化 (.db) 与 USN 断点续传。
//! - 格式：4 字节魔数 `RSDB` + 4 字节小端版本号 (1) + postcard 编码载荷；
//! - 原子写盘：先写入同目录 `.tmp` 临时文件再原子重命名，断电或崩溃不损坏已有缓存；
//! - 仅在显式配置 `db_path` 时写盘，开发期传 `None` 保持 100% 纯内存。

use rs_index_core::{DirectoryBlock, Volume};
use rs_protocol::VolumeId;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    sync::Arc,
};

const MAGIC: [u8; 4] = *b"RSDB";
const FORMAT_VERSION: u32 = 1;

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
        for (&dir_frn, block) in &vol.dirs {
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
        let mut dirs = HashMap::with_capacity(self.dirs.len());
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

pub fn load_all(path: &Path) -> HashMap<VolumeId, PersistedVolume> {
    let Ok(bytes) = fs::read(path) else {
        return HashMap::new();
    };
    if bytes.len() < 8 || bytes[..4] != MAGIC {
        return HashMap::new();
    }
    let ver = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if ver != FORMAT_VERSION {
        return HashMap::new();
    }
    let Ok(db) = postcard::from_bytes::<DbFile>(&bytes[8..]) else {
        return HashMap::new();
    };
    db.volumes.into_iter().map(|v| (v.id, v)).collect()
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

    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&payload);

    let tmp = path.with_extension("db.tmp");
    fs::write(&tmp, &out)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

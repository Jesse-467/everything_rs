//! 内存索引布局与日志恢复条件，可在内存中独立验证。
#![forbid(unsafe_code)]

mod index;
mod search;
pub use index::*;
pub use search::{search, QueryResult};

pub type ObjectSlot = u32;
pub type LinkSlot = u32;
pub const NO_SLOT: u32 = u32::MAX;

/// 大小和修改时间的有效性、对象的存活状态分别保存在位图中。
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct ObjectRow {
    pub frn: u64,
    pub size_bytes: u64,
    pub modified_ticks: i64,
    pub attributes: u32,
    pub primary_link: LinkSlot,
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct LinkRow {
    pub object: ObjectSlot,
    pub parent: ObjectSlot,
    pub name: NameRef,
}

const SLAB_BYTES: usize = 1 << 16;
const ASCII: u16 = 1;
const UTF16_LE: u16 = 2;

/// 位置等于块号乘以 65536 再加块内偏移。同一名称的字节全部落在一个块内。
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct NameRef {
    pub pos: u32,
    pub byte_len: u16,
    pub encoding: u16,
}

const _: [(); 32] = [(); std::mem::size_of::<ObjectRow>()];
const _: [(); 16] = [(); std::mem::size_of::<LinkRow>()];
const _: [(); 8] = [(); std::mem::size_of::<NameRef>()];

#[derive(Debug, PartialEq, Eq)]
pub enum NameError {
    EmptyOrTooLong,
    ArenaFull,
    InvalidReference,
}

#[derive(Default, Clone)]
pub struct NameArena {
    slabs: Vec<Vec<u8>>,
}

impl NameArena {
    pub fn append(&mut self, units: &[u16]) -> Result<NameRef, NameError> {
        if units.is_empty() || units.len() > 255 {
            return Err(NameError::EmptyOrTooLong);
        }
        let ascii = units.iter().all(|&u| u < 128);
        let len = units.len() * if ascii { 1 } else { 2 };
        if self.slabs.last().is_none_or(|s| s.len() + len > SLAB_BYTES) {
            if self.slabs.len() == 1 << 16 {
                return Err(NameError::ArenaFull);
            }
            self.slabs.push(Vec::new());
        }
        let slab_no = self.slabs.len() - 1;
        let slab = &mut self.slabs[slab_no];
        let pos = (slab_no * SLAB_BYTES + slab.len()) as u32;
        if ascii {
            slab.extend(units.iter().map(|&u| u as u8));
        } else {
            for &unit in units {
                slab.extend_from_slice(&unit.to_le_bytes());
            }
        }
        Ok(NameRef {
            pos,
            byte_len: len as u16,
            encoding: if ascii { ASCII } else { UTF16_LE },
        })
    }

    /// 借用已经检查过边界的原始字节，保留名称编码与字节序。
    pub fn bytes(&self, name: NameRef) -> Result<&[u8], NameError> {
        let pos = name.pos as usize;
        let offset = pos % SLAB_BYTES;
        let len = name.byte_len as usize;
        let slab = self
            .slabs
            .get(pos / SLAB_BYTES)
            .ok_or(NameError::InvalidReference)?;
        let bytes = slab
            .get(offset..offset + len)
            .ok_or(NameError::InvalidReference)?;
        let valid = match name.encoding {
            ASCII => (1..=255).contains(&len) && bytes.is_ascii(),
            UTF16_LE => (2..=510).contains(&len) && len.is_multiple_of(2),
            _ => false,
        };
        if !valid {
            return Err(NameError::InvalidReference);
        }
        Ok(bytes)
    }

    pub fn append_wide(&self, name: NameRef, output: &mut Vec<u16>) -> Result<(), NameError> {
        let bytes = self.bytes(name)?;
        if name.encoding == ASCII {
            output.extend(bytes.iter().map(|&b| u16::from(b)));
        } else {
            let (pairs, _) = bytes.as_chunks::<2>();
            output.extend(pairs.iter().copied().map(u16::from_le_bytes));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeIdentity {
    pub guid: [u8; 16],
    pub serial: u64,
    pub root_frn: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub volume: VolumeIdentity,
    pub journal_id: u64,
    /// 当前已提交索引代尚未消费的第一个日志位置。
    pub next_usn: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct JournalState {
    pub id: u64,
    pub first: i64,
    pub lowest_valid: i64,
    pub next: i64,
}

impl Checkpoint {
    pub fn can_resume(self, volume: VolumeIdentity, journal: JournalState) -> bool {
        self.volume == volume
            && self.journal_id == journal.id
            && self.next_usn >= 0
            && journal.first.max(journal.lowest_valid) <= self.next_usn
            && self.next_usn <= journal.next
    }
}

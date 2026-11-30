use crate::{NameArena, NameRef};
use rs_protocol::{EntryKind, ErrorCode, Fault, VolumeId};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub const DIRECTORY: u32 = 0x10;
pub const REPARSE: u32 = 0x400;

pub fn check_cancel(cancel: &AtomicBool) -> Result<(), Fault> {
    if cancel.load(Ordering::Relaxed) {
        Err(Fault::new(ErrorCode::CANCELLED, "查询已取消"))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub frn: u64,
    pub name: NameRef,
    pub attributes: u32,
    size: u64,
    modified: i64,
}
impl Item {
    pub fn set_metadata(&mut self, value: Option<(u64, i64)>) {
        (self.size, self.modified) = value.unwrap_or((u64::MAX, i64::MIN));
    }
    pub fn kind(self) -> EntryKind {
        if self.attributes & DIRECTORY != 0 {
            EntryKind::Directory
        } else {
            EntryKind::File
        }
    }
    pub fn directory(self) -> bool {
        self.attributes & DIRECTORY != 0
    }
    pub fn reparse(self) -> bool {
        self.attributes & REPARSE != 0
    }
    pub fn file_size(self) -> Option<u64> {
        (self.size != u64::MAX).then_some(self.size)
    }
    pub fn modified(self) -> Option<i64> {
        (self.modified != i64::MIN).then_some(self.modified)
    }
}

#[derive(Default, Clone)]
pub struct DirectoryBlock {
    names: NameArena,
    pub rows: Vec<Item>,
}
impl DirectoryBlock {
    pub fn push(
        &mut self,
        frn: u64,
        name: &[u16],
        attributes: u32,
        size: Option<u64>,
        modified: Option<i64>,
    ) -> Result<(), Fault> {
        let name = self
            .names
            .append(name)
            .map_err(|_| Fault::new(ErrorCode::RESOURCE_LIMIT, "目录项名称超出范围"))?;
        self.rows.push(Item {
            frn,
            name,
            attributes,
            size: size.unwrap_or(u64::MAX),
            modified: modified.unwrap_or(i64::MIN),
        });
        Ok(())
    }
    pub fn name(&self, row: usize) -> Vec<u16> {
        let mut name = Vec::new();
        self.names
            .append_wide(self.rows[row].name, &mut name)
            .expect("已校验的名字池");
        name
    }
    pub fn text(&self, row: usize) -> std::borrow::Cow<'_, str> {
        let name = self.rows[row].name;
        if name.encoding == 1 {
            return std::borrow::Cow::Borrowed(
                std::str::from_utf8(self.names.bytes(name).expect("已校验的名字"))
                    .expect("ASCII 名称"),
            );
        }
        String::from_utf16_lossy(&self.name(row)).into()
    }
}
const DIR_SHARDS: usize = 64;

#[inline]
fn shard_index(frn: u64) -> usize {
    ((frn ^ (frn >> 16) ^ (frn >> 32)) as usize) & (DIR_SHARDS - 1)
}

/// 64 分片写时复制（CoW）目录表：
/// - `Clone` 仅复制 64 个 `Arc` 指针（O(64)），彻底消除冷扫发布与 USN 增量更新时的整表深拷贝；
/// - 修改单个目录仅对所在分片（约 1/64）触发 `Arc::make_mut`，其余 63 个分片零拷贝共享。
#[derive(Clone)]
pub struct DirMap {
    shards: [Arc<HashMap<u64, Arc<DirectoryBlock>>>; DIR_SHARDS],
    len: usize,
}

impl Default for DirMap {
    fn default() -> Self {
        Self::new()
    }
}

impl DirMap {
    pub fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| Arc::new(HashMap::new())),
            len: 0,
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        let per = cap.div_ceil(DIR_SHARDS);
        Self {
            shards: std::array::from_fn(|_| Arc::new(HashMap::with_capacity(per))),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, frn: &u64) -> Option<&Arc<DirectoryBlock>> {
        self.shards[shard_index(*frn)].get(frn)
    }

    pub fn contains_key(&self, frn: &u64) -> bool {
        self.shards[shard_index(*frn)].contains_key(frn)
    }

    pub fn insert(&mut self, frn: u64, block: Arc<DirectoryBlock>) -> Option<Arc<DirectoryBlock>> {
        let prev = Arc::make_mut(&mut self.shards[shard_index(frn)]).insert(frn, block);
        if prev.is_none() {
            self.len += 1;
        }
        prev
    }

    pub fn remove(&mut self, frn: &u64) -> Option<Arc<DirectoryBlock>> {
        if !self.shards[shard_index(*frn)].contains_key(frn) {
            return None;
        }
        let prev = Arc::make_mut(&mut self.shards[shard_index(*frn)]).remove(frn);
        if prev.is_some() {
            self.len -= 1;
        }
        prev
    }

    pub fn get_mut(&mut self, frn: &u64) -> Option<&mut Arc<DirectoryBlock>> {
        if !self.shards[shard_index(*frn)].contains_key(frn) {
            return None;
        }
        Arc::make_mut(&mut self.shards[shard_index(*frn)]).get_mut(frn)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &Arc<DirectoryBlock>)> {
        self.shards.iter().flat_map(|shard| shard.iter())
    }

    /// 供测试验证未修改分片的 CoW 零拷贝共享。
    pub fn shard_ptr_eq(&self, other: &Self, frn: u64) -> bool {
        let idx = shard_index(frn);
        Arc::ptr_eq(&self.shards[idx], &other.shards[idx])
    }
}

impl std::ops::Index<&u64> for DirMap {
    type Output = Arc<DirectoryBlock>;
    fn index(&self, frn: &u64) -> &Self::Output {
        self.get(frn).expect("dir frn not found")
    }
}

impl From<HashMap<u64, Arc<DirectoryBlock>>> for DirMap {
    fn from(map: HashMap<u64, Arc<DirectoryBlock>>) -> Self {
        let mut out = Self::with_capacity(map.len());
        for (k, v) in map {
            out.insert(k, v);
        }
        out
    }
}

impl FromIterator<(u64, Arc<DirectoryBlock>)> for DirMap {
    fn from_iter<T: IntoIterator<Item = (u64, Arc<DirectoryBlock>)>>(iter: T) -> Self {
        let mut out = Self::new();
        for (k, v) in iter {
            out.insert(k, v);
        }
        out
    }
}

#[derive(Clone)]
pub struct Volume {
    pub id: VolumeId,
    pub mount: Vec<u16>,
    pub root: u64,
    pub dirs: DirMap,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Hit {
    pub dir: u32,
    pub row: u32,
}

pub struct VisibleDirectory {
    pub volume: usize,
    pub frn: u64,
    pub block: Arc<DirectoryBlock>,
    pub visible: Vec<bool>,
    parent: Option<Hit>,
    total: Option<u64>,
}
pub struct View {
    pub volumes: Vec<Arc<Volume>>,
    pub dirs: Vec<VisibleDirectory>,
    by_frn: HashMap<(usize, u64), usize>,
}
impl VisibleDirectory {
    pub fn parent_link(&self) -> Option<Hit> {
        self.parent
    }
}
pub fn join_wide(mut parent: Vec<u16>, name: &[u16]) -> Vec<u16> {
    if parent.last() != Some(&92) {
        parent.push(92);
    }
    parent.extend_from_slice(name);
    parent
}

impl View {
    /// 回调在客户令牌下核对当前目录，返回可见链接位图。拒绝访问的子目录大小保持未知。
    pub fn build(
        volumes: Vec<Arc<Volume>>,
        cancel: &AtomicBool,
        allow: impl FnMut(usize, u64, &[u16], &DirectoryBlock) -> Result<Option<Vec<bool>>, Fault>,
    ) -> Result<Self, Fault> {
        Self::build_reusing(volumes, cancel, None, allow)
    }
    /// 调用方仅可传入相同客户令牌、卷范围和权限世代的旧视图。同一个目录块可复用已核对的行。
    pub fn build_reusing(
        volumes: Vec<Arc<Volume>>,
        cancel: &AtomicBool,
        prior: Option<&View>,
        mut allow: impl FnMut(usize, u64, &[u16], &DirectoryBlock) -> Result<Option<Vec<bool>>, Fault>,
    ) -> Result<Self, Fault> {
        let mut view = Self {
            volumes,
            dirs: Vec::new(),
            by_frn: HashMap::new(),
        };
        for vi in 0..view.volumes.len() {
            let volume = view.volumes[vi].clone();
            let mut todo = vec![(volume.root, None)];
            while let Some((frn, parent)) = todo.pop() {
                check_cancel(cancel)?;
                if view.by_frn.contains_key(&(vi, frn)) {
                    continue;
                }
                let Some(block) = volume.dirs.get(&frn) else {
                    continue;
                };
                let saved = prior.and_then(|old| {
                    let dir = &old.dirs[*old.by_frn.get(&(vi, frn))?];
                    (old.volumes[vi].id == volume.id && Arc::ptr_eq(&dir.block, block))
                        .then_some(&dir.visible)
                });
                let visible = if let Some(mask) = saved {
                    mask.clone()
                } else {
                    let path = parent.map_or_else(|| volume.mount.clone(), |hit| view.path(hit));
                    let Some(mask) = allow(vi, frn, &path, block)? else {
                        continue;
                    };
                    mask
                };
                if visible.len() != block.rows.len() {
                    return Err(Fault::new(ErrorCode::INTERNAL, "目录可见位图长度无效"));
                }
                let di = u32::try_from(view.dirs.len())
                    .map_err(|_| Fault::new(ErrorCode::RESOURCE_LIMIT, "目录数过多"))?;
                view.by_frn.insert((vi, frn), di as usize);
                let mut total = Some(0u64);
                for (i, item) in block.rows.iter().enumerate() {
                    if !visible[i] {
                        continue;
                    }
                    if item.directory() && !item.reparse() {
                        todo.push((
                            item.frn,
                            Some(Hit {
                                dir: di,
                                row: i as u32,
                            }),
                        ));
                    } else if !item.directory() {
                        total = total
                            .zip(item.file_size())
                            .and_then(|(a, b)| a.checked_add(b));
                    }
                }
                view.dirs.push(VisibleDirectory {
                    volume: vi,
                    frn,
                    block: block.clone(),
                    visible,
                    parent,
                    total,
                });
            }
        }
        for di in (0..view.dirs.len()).rev() {
            let dir = &view.dirs[di];
            let mut total = dir.total;
            for (i, item) in dir.block.rows.iter().enumerate() {
                if !dir.visible[i] || !item.directory() || item.reparse() {
                    continue;
                }
                let child = view.by_frn.get(&(dir.volume, item.frn)).and_then(|&c| {
                    (view.dirs[c].parent
                        == Some(Hit {
                            dir: di as u32,
                            row: i as u32,
                        }))
                    .then_some(view.dirs[c].total)
                    .flatten()
                });
                total = total.zip(child).and_then(|(a, b)| a.checked_add(b));
            }
            view.dirs[di].total = total;
        }
        Ok(view)
    }
    pub fn parent_path(&self, di: usize) -> Vec<u16> {
        let mut ancestors = Vec::new();
        let mut cur = di;
        while let Some(hit) = self.dirs[cur].parent {
            ancestors.push(hit);
            cur = hit.dir as usize;
        }
        let mut path = self.volumes[self.dirs[di].volume].mount.clone();
        for hit in ancestors.into_iter().rev() {
            path = join_wide(
                path,
                &self.dirs[hit.dir as usize].block.name(hit.row as usize),
            );
        }
        path
    }
    pub fn path(&self, h: Hit) -> Vec<u16> {
        join_wide(
            self.parent_path(h.dir as usize),
            &self.dirs[h.dir as usize].block.name(h.row as usize),
        )
    }
    pub fn item(&self, h: Hit) -> Item {
        self.dirs[h.dir as usize].block.rows[h.row as usize]
    }
    pub fn size(&self, h: Hit) -> Option<u64> {
        let d = &self.dirs[h.dir as usize];
        let item = self.item(h);
        if !item.directory() {
            return item.file_size();
        }
        self.by_frn
            .get(&(d.volume, item.frn))
            .and_then(|&i| self.dirs[i].total)
    }
}

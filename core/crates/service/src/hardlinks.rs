//! 同一文件的目录信息可能只在最近访问的别名上更新。按 FRN 读一次对象并同步各目录项。
use rs_index_core::Volume;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub struct HardLinks {
    pub parents: HashMap<u64, Vec<u64>>,
    metadata: HashMap<u64, Option<(u64, i64)>>,
}
impl HardLinks {
    pub fn replace(&mut self, frn: u64, parents: Vec<u64>) {
        if parents.is_empty() {
            self.parents.remove(&frn);
            self.metadata.remove(&frn);
        } else {
            self.parents.insert(frn, parents);
        }
    }
    pub fn build(vol: &mut Volume, mut metadata: impl FnMut(u64) -> Option<(u64, i64)>) -> Self {
        let mut first = HashMap::new();
        let mut parents = HashMap::new();
        for (&parent, b) in vol.dirs.iter() {
            for row in &b.rows {
                if row.directory() {
                    continue;
                }
                if let Some(old) = first.insert(row.frn, parent) {
                    let p = parents.entry(row.frn).or_insert_with(|| vec![old]);
                    if !p.contains(&parent) {
                        p.push(parent)
                    }
                }
            }
        }
        drop(first);
        let values = parents.keys().map(|&frn| (frn, metadata(frn))).collect();
        let dirty = parents.values().flatten().copied().collect();
        let links = Self {
            parents,
            metadata: values,
        };
        links.apply(vol, &dirty);
        links
    }
    fn apply(&self, vol: &mut Volume, dirs: &HashSet<u64>) {
        for p in dirs {
            if let Some(block) = vol.dirs.get_mut(p) {
                for row in &mut Arc::make_mut(block).rows {
                    if let Some(info) = self.metadata.get(&row.frn) {
                        row.set_metadata(*info)
                    }
                }
            }
        }
    }
    pub fn update(
        &mut self,
        vol: &mut Volume,
        mut touched: HashSet<u64>,
        changed: &HashSet<u64>,
        mut metadata: impl FnMut(u64) -> Option<(u64, i64)>,
    ) {
        // 改名可以让现有硬链接换父目录，包含普通文件变动的目录页也需要恢复对象级元数据。
        for &frn in changed {
            if let Some(parents) = self.parents.get_mut(&frn) {
                parents.retain(|p| !touched.contains(p));
                self.metadata.insert(frn, metadata(frn));
            }
        }
        for &p in &touched {
            if let Some(block) = vol.dirs.get(&p) {
                for row in &block.rows {
                    if let Some(parents) = self.parents.get_mut(&row.frn) {
                        if !parents.contains(&p) {
                            parents.push(p)
                        }
                    }
                }
            }
        }
        for frn in changed {
            if let Some(parents) = self.parents.get(frn) {
                touched.extend(parents)
            }
            if self.parents.get(frn).is_some_and(Vec::is_empty) {
                self.parents.remove(frn);
                self.metadata.remove(frn);
            }
        }
        self.apply(vol, &touched);
        // 写入中的文件可能先产生 USN，再更新目录项缓存。按 FRN 读取实际逻辑长度。
        let mut singles = HashMap::new();
        for p in &touched {
            if let Some(b) = vol.dirs.get_mut(p) {
                for row in &mut Arc::make_mut(b).rows {
                    if !row.directory()
                        && changed.contains(&row.frn)
                        && !self.parents.contains_key(&row.frn)
                    {
                        let fresh = *singles.entry(row.frn).or_insert_with(|| metadata(row.frn));
                        if fresh.is_some() {
                            row.set_metadata(fresh);
                        }
                    }
                }
            }
        }
    }
    pub fn complete(&self) -> bool {
        self.metadata.values().all(Option::is_some)
    }
    pub fn missing(&self) -> impl Iterator<Item = u64> + '_ {
        self.metadata
            .iter()
            .filter_map(|(&id, v)| v.is_none().then_some(id))
    }
}

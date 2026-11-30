//! 同一批日志按对象、父目录归并。批次失败时调用方丢弃工作代，保持已发布快照与游标一致。
use crate::{hardlinks::HardLinks, records::Event};
use rs_index_core::{DirectoryBlock, Volume, DIRECTORY, REPARSE};
use std::{collections::HashSet, io, sync::atomic::AtomicBool};
use windows_sys::Win32::System::Ioctl::*;

#[derive(Default)]
pub struct Delta {
    pub dirs: HashSet<u64>,
    files: HashSet<u64>,
    links: HashSet<u64>,
    pub revoke: bool,
}
pub trait Metadata {
    fn directory(&self, frn: u64) -> io::Result<DirectoryBlock>;
    fn link_parents(&self, frn: u64) -> io::Result<Vec<u64>>;
    fn file_metadata(&self, frn: u64) -> io::Result<(u64, i64)>;
}
impl Delta {
    pub fn retry_missing(&mut self, links: &HardLinks) {
        for frn in links.missing() {
            self.files.insert(frn);
            if let Some(parents) = links.parents.get(&frn) {
                self.dirs.extend(parents);
            }
        }
    }
    pub fn observe(&mut self, r: Event, links: &HardLinks) {
        self.dirs.insert(r.parent);
        self.files.insert(r.frn);
        if r.attrs & DIRECTORY != 0 && r.attrs & REPARSE == 0 {
            self.dirs.insert(r.frn);
        }
        if let Some(parents) = links.parents.get(&r.frn) {
            self.dirs.extend(parents)
        }
        self.revoke |= r.reason
            & (USN_REASON_SECURITY_CHANGE
                | USN_REASON_RENAME_OLD_NAME
                | USN_REASON_RENAME_NEW_NAME
                | USN_REASON_FILE_DELETE
                | USN_REASON_REPARSE_POINT_CHANGE
                | USN_REASON_HARD_LINK_CHANGE)
            != 0;
        if r.reason & USN_REASON_HARD_LINK_CHANGE != 0 {
            self.links.insert(r.frn);
        }
    }
    pub fn apply(
        mut self,
        vol: &mut Volume,
        links: &mut HardLinks,
        blocked: &mut HashSet<u64>,
        stop: &AtomicBool,
        source: &impl Metadata,
    ) -> io::Result<()> {
        if !self.links.is_empty() {
            for (&p, block) in vol.dirs.iter() {
                if block.rows.iter().any(|r| self.links.contains(&r.frn)) {
                    self.dirs.insert(p);
                }
            }
            for frn in self.links {
                let actual = source.link_parents(frn)?;
                self.dirs.extend(actual.iter().copied());
                links.replace(frn, actual);
            }
        }
        let touched = super::catalog::refresh(
            |id| source.directory(id),
            vol,
            self.dirs.into_iter().collect(),
            blocked,
            stop,
        )?;
        links.update(vol, touched, &self.files, |id| {
            source.file_metadata(id).ok()
        });
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::records;
    use rs_index_core::{DirMap, View};
    use std::{collections::HashMap, sync::Arc};
    fn dir(entries: &[(u64, &str, u32, u64)]) -> DirectoryBlock {
        let mut b = DirectoryBlock::default();
        for &(id, n, a, s) in entries {
            b.push(
                id,
                &n.encode_utf16().collect::<Vec<_>>(),
                a,
                Some(s),
                Some(1),
            )
            .unwrap()
        }
        b
    }
    fn record(file: u64, parent: u64, reason: u32) -> Vec<u8> {
        let mut s = vec![0; 64];
        s[0..4].copy_from_slice(&64u32.to_le_bytes());
        s[4..6].copy_from_slice(&2u16.to_le_bytes());
        s[8..16].copy_from_slice(&file.to_le_bytes());
        s[16..24].copy_from_slice(&parent.to_le_bytes());
        s[40..44].copy_from_slice(&reason.to_le_bytes());
        s[56..58].copy_from_slice(&2u16.to_le_bytes());
        s[58..60].copy_from_slice(&60u16.to_le_bytes());
        s[60] = b'x';
        s
    }
    #[test]
    fn journal_move_growth_and_link_creation_update_only_affected_directories() {
        let mut v = Volume {
            id: [1; 16],
            root: 1,
            mount: vec![68, 58, 92],
            dirs: DirMap::from(HashMap::from([
                (
                    1,
                    Arc::new(dir(&[(10, "A", DIRECTORY, 0), (20, "B", DIRECTORY, 0)])),
                ),
                (10, Arc::new(dir(&[(42, "old", 0, 3)]))),
                (20, Arc::new(dir(&[]))),
            ])),
        };
        let old = v.clone();
        let mut links = HardLinks::build(&mut v, |_| None);
        let mut batch = Delta::default();
        for (i, (p, flags)) in [
            (10, USN_REASON_RENAME_OLD_NAME),
            (20, USN_REASON_RENAME_NEW_NAME | USN_REASON_DATA_EXTEND),
            (10, USN_REASON_HARD_LINK_CHANGE),
        ]
        .into_iter()
        .enumerate()
        {
            let mut data = (2048 + i as u64).to_le_bytes().to_vec();
            data.extend(record(42, p, flags));
            assert_eq!(
                records::usn(&data, |r| batch.observe(r, &links)).unwrap(),
                2048 + i as u64
            );
        }
        assert!(batch.revoke);
        struct Replay(std::cell::RefCell<HashSet<u64>>);
        impl Metadata for Replay {
            fn directory(&self, id: u64) -> io::Result<DirectoryBlock> {
                self.0.borrow_mut().insert(id);
                match id {
                    10 => Ok(dir(&[(42, "alias", 0, 3)])),
                    20 => Ok(dir(&[(42, "new", 0, 17)])),
                    _ => panic!("读取了无关目录"),
                }
            }
            fn link_parents(&self, _: u64) -> io::Result<Vec<u64>> {
                Ok(vec![10, 20])
            }
            fn file_metadata(&self, _: u64) -> io::Result<(u64, i64)> {
                Ok((17, 99))
            }
        }
        let replay = Replay(Default::default());
        let stop = AtomicBool::new(false);
        batch
            .apply(&mut v, &mut links, &mut HashSet::new(), &stop, &replay)
            .unwrap();
        assert_eq!(replay.0.into_inner(), HashSet::from([10, 20]));
        assert_eq!(old.dirs[&10].rows[0].file_size(), Some(3));
        assert!(Arc::ptr_eq(&old.dirs[&1], &v.dirs[&1]));
        let view = View::build(vec![Arc::new(v)], &stop, |_, _, _, b| {
            Ok(Some(vec![true; b.rows.len()]))
        })
        .unwrap();
        for row in 0..2 {
            assert_eq!(view.size(rs_index_core::Hit { dir: 0, row }), Some(17))
        }
    }
    #[test]
    fn single_file_growth_uses_the_current_object_size() {
        let mut volume = Volume {
            id: [1; 16],
            root: 1,
            mount: vec![68, 58, 92],
            dirs: DirMap::from(HashMap::from([(1, Arc::new(dir(&[(42, "log", 0, 3)])))])),
        };
        let old = volume.clone();
        let mut links = HardLinks::build(&mut volume, |_| None);
        links.update(
            &mut volume,
            HashSet::from([1]),
            &HashSet::from([42]),
            |id| {
                assert_eq!(id, 42);
                Some((17, 99))
            },
        );
        assert_eq!(old.dirs[&1].rows[0].file_size(), Some(3));
        let file = volume.dirs[&1].rows[0];
        assert_eq!((file.file_size(), file.modified()), (Some(17), Some(99)));
    }
    #[test]
    fn malformed_records_never_advance_the_cursor() {
        let valid = record(2, 1, USN_REASON_FILE_CREATE);
        for (at, byte) in [(0, 0), (4, 3), (56, 255), (58, 63)] {
            let mut record = valid.clone();
            record[at] = byte;
            let mut data = 17u64.to_le_bytes().to_vec();
            data.extend(record);
            assert!(records::usn(&data, |_| panic!("无效记录不得发布")).is_err());
        }
        assert!(records::usn(&[0; 7], |_| {}).is_err());
        assert_eq!(records::usn(&15u64.to_le_bytes(), |_| {}).unwrap(), 15);
    }
}

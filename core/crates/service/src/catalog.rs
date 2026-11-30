use crate::{
    delta::{Delta, Metadata},
    hardlinks::HardLinks,
    persist::{self, PersistedVolume},
    records,
    storage::{self, Location, Source},
    telemetry,
};
use rs_index_core::{check_cancel, DirMap, DirectoryBlock, Volume};
use rs_protocol::*;
use std::{
    collections::HashSet,
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::ERROR_JOURNAL_NOT_ACTIVE;

#[derive(Clone)]
struct Slot {
    phase: Phase,
    issue: Option<ErrorCode>,
    data: Option<Arc<Volume>>,
    journal: u64,
    next: i64,
    complete: bool,
}
struct State {
    generation: u64,
    epoch: u64,
    slots: Vec<Slot>,
}
pub struct Catalog {
    pub locations: Vec<Location>,
    sources: Vec<Option<Arc<Source>>>,
    state: RwLock<State>,
    pub stop: Arc<AtomicBool>,
    db_path: Option<PathBuf>,
}
pub struct Cut {
    pub generation: u64,
    pub epoch: u64,
    pub volumes: Vec<Arc<Volume>>,
    pub incomplete: Vec<VolumeId>,
}
impl Cut {
    pub fn still_covers(&self, epoch: u64, volumes: &[Arc<Volume>]) -> bool {
        self.epoch == epoch
            && volumes
                .iter()
                .all(|v| self.volumes.iter().any(|current| current.id == v.id))
    }
}
fn initial() -> Slot {
    Slot {
        phase: Phase::Enumerating,
        issue: None,
        data: None,
        journal: 0,
        next: 0,
        complete: false,
    }
}
pub fn code(e: &io::Error) -> ErrorCode {
    if e.raw_os_error() == Some(ERROR_JOURNAL_NOT_ACTIVE as i32) {
        ErrorCode::NO_JOURNAL
    } else if e.kind() == io::ErrorKind::PermissionDenied {
        ErrorCode::ACCESS_DENIED
    } else if e.kind() == io::ErrorKind::Unsupported {
        ErrorCode::UNSUPPORTED_RECORD
    } else {
        ErrorCode::VOLUME_UNAVAILABLE
    }
}
impl Catalog {
    #[allow(dead_code)]
    pub fn start(drive: Option<&str>) -> io::Result<Arc<Self>> {
        Self::start_with_db(drive, None)
    }
    pub fn start_with_db(drive: Option<&str>, db_path: Option<PathBuf>) -> io::Result<Arc<Self>> {
        let locations = storage::discover(drive)?;
        if locations.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "没有已挂载的固定 NTFS 卷",
            ));
        }
        if locations.len() > 256 {
            return Err(io::Error::other("发现的卷数超过 v1 状态容量"));
        }
        let mut sources = Vec::new();
        let mut slots = Vec::new();
        for loc in &locations {
            let opened = Source::open(loc.clone()).and_then(|s| {
                s.journal()?;
                Ok(Arc::new(s))
            });
            match opened {
                Ok(s) => {
                    sources.push(Some(s));
                    slots.push(initial())
                }
                Err(e) => {
                    if drive.is_some() {
                        return Err(io::Error::new(
                            e.kind(),
                            format!(
                                "{} 只读打开卷或查询 USN 失败（{:?}）：{e}",
                                String::from_utf16_lossy(&loc.mount),
                                code(&e)
                            ),
                        ));
                    }
                    let mut s = initial();
                    s.phase = Phase::Offline;
                    s.issue = Some(code(&e));
                    slots.push(s);
                    sources.push(None)
                }
            }
        }
        let db = Arc::new(Self {
            locations,
            sources,
            state: RwLock::new(State {
                generation: 0,
                epoch: 0,
                slots,
            }),
            stop: Arc::new(AtomicBool::new(false)),
            db_path: db_path.clone(),
        });
        let mut cached = db_path
            .as_deref()
            .map(persist::load_all)
            .unwrap_or_default();
        for (index, source) in db.sources.iter().enumerate() {
            let initial_cache = cached.remove(&db.locations[index].id);
            if let Some(source) = source.clone() {
                let db = db.clone();
                thread::Builder::new()
                    .name(format!("ntfs-{index}"))
                    .spawn(move || worker(&db, index, &source, initial_cache))?;
            }
        }
        Ok(db)
    }
    fn set(&self, i: usize, slot: Slot, invalidate: bool) {
        let mut state = self.state.write().unwrap();
        state.slots[i] = slot;
        state.generation += 1;
        if invalidate {
            state.epoch += 1
        }
    }
    pub fn status(&self, visible: &[usize]) -> Status {
        let s = self.state.read().unwrap();
        let volumes = visible
            .iter()
            .map(|&i| {
                let v = &self.locations[i];
                let slot = &s.slots[i];
                VolumeStatus {
                    volume: v.id,
                    mount: v.mount.clone().try_into().expect("已校验的挂载点"),
                    phase: slot.phase,
                    metadata_complete: slot.complete,
                    issue: slot.issue,
                }
            })
            .collect::<Vec<_>>()
            .try_into()
            .expect("卷数量已受限");
        Status {
            generation: s.generation,
            volumes,
        }
    }
    /// 先采读取水位，再等待写入者追到该点。持续写盘不会使目标水位向后漂移。
    pub fn cut(&self, scope: &[usize], cancel: &AtomicBool) -> Result<Cut, Fault> {
        if scope.len() > 256 {
            return Err(Fault::new(ErrorCode::RESOURCE_LIMIT, "卷数超出协议容量"));
        }
        let targets: Vec<_> = scope
            .iter()
            .map(|&i| {
                self.sources[i]
                    .as_ref()
                    .map(|s| s.journal())
                    .transpose()
                    .map_err(|e| code(&e))
            })
            .collect();
        let until = Instant::now() + Duration::from_millis(1500);
        loop {
            check_cancel(cancel)?;
            {
                let state = self.state.read().unwrap();
                let (mut volumes, mut incomplete) = (Vec::new(), Vec::new());
                let mut waiting = false;
                let mut missing_code = None;
                for (&i, head) in scope.iter().zip(&targets) {
                    let slot = &state.slots[i];
                    let head = match head {
                        Ok(j) => j,
                        Err(e) => {
                            incomplete.push(self.locations[i].id);
                            missing_code = Some(*e);
                            continue;
                        }
                    };
                    if let Some(data) = &slot.data {
                        if slot.phase == Phase::Ready {
                            if let Some(j) = head {
                                if j.id != slot.journal
                                    || slot.next < j.next
                                    || slot.next < j.first.max(j.lowest_valid)
                                {
                                    waiting = true;
                                    break;
                                }
                            }
                        }
                        volumes.push(data.clone());
                        if !slot.complete {
                            incomplete.push(data.id)
                        }
                    } else {
                        missing_code = slot.issue.or(missing_code);
                        incomplete.push(self.locations[i].id)
                    }
                }
                if !waiting {
                    if volumes.is_empty() && !scope.is_empty() {
                        return Err(Fault::new(
                            missing_code.unwrap_or(ErrorCode::INDEX_NOT_READY),
                            "索引尚未就绪，请查询状态后重试",
                        ));
                    }
                    return Ok(Cut {
                        generation: state.generation,
                        epoch: state.epoch,
                        volumes,
                        incomplete,
                    });
                }
            }
            if Instant::now() >= until {
                return Err(Fault::new(ErrorCode::INDEX_NOT_READY, "正在追平 USN 日志"));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    /// 将当前内存中所有已就绪卷的快照与 USN 游标原子写入 `.db`。
    pub fn save_snapshot(&self) {
        let Some(path) = self.db_path.as_deref() else {
            return;
        };
        let snapshots: Vec<PersistedVolume> = {
            let state = self.state.read().unwrap();
            state
                .slots
                .iter()
                .filter_map(|slot| {
                    let vol = slot.data.as_ref()?;
                    if slot.journal == 0 {
                        return None;
                    }
                    Some(PersistedVolume::from_live(vol, slot.journal, slot.next))
                })
                .collect()
        };
        if let Err(e) = persist::save_all(path, snapshots) {
            tracing::error!(path = %path.display(), error = %e, "写入索引缓存失败");
        }
        let _ = telemetry::global().save_to_file(&telemetry::default_telemetry_path());
    }
    #[cfg(feature = "integration-fixture")]
    pub fn fixture(location: Location, volume: Volume) -> Arc<Self> {
        let slot = Slot {
            phase: Phase::Ready,
            issue: None,
            data: Some(Arc::new(volume)),
            journal: 0,
            next: 0,
            complete: true,
        };
        Arc::new(Self {
            locations: vec![location],
            sources: vec![None],
            state: RwLock::new(State {
                generation: 1,
                epoch: 1,
                slots: vec![slot],
            }),
            stop: Arc::new(AtomicBool::new(false)),
            db_path: None,
        })
    }
}
pub(crate) fn refresh(
    mut read: impl FnMut(u64) -> io::Result<DirectoryBlock>,
    vol: &mut Volume,
    mut todo: Vec<u64>,
    blocked: &mut HashSet<u64>,
    stop: &AtomicBool,
) -> io::Result<HashSet<u64>> {
    let mut visited = HashSet::new();
    while let Some(id) = todo.pop() {
        if stop.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !visited.insert(id) {
            continue;
        }
        match read(id) {
            Ok(block) => {
                for item in &block.rows {
                    if item.directory()
                        && !item.reparse()
                        && !vol.dirs.contains_key(&item.frn)
                        && !visited.contains(&item.frn)
                    {
                        todo.push(item.frn)
                    }
                }
                blocked.remove(&id);
                vol.dirs.insert(id, Arc::new(block));
            }
            Err(e) if storage::inaccessible(&e) && id != vol.root => {
                vol.dirs.remove(&id);
                if e.kind() == io::ErrorKind::NotFound {
                    blocked.remove(&id);
                } else {
                    blocked.insert(id);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(visited)
}
fn run(s: &Source, db: &Catalog, i: usize, cached: Option<PersistedVolume>) -> io::Result<()> {
    let mark = s.journal()?;
    let mut blocked = HashSet::new();
    let (mut vol, mut cursor, resumed) = if let Some(saved) = cached.filter(|c| {
        c.id == s.location.id
            && c.root == s.location.root
            && c.journal_id == mark.id
            && c.next_usn >= mark.first.max(mark.lowest_valid)
            && c.next_usn <= mark.next
    }) {
        match saved.into_volume(s.location.mount.clone()) {
            Ok((v, _jid, next_usn)) => {
                let mount_str = String::from_utf16_lossy(&s.location.mount);
                tracing::info!(
                    volume = %mount_str,
                    dirs = v.dirs.len(),
                    next_usn,
                    "命中 .db 缓存，开始 USN 增量续传"
                );
                telemetry::global().update_volume(&mount_str, |m| {
                    m.resumed_from_db = true;
                    m.phase = "CatchingUp".to_owned();
                    m.dir_count = v.dirs.len();
                });
                (v, next_usn, true)
            }
            Err(_) => {
                let v = Volume {
                    id: s.location.id,
                    mount: s.location.mount.clone(),
                    root: s.location.root,
                    dirs: DirMap::new(),
                };
                (v, mark.next, false)
            }
        }
    } else {
        let v = Volume {
            id: s.location.id,
            mount: s.location.mount.clone(),
            root: s.location.root,
            dirs: DirMap::new(),
        };
        (v, mark.next, false)
    };

    if resumed {
        // 命中 .db 缓存后毫秒级发布可读快照，前端立刻出首屏，后台继续追平 USN
        db.set(
            i,
            Slot {
                phase: Phase::CatchingUp,
                issue: None,
                data: Some(Arc::new(vol.clone())),
                journal: mark.id,
                next: cursor,
                complete: false,
            },
            false,
        );
    } else {
        let mount_str = String::from_utf16_lossy(&s.location.mount);
        db.set(i, initial(), true);
        let t_enum = Instant::now();
        let dir_ids = s.mft(|| db.stop.load(Ordering::Relaxed))?;
        let enum_ms = t_enum.elapsed().as_millis() as u64;
        tracing::info!(
            volume = %mount_str,
            mft_dirs = dir_ids.len(),
            elapsed_ms = enum_ms,
            "MFT 枚举完成，开始目录水合"
        );
        telemetry::global().update_volume(&mount_str, |m| {
            m.phase = "Hydrating".to_owned();
            m.enumerate_ms = enum_ms;
        });
        let mut loading = initial();
        loading.phase = Phase::Hydrating;
        db.set(i, loading, false);
        let t_hydrate = Instant::now();
        let mut todo: Vec<u64> = dir_ids.into_iter().collect();
        let mut visited = HashSet::new();
        let mut last_publish = Instant::now();
        let mut published_once = false;
        let mut dirs_since_publish = 0usize;
        while let Some(id) = todo.pop() {
            if db.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if !visited.insert(id) {
                continue;
            }
            match s.directory(id) {
                Ok(block) => {
                    for item in &block.rows {
                        if item.directory()
                            && !item.reparse()
                            && !vol.dirs.contains_key(&item.frn)
                            && !visited.contains(&item.frn)
                        {
                            todo.push(item.frn);
                        }
                    }
                    blocked.remove(&id);
                    vol.dirs.insert(id, Arc::new(block));
                    dirs_since_publish += 1;
                }
                Err(e) if storage::inaccessible(&e) && id != vol.root => {
                    vol.dirs.remove(&id);
                    if e.kind() == io::ErrorKind::NotFound {
                        blocked.remove(&id);
                    } else {
                        blocked.insert(id);
                    }
                }
                Err(e) => return Err(e),
            }
            // 自适应节流增量发布：首次 250ms 快速出首屏，后续满 500ms 且新增 ≥256 目录块才发布；
            // 配合 64 分片 DirMap，每次发布仅 O(64) 指针复制，同时避免频繁刷新 generation。
            let should_publish = if !published_once {
                !vol.dirs.is_empty() && last_publish.elapsed() >= Duration::from_millis(250)
            } else {
                dirs_since_publish >= 256 && last_publish.elapsed() >= Duration::from_millis(500)
            };
            if should_publish {
                db.set(
                    i,
                    Slot {
                        phase: Phase::Hydrating,
                        issue: None,
                        data: Some(Arc::new(vol.clone())),
                        journal: mark.id,
                        next: cursor,
                        complete: false,
                    },
                    false,
                );
                published_once = true;
                dirs_since_publish = 0;
                last_publish = Instant::now();
            }
        }
        let hydrate_ms = t_hydrate.elapsed().as_millis() as u64;
        telemetry::global().update_volume(&mount_str, |m| {
            m.hydrate_ms = hydrate_ms;
            m.dir_count = vol.dirs.len();
        });
        tracing::info!(
            volume = %mount_str,
            dirs = vol.dirs.len(),
            elapsed_ms = hydrate_ms,
            "目录水合完成，进入 USN 追平"
        );
    }

    let mut links = HardLinks::build(&mut vol, |id| s.file_metadata(id).ok());
    let mut working = Arc::new(vol);
    let mount_str = String::from_utf16_lossy(&s.location.mount);
    let mut last_saved = Instant::now();
    let mut last_telemetry_flush = Instant::now();
    let t_catchup = Instant::now();
    let mut first = true;
    let mut retry_at = Instant::now() + Duration::from_secs(60);
    let mut retry_offset = 0usize;
    let mut buf = vec![0u8; 1024 * 1024];
    db.set(
        i,
        Slot {
            phase: Phase::CatchingUp,
            issue: None,
            data: Some(working.clone()),
            journal: mark.id,
            next: cursor,
            complete: false,
        },
        false,
    );
    while !db.stop.load(Ordering::Relaxed) {
        let head = s.journal()?;
        if head.id != mark.id || cursor < head.first.max(head.lowest_valid) || cursor > head.next {
            return Err(io::Error::other("USN 日志世代或范围已改变"));
        }
        let backlog = head.next.saturating_sub(cursor);
        let t_batch = Instant::now();
        let mut delta = Delta::default();
        if Instant::now() >= retry_at {
            let mut ids: Vec<_> = blocked.iter().copied().collect();
            ids.sort_unstable();
            if !ids.is_empty() {
                let count = ids.len().min(16);
                for n in 0..count {
                    delta.dirs.insert(ids[(retry_offset + n) % ids.len()]);
                }
                retry_offset = (retry_offset + count) % ids.len();
            }
            delta.retry_missing(&links);
            retry_at = Instant::now() + Duration::from_secs(60);
        }
        while cursor < head.next {
            if db.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let next = s.changes(mark.id, cursor, &mut buf, |r| delta.observe(r, &links))?;
            if next <= cursor {
                return Err(records::invalid());
            }
            cursor = next;
        }
        let revoke = delta.revoke;
        let changed_state = !delta.dirs.is_empty();
        if changed_state {
            delta.apply(
                Arc::make_mut(&mut working),
                &mut links,
                &mut blocked,
                &db.stop,
                s,
            )?;
        }
        let batch_ms = t_batch.elapsed().as_millis() as u64;
        if first || changed_state || db.state.read().unwrap().slots[i].next != cursor {
            db.set(
                i,
                Slot {
                    phase: Phase::Ready,
                    issue: None,
                    data: Some(working.clone()),
                    journal: mark.id,
                    next: cursor,
                    complete: blocked.is_empty() && links.complete(),
                },
                revoke,
            );
            telemetry::global().update_volume(&mount_str, |m| {
                m.phase = "Ready".to_owned();
                m.dir_count = working.dirs.len();
                m.usn_backlog = backlog;
                m.last_usn_batch_ms = batch_ms;
                m.usn_batches_total += 1;
                m.last_error = None;
                if first {
                    m.catchup_ms = t_catchup.elapsed().as_millis() as u64;
                }
            });
            if first {
                tracing::info!(
                    volume = %mount_str,
                    dirs = working.dirs.len(),
                    catchup_ms = t_catchup.elapsed().as_millis() as u64,
                    "卷索引已就绪"
                );
                db.save_snapshot();
                last_saved = Instant::now();
                last_telemetry_flush = Instant::now();
            } else if changed_state && last_saved.elapsed() >= Duration::from_secs(60) {
                db.save_snapshot();
                last_saved = Instant::now();
                last_telemetry_flush = Instant::now();
            }
            first = false;
        } else if last_telemetry_flush.elapsed() >= Duration::from_secs(15) {
            let _ = telemetry::global().save_to_file(&telemetry::default_telemetry_path());
            last_telemetry_flush = Instant::now();
        }
        thread::sleep(Duration::from_millis(200))
    }
    Ok(())
}
fn worker(db: &Catalog, i: usize, s: &Source, mut initial_cache: Option<PersistedVolume>) {
    storage::background_priority();
    while !db.stop.load(Ordering::Relaxed) {
        if let Err(e) = run(s, db, i, initial_cache.take()) {
            if db.stop.load(Ordering::Relaxed) {
                break;
            }
            let mut slot = initial();
            let permanent = matches!(
                code(&e),
                ErrorCode::NO_JOURNAL | ErrorCode::UNSUPPORTED_RECORD
            );
            slot.phase = if permanent {
                Phase::Offline
            } else {
                Phase::Rebuilding
            };
            slot.issue = Some(code(&e));
            db.set(i, slot, true);
            let mount_str = String::from_utf16_lossy(&s.location.mount);
            tracing::error!(volume = %mount_str, permanent, error = %e, "卷索引工作线程异常");
            telemetry::global().update_volume(&mount_str, |m| {
                m.phase = if permanent { "Offline" } else { "Rebuilding" }.to_owned();
                m.last_error = Some(e.to_string());
            });
            if permanent {
                return;
            }
            thread::sleep(Duration::from_secs(1));
        }
    }
}

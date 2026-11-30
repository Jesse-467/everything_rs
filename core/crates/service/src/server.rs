use crate::{
    catalog::{code, Catalog},
    security, storage, telemetry,
};
use rs_index_core::{check_cancel, Hit, QueryResult, View};
use rs_protocol::*;
use std::{
    collections::HashMap,
    io,
    os::windows::io::AsRawHandle,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    net::windows::named_pipe::NamedPipeServer,
    sync::{mpsc, Semaphore},
};

fn denied() -> Fault {
    Fault::new(ErrorCode::ACCESS_DENIED, "客户端身份或目录权限无效")
}
fn expired() -> Fault {
    Fault::new(ErrorCode::SNAPSHOT_EXPIRED, "快照已过期，请重新搜索")
}
fn io_fault(e: io::Error) -> Fault {
    if e.kind() == io::ErrorKind::Interrupted {
        return Fault::new(ErrorCode::CANCELLED, "目录核对已取消");
    }
    Fault::new(code(&e), "无法核对目录可见性")
}
const TTL: Duration = Duration::from_millis(SNAPSHOT_IDLE_MS as u64);
struct Snapshot {
    result: Arc<QueryResult>,
    scope: Vec<usize>,
    epoch: u64,
    used: Instant,
}
struct CachedView {
    generation: u64,
    epoch: u64,
    scope: Vec<usize>,
    view: Arc<View>,
}
#[derive(Default)]
struct Session {
    snaps: HashMap<SnapshotId, Snapshot>,
    running: HashMap<u64, Arc<AtomicBool>>,
    cache: Option<CachedView>,
}
impl Session {
    fn sweep(&mut self) {
        self.snaps.retain(|_, v| v.used.elapsed() < TTL);
    }
}
struct Disconnect(Arc<Mutex<Session>>);
impl Drop for Disconnect {
    fn drop(&mut self) {
        let mut s = self.0.lock().unwrap();
        for t in s.running.values() {
            t.store(true, Ordering::Release)
        }
        s.snaps.clear();
        s.cache = None;
    }
}
fn scope(db: &Catalog, volumes: &[VolumeId]) -> Vec<usize> {
    db.locations
        .iter()
        .enumerate()
        .filter(|(_, v)| (volumes.is_empty() || volumes.contains(&v.id)) && v.mount_visible())
        .map(|(i, _)| i)
        .collect()
}
fn search(
    db: &Catalog,
    session: &Mutex<Session>,
    query: Search,
    cancel: &AtomicBool,
    token: &security::Token,
) -> Result<Response, Fault> {
    let scope = token
        .run(|| scope(db, &query.volumes))
        .map_err(|_| denied())?;
    let cut = db.cut(&scope, cancel)?;
    let cached = session
        .lock()
        .unwrap()
        .cache
        .as_ref()
        .filter(|c| c.scope == scope && c.epoch == cut.epoch)
        .map(|c| (c.generation, c.view.clone()));
    let view = if let Some((_, view)) = cached.as_ref().filter(|(g, _)| *g == cut.generation) {
        telemetry::global().record_view_cache(true);
        view.clone()
    } else {
        telemetry::global().record_view_cache(false);
        let locations: Vec<_> = cut
            .volumes
            .iter()
            .map(|v| db.locations.iter().find(|loc| loc.id == v.id).unwrap())
            .collect();
        let view = Arc::new(
            token
                .run(|| {
                    View::build_reusing(
                        cut.volumes,
                        cancel,
                        cached.as_ref().map(|(_, v)| v.as_ref()),
                        |vi, frn, path, block| {
                            let t_vis = Instant::now();
                            let res = storage::visibility(path, locations[vi], frn, block, cancel)
                                .map_err(io_fault);
                            telemetry::global().record_visibility_enum(t_vis.elapsed());
                            res
                        },
                    )
                })
                .map_err(|_| denied())??,
        );
        session.lock().unwrap().cache = Some(CachedView {
            generation: cut.generation,
            epoch: cut.epoch,
            scope: scope.clone(),
            view: view.clone(),
        });
        view
    };
    let result = Arc::new(rs_index_core::search(view, &query, cancel)?);
    if !db
        .cut(&scope, cancel)?
        .still_covers(cut.epoch, &result.view.volumes)
    {
        return Err(Fault::new(
            ErrorCode::INDEX_NOT_READY,
            "目录权限或名称已改变，请重试",
        ));
    }
    let total = result.hits.len() as u64;
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|_| Fault::new(ErrorCode::INTERNAL, "无法分配快照标识"))?;
    let mut state = session.lock().unwrap();
    check_cancel(cancel)?;
    state.sweep();
    if state.snaps.len() >= 2 {
        if let Some(old) = state
            .snaps
            .iter()
            .min_by_key(|(_, s)| s.used)
            .map(|(k, _)| *k)
        {
            state.snaps.remove(&old);
        }
    }
    state.snaps.insert(
        id,
        Snapshot {
            scope,
            result,
            epoch: cut.epoch,
            used: Instant::now(),
        },
    );
    Ok(Response::SearchReady(SearchReady {
        snapshot: id,
        generation: cut.generation,
        total,
        incomplete_volumes: cut
            .incomplete
            .try_into()
            .map_err(|_| Fault::new(ErrorCode::RESOURCE_LIMIT, "卷数量超限"))?,
    }))
}
fn page(
    db: &Catalog,
    session: &Mutex<Session>,
    req: FetchPage,
    cancel: &AtomicBool,
    token: &security::Token,
) -> Result<Response, Fault> {
    let (result, scope, epoch) = {
        let mut state = session.lock().unwrap();
        state.sweep();
        let s = state.snaps.get_mut(&req.snapshot).ok_or_else(expired)?;
        s.used = Instant::now();
        (s.result.clone(), s.scope.clone(), s.epoch)
    };
    if !db
        .cut(&scope, cancel)?
        .still_covers(epoch, &result.view.volumes)
    {
        return Err(expired());
    }
    let mut checked: HashMap<u32, Vec<bool>> = HashMap::new();
    let response = token
        .run(|| {
            crate::fetch_page(&req, result.hits.len() as u64, |i| {
                check_cancel(cancel)?;
                let mut hit = Some(result.hits[i as usize]);
                while let Some(Hit { dir, row }) = hit {
                    let branch = &result.view.dirs[dir as usize];
                    if let std::collections::hash_map::Entry::Vacant(v) = checked.entry(dir) {
                        let vol = &result.view.volumes[branch.volume];
                        let loc = db.locations.iter().find(|l| l.id == vol.id).unwrap();
                        let mask = storage::visibility(
                            &result.view.parent_path(dir as usize),
                            loc,
                            branch.frn,
                            &branch.block,
                            cancel,
                        )
                        .map_err(io_fault)?
                        .ok_or_else(expired)?;
                        v.insert(mask);
                    }
                    if !checked[&dir][row as usize] {
                        return Err(expired());
                    }
                    hit = branch.parent_link();
                }
                result.row(i)
            })
        })
        .map_err(|_| denied())??;
    if !db
        .cut(&scope, cancel)?
        .still_covers(epoch, &result.view.volumes)
    {
        return Err(expired());
    }
    Ok(Response::Page(response))
}

async fn connection(
    mut pipe: NamedPipeServer,
    db: Arc<Catalog>,
    workers: Arc<Semaphore>,
) -> io::Result<()> {
    let raw = pipe.as_raw_handle() as usize;
    let (id, first) =
        tokio::time::timeout(Duration::from_secs(10), async_wire::read_request(&mut pipe))
            .await??;
    let welcome = match first {
        Request::Hello { min, max } => crate::negotiate(min, max),
        _ => Err(Fault::new(ErrorCode::BAD_REQUEST, "第一帧必须是 Hello")),
    };
    let token = welcome.and_then(|w| security::token(raw).map(|t| (w, t)).map_err(|_| denied()));
    let (welcome, token) = match token {
        Ok(x) => x,
        Err(f) => {
            async_wire::write_response(&mut pipe, id, &Response::Error(f)).await?;
            return Ok(());
        }
    };
    async_wire::write_response(&mut pipe, id, &Response::Welcome(welcome)).await?;
    let identity = token.key;
    let mut last = id;
    let session = Arc::new(Mutex::new(Session::default()));
    let _cleanup = Disconnect(session.clone());
    let (mut r, mut w) = tokio::io::split(pipe);
    let (tx, mut rx) = mpsc::channel::<(u64, Response)>(32);
    let mut writer = tokio::spawn(async move {
        while let Some((id, resp)) = rx.recv().await {
            async_wire::write_response(&mut w, id, &resp).await?
        }
        Ok::<_, io::Error>(())
    });
    let weak = Arc::downgrade(&session);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(TTL).await;
            let Some(s) = weak.upgrade() else { break };
            let mut s = s.lock().unwrap();
            s.sweep();
            if s.snaps.is_empty() && s.running.is_empty() {
                s.cache = None;
            }
        }
    });
    loop {
        let incoming =
            tokio::select! {res=async_wire::read_request(&mut r)=>res, _=&mut writer=>break};
        let (id, req) = match incoming {
            Ok(v) => v,
            Err(_) => break,
        };
        if id <= last {
            break;
        }
        last = id;
        let token = match security::token(raw) {
            Ok(t) if t.key == identity => Arc::new(t),
            _ => {
                let _ = tx.send((id, Response::Error(denied()))).await;
                break;
            }
        };
        let fast = match req.validate() {
            Err(f) => Some(Response::Error(f)),
            Ok(()) => match &req {
                Request::Cancel { target } => {
                    if let Some(c) = session.lock().unwrap().running.get(target) {
                        c.store(true, Ordering::Release)
                    }
                    Some(Response::Ack)
                }
                Request::Release { snapshot } => {
                    session.lock().unwrap().snaps.remove(snapshot);
                    Some(Response::Ack)
                }
                Request::Hello { .. } => Some(Response::Error(Fault::new(
                    ErrorCode::BAD_REQUEST,
                    "连接已握手",
                ))),
                _ => None,
            },
        };
        if let Some(resp) = fast {
            if tx.send((id, resp)).await.is_err() {
                break;
            }
            continue;
        }
        let permit = if session.lock().unwrap().running.len() < 4 {
            workers.clone().try_acquire_owned().ok()
        } else {
            None
        };
        let Some(permit) = permit else {
            if tx
                .send((id, Response::Error(Fault::new(ErrorCode::BUSY, "查询繁忙"))))
                .await
                .is_err()
            {
                break;
            }
            continue;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        session.lock().unwrap().running.insert(id, cancel.clone());
        let (session, db, token, tx) = (session.clone(), db.clone(), token.clone(), tx.clone());
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let resp = match req {
                Request::Search(q) => {
                    let t_search = Instant::now();
                    let res = search(&db, &session, q, &cancel, &token);
                    let cancelled = matches!(&res, Err(f) if f.code == ErrorCode::CANCELLED);
                    telemetry::global().record_search(t_search.elapsed(), res.is_ok(), cancelled);
                    res
                }
                Request::FetchPage(p) => page(&db, &session, p, &cancel, &token),
                Request::Status => token
                    .run(|| Response::Status(db.status(&scope(&db, &[]))))
                    .map_err(|_| denied()),
                _ => unreachable!(),
            };
            session.lock().unwrap().running.remove(&id);
            let _ = tx.blocking_send((id, resp.unwrap_or_else(Response::Error)));
        });
    }
    Ok(())
}

pub(crate) async fn serve(
    name: &str,
    db: Arc<Catalog>,
    fixture: bool,
    stop: impl std::future::Future<Output = ()>,
) -> io::Result<()> {
    let mut next = security::listener(name, true, fixture)?;
    if !fixture {
        tracing::info!(pipe = name, "命名管道服务已开始监听");
    }
    let clients = Arc::new(Semaphore::new(32));
    let workers = Arc::new(Semaphore::new(8));
    tokio::pin!(stop);
    let mut sessions = tokio::task::JoinSet::new();
    loop {
        tokio::select! {_= &mut stop=>break, connected=next.connect()=>connected?, _=sessions.join_next(),if !sessions.is_empty()=>continue}
        let connected = std::mem::replace(&mut next, security::listener(name, false, fixture)?);
        if let Ok(permit) = clients.clone().try_acquire_owned() {
            let db = db.clone();
            let workers = workers.clone();
            sessions.spawn(async move {
                let _permit = permit;
                let _ = connection(connected, db, workers).await;
            });
        }
    }
    sessions.shutdown().await;
    db.stop.store(true, Ordering::Release);
    Ok(())
}
pub(crate) fn run_with_stop(
    drive: Option<&str>,
    db_path: Option<std::path::PathBuf>,
    stop: impl std::future::Future<Output = ()>,
) -> io::Result<()> {
    let db = Catalog::start_with_db(drive, db_path)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let result = rt.block_on(serve(PIPE_NAME, db.clone(), false, stop));
    db.stop.store(true, Ordering::Release);
    db.save_snapshot();
    rt.shutdown_timeout(Duration::from_millis(150));
    result
}

pub fn console(drive: Option<&str>) -> io::Result<()> {
    console_with_db(drive, None)
}

pub fn console_with_db(
    drive: Option<&str>,
    db_path: Option<std::path::PathBuf>,
) -> io::Result<()> {
    run_with_stop(drive, db_path, async {
        let _ = tokio::signal::ctrl_c().await;
    })
}

use crate::{protocol::*, windows_pipe};
use std::{collections::HashMap, sync::mpsc as sync, thread, time::Duration};
use tokio::{io::split, net::windows::named_pipe::NamedPipeClient, sync::mpsc};

type Reply = Result<Response, Fault>;
type Sender = sync::SyncSender<Reply>;
struct Command {
    id: RequestId,
    req: Request,
    reply: Sender,
}
#[derive(Clone)]
pub struct PipeClient {
    commands: mpsc::Sender<Command>,
}
/// 已入队的搜索。GUI 可以在等待结果前通过原请求编号发送取消。
pub struct PendingSearch(sync::Receiver<Reply>);
impl PendingSearch {
    pub fn wait(self) -> Result<SearchReady, Fault> {
        match self.0.recv().map_err(unavailable)?? {
            Response::SearchReady(ready) => Ok(ready),
            _ => Err(wrong()),
        }
    }
}
fn unavailable(e: impl std::fmt::Display) -> Fault {
    Fault::new(
        ErrorCode::VOLUME_UNAVAILABLE,
        &format!("本机管道连接失败：{e}"),
    )
}
fn wrong() -> Fault {
    Fault::new(ErrorCode::BAD_REQUEST, "响应类型与请求不符")
}
impl PipeClient {
    pub fn connect() -> Result<Self, Fault> {
        Self::start(PIPE_NAME.to_owned(), None)
    }
    /// 供显式启动的联调进程使用，固定进程编号，仍然只接受本机端点。
    pub fn for_local_process(name: &str, pid: u32) -> Result<Self, Fault> {
        Self::start(name.to_owned(), Some(pid))
    }
    fn start(name: String, pid: Option<u32>) -> Result<Self, Fault> {
        let (commands, rx) = mpsc::channel(128);
        thread::Builder::new()
            .name("rs-sdk-pipe".into())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(actor(name, pid, rx))
                }
            })
            .map_err(unavailable)?;
        let client = Self { commands };
        client.hello(1)?;
        Ok(client)
    }
    fn submit(&self, id: RequestId, req: Request) -> Result<sync::Receiver<Reply>, Fault> {
        if id == 0 {
            return Err(Fault::new(ErrorCode::BAD_REQUEST, "请求编号须非零"));
        }
        req.validate()?;
        let (tx, rx) = sync::sync_channel(1);
        self.commands
            .try_send(Command { id, req, reply: tx })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => {
                    Fault::new(ErrorCode::BUSY, "客户端请求队列已满")
                }
                mpsc::error::TrySendError::Closed(_) => unavailable("客户端已关闭"),
            })?;
        Ok(rx)
    }
    fn call(&self, id: RequestId, req: Request) -> Reply {
        self.submit(id, req)?.recv().map_err(unavailable)?
    }
    pub fn hello(&self, id: RequestId) -> Result<Welcome, Fault> {
        match self.call(
            id,
            Request::Hello {
                min: VERSION,
                max: VERSION,
            },
        )? {
            Response::Welcome(v) => Ok(v),
            _ => Err(wrong()),
        }
    }
    pub fn search(&self, id: RequestId, q: Search) -> Result<SearchReady, Fault> {
        self.start_search(id, q)?.wait()
    }
    pub fn start_search(&self, id: RequestId, q: Search) -> Result<PendingSearch, Fault> {
        self.submit(id, Request::Search(q)).map(PendingSearch)
    }
    pub fn fetch_page(&self, id: RequestId, p: FetchPage) -> Result<Page, Fault> {
        let (s, o) = (p.snapshot, p.offset);
        match self.call(id, Request::FetchPage(p))? {
            Response::Page(v) if v.snapshot == s && v.offset == o => Ok(v),
            _ => Err(wrong()),
        }
    }
    pub fn cancel(&self, id: RequestId, target: RequestId) -> Result<(), Fault> {
        match self.call(id, Request::Cancel { target })? {
            Response::Ack => Ok(()),
            _ => Err(wrong()),
        }
    }
    pub fn release(&self, id: RequestId, snapshot: SnapshotId) -> Result<(), Fault> {
        match self.call(id, Request::Release { snapshot })? {
            Response::Ack => Ok(()),
            _ => Err(wrong()),
        }
    }
    pub fn status(&self, id: RequestId) -> Result<Status, Fault> {
        match self.call(id, Request::Status)? {
            Response::Status(v) => Ok(v),
            _ => Err(wrong()),
        }
    }
}
async fn handshake(name: &str, pid: Option<u32>) -> Result<(NamedPipeClient, Welcome), Fault> {
    let mut pipe = loop {
        match windows_pipe::open(name, pid) {
            Ok(p) => break p,
            Err(e) if e.raw_os_error() == Some(231) => {
                tokio::time::sleep(Duration::from_millis(30)).await
            }
            Err(e) => return Err(unavailable(e)),
        }
    };
    async_wire::write_request(
        &mut pipe,
        1,
        &Request::Hello {
            min: VERSION,
            max: VERSION,
        },
    )
    .await
    .map_err(unavailable)?;
    match async_wire::read_response(&mut pipe)
        .await
        .map_err(unavailable)?
    {
        (1, Response::Welcome(w)) if w.version == VERSION => Ok((pipe, w)),
        (1, Response::Error(f)) => Err(f),
        _ => Err(wrong()),
    }
}
async fn actor(name: String, pid: Option<u32>, mut cmds: mpsc::Receiver<Command>) {
    while let Some(first) = cmds.recv().await {
        let connected = tokio::time::timeout(Duration::from_secs(4), handshake(&name, pid))
            .await
            .unwrap_or_else(|_| Err(unavailable("握手超时")));
        let (pipe, welcome) = match connected {
            Ok(c) => c,
            Err(f) => {
                let _ = first.reply.send(Err(f));
                continue;
            }
        };
        let (mut reader, mut writer) = split(pipe);
        let (tx, mut replies) = mpsc::channel(32);
        let reader_task = tokio::spawn(async move {
            loop {
                let item = async_wire::read_response(&mut reader).await;
                let end = item.is_err();
                if tx.send(item).await.is_err() || end {
                    break;
                }
            }
        });
        let mut pending: HashMap<u64, (u64, Sender)> = HashMap::new();
        let mut external = HashMap::new();
        let mut next = 2u64;
        let mut initial = Some(first);
        let failure = loop {
            let cmd = if let Some(c) = initial.take() {
                Some(c)
            } else {
                tokio::select! {
                    cmd=cmds.recv()=>cmd,
                    value = replies.recv() => {
                        match value {
                            Some(Ok((id, response))) => {
                                let Some((external_id, sender)) = pending.remove(&id) else { break wrong() };
                                external.remove(&external_id);
                                let reply = match response { Response::Error(fault) => Err(fault), value => Ok(value) };
                                let _ = sender.send(reply);
                                continue;
                            }
                            Some(Err(error)) => break unavailable(error),
                            None => break unavailable("连接已结束"),
                        }
                    }
                }
            };
            let Some(mut cmd) = cmd else {
                break unavailable("客户端已关闭");
            };
            if let Request::Hello { .. } = cmd.req {
                let _ = cmd.reply.send(Ok(Response::Welcome(welcome.clone())));
                continue;
            }
            if external.contains_key(&cmd.id) {
                let _ = cmd
                    .reply
                    .send(Err(Fault::new(ErrorCode::BAD_REQUEST, "请求编号正在使用")));
                continue;
            }
            if let Request::Cancel { target } = &mut cmd.req {
                let Some(wire) = external.get(target) else {
                    let _ = cmd.reply.send(Ok(Response::Ack));
                    continue;
                };
                *target = *wire;
            }
            let id = next;
            let Some(n) = next.checked_add(1) else {
                let _ = cmd.reply.send(Err(unavailable("连接编号耗尽")));
                break unavailable("重连");
            };
            next = n;
            external.insert(cmd.id, id);
            pending.insert(id, (cmd.id, cmd.reply));
            if let Err(e) = async_wire::write_request(&mut writer, id, &cmd.req).await {
                break unavailable(e);
            }
        };
        reader_task.abort();
        for (_, (_, tx)) in pending {
            let _ = tx.send(Err(failure.clone()));
        }
    }
}

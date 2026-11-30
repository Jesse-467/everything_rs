//! Windows 命名管道客户端（\\.\pipe\RsIndex.v1），经由 rs-sdk::PipeClient 与 rs-service 通信。
//!
//! 特性：
//! - 惰性连接与断线自动重连：GUI 启动时即使后端服务未开启也不会崩溃；
//! - 复用同一条长连接：rs_sdk::PipeClient 内部为 Clone 的异步管道 Actor，支持并发 Cancel；
//! - 全程以普通用户权限（asInvoker）运行，服务端负责只读 NTFS 索引与权限裁剪。

use std::sync::Mutex;

use rs_protocol::{
    ErrorCode, Fault, FetchPage, Page, RequestId, Search, SearchReady, SnapshotId, Status,
    Welcome,
};

use crate::client::SearchClient;

pub struct PipeSearchClient {
    #[cfg(windows)]
    inner: Mutex<Option<rs_sdk::PipeClient>>,
    #[cfg(not(windows))]
    _unsupported: Mutex<()>,
}

impl PipeSearchClient {
    pub fn default_pipe() -> Self {
        Self {
            #[cfg(windows)]
            inner: Mutex::new(None),
            #[cfg(not(windows))]
            _unsupported: Mutex::new(()),
        }
    }

    #[cfg(windows)]
    fn get_or_connect(&self) -> Result<rs_sdk::PipeClient, Fault> {
        // 先尝试复用已有连接（立即释放锁，避免阻塞并发 Cancel）
        if let Some(existing) = self.inner.lock().unwrap().clone() {
            return Ok(existing);
        }

        match rs_sdk::PipeClient::connect() {
            Ok(client) => {
                *self.inner.lock().unwrap() = Some(client.clone());
                Ok(client)
            }
            Err(_) => Err(Fault::new(
                ErrorCode::VOLUME_UNAVAILABLE,
                "搜索服务未连接",
            )),
        }
    }

    #[cfg(windows)]
    fn map_fault(&self, fault: Fault) -> Fault {
        if fault.code == ErrorCode::VOLUME_UNAVAILABLE {
            *self.inner.lock().unwrap() = None;
            return Fault::new(ErrorCode::VOLUME_UNAVAILABLE, "搜索服务未连接");
        }
        fault
    }
}

impl SearchClient for PipeSearchClient {
    fn backend_label(&self) -> &'static str {
        "NamedPipe (实盘)"
    }

    fn hello(&self, request_id: RequestId) -> Result<Welcome, Fault> {
        #[cfg(windows)]
        {
            let client = self.get_or_connect()?;
            client.hello(request_id).map_err(|f| self.map_fault(f))
        }
        #[cfg(not(windows))]
        {
            let _ = request_id;
            Err(Fault::new(
                ErrorCode::VOLUME_UNAVAILABLE,
                "命名管道客户端仅支持 Windows",
            ))
        }
    }

    fn search(&self, request_id: RequestId, query: Search) -> Result<SearchReady, Fault> {
        #[cfg(windows)]
        {
            let client = self.get_or_connect()?;
            client
                .search(request_id, query)
                .map_err(|f| self.map_fault(f))
        }
        #[cfg(not(windows))]
        {
            let _ = (request_id, query);
            Err(Fault::new(
                ErrorCode::VOLUME_UNAVAILABLE,
                "命名管道客户端仅支持 Windows",
            ))
        }
    }

    fn fetch_page(&self, request_id: RequestId, req: FetchPage) -> Result<Page, Fault> {
        #[cfg(windows)]
        {
            let client = self.get_or_connect()?;
            client
                .fetch_page(request_id, req)
                .map_err(|f| self.map_fault(f))
        }
        #[cfg(not(windows))]
        {
            let _ = (request_id, req);
            Err(Fault::new(
                ErrorCode::VOLUME_UNAVAILABLE,
                "命名管道客户端仅支持 Windows",
            ))
        }
    }

    fn release(&self, request_id: RequestId, snapshot: SnapshotId) -> Result<(), Fault> {
        #[cfg(windows)]
        {
            let Some(client) = self.inner.lock().unwrap().clone() else {
                return Ok(());
            };
            client
                .release(request_id, snapshot)
                .map_err(|f| self.map_fault(f))
        }
        #[cfg(not(windows))]
        {
            let _ = (request_id, snapshot);
            Ok(())
        }
    }

    fn cancel(&self, request_id: RequestId, target: RequestId) -> Result<(), Fault> {
        #[cfg(windows)]
        {
            // 仅在已有活跃连接时发送取消，绝不在未连接时阻塞触发重连握手
            let Some(client) = self.inner.lock().unwrap().clone() else {
                return Ok(());
            };
            client
                .cancel(request_id, target)
                .map_err(|f| self.map_fault(f))
        }
        #[cfg(not(windows))]
        {
            let _ = (request_id, target);
            Ok(())
        }
    }

    fn status(&self, request_id: RequestId) -> Result<Status, Fault> {
        #[cfg(windows)]
        {
            let client = self.get_or_connect()?;
            client.status(request_id).map_err(|f| self.map_fault(f))
        }
        #[cfg(not(windows))]
        {
            let _ = request_id;
            Err(Fault::new(
                ErrorCode::VOLUME_UNAVAILABLE,
                "命名管道客户端仅支持 Windows",
            ))
        }
    }
}
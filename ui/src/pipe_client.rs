//! 第 4 阶段联调预留：Windows 命名管道客户端（\\.\pipe\RsIndex.v1）。
//!
//! 联调接入方式：
//! 1. 使用 `std::fs::OpenOptions::new().read(true).write(true).open(&self.pipe_name)`
//!    或 Windows Named Pipe 异步句柄建立连接；
//! 2. 使用 `rs_protocol::wire::{write_request, read_response}` 收发帧；
//! 3. 在 `main.rs` 中将 `MockSearchClient` 替换为 `PipeSearchClient::new(rs_protocol::PIPE_NAME)`。

use rs_protocol::{
    ErrorCode, Fault, FetchPage, Page, RequestId, Search, SearchReady, SnapshotId, Status,
    Welcome, PIPE_NAME,
};

use crate::client::SearchClient;

#[allow(dead_code)]
pub struct PipeSearchClient {
    pipe_name: String,
}

#[allow(dead_code)]
impl PipeSearchClient {
    pub fn new(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
        }
    }

    pub fn default_pipe() -> Self {
        Self::new(PIPE_NAME)
    }

    fn not_ready(&self) -> Fault {
        Fault::new(
            ErrorCode::INDEX_NOT_READY,
            &format!(
                "PipeSearchClient ({}) 尚未启用，将在第 4 阶段与后端服务联调接入",
                self.pipe_name
            ),
        )
    }
}

impl SearchClient for PipeSearchClient {
    fn backend_label(&self) -> &'static str {
        "NamedPipe (v1)"
    }

    fn hello(&self, _request_id: RequestId) -> Result<Welcome, Fault> {
        Err(self.not_ready())
    }

    fn search(&self, _request_id: RequestId, _query: Search) -> Result<SearchReady, Fault> {
        Err(self.not_ready())
    }

    fn fetch_page(&self, _request_id: RequestId, _req: FetchPage) -> Result<Page, Fault> {
        Err(self.not_ready())
    }

    fn release(&self, _request_id: RequestId, _snapshot: SnapshotId) -> Result<(), Fault> {
        Ok(())
    }

    fn cancel(&self, _request_id: RequestId, _target: RequestId) -> Result<(), Fault> {
        Ok(())
    }

    fn status(&self, _request_id: RequestId) -> Result<Status, Fault> {
        Err(self.not_ready())
    }
}
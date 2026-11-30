//! 客户端帧读写。调用方提供已验证服务端身份的管道或用于联调的内存流。
#![deny(unsafe_code)]

#[cfg(windows)]
mod client;
#[cfg(windows)]
pub use client::{PendingSearch, PipeClient};
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_pipe;

use protocol::{wire, Request, RequestId, Response};
pub use rs_protocol as protocol;
use std::io::{self, Read, Write};

/// 一个连接共用一个写入者。请求编号用于关联可能乱序到达的响应。
pub struct RequestWriter<W> {
    stream: W,
    next: Option<RequestId>,
}

impl<W: Write> RequestWriter<W> {
    pub fn new(stream: W) -> Self {
        Self {
            stream,
            next: Some(1),
        }
    }

    pub fn send(&mut self, request: &Request) -> io::Result<RequestId> {
        request
            .validate()
            .map_err(|fault| io::Error::new(io::ErrorKind::InvalidInput, fault.message))?;
        let id = self
            .next
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "writer closed"))?;
        // 半帧写入失败会破坏消息边界，完整写入后才允许发送下一个请求。
        wire::write_request(&mut self.stream, id, request)?;
        self.stream.flush()?;
        self.next = id.checked_add(1);
        Ok(id)
    }

    pub fn into_inner(self) -> W {
        self.stream
    }
}

/// GUI 读线程按返回的编号将响应交给相应的请求。
pub fn receive(stream: &mut impl Read) -> io::Result<(RequestId, Response)> {
    wire::read_response(stream)
}

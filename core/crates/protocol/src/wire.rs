//! 字节流分帧。每个连接由一个写入者依次发送完整帧。
use super::{Request, RequestId, Response};
use serde::{de::DeserializeOwned, Serialize};
use std::io::{self, Read, Write};

pub const MAGIC: [u8; 4] = *b"RSIP";
pub const HEADER_BYTES: usize = 16;
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    pub payload_bytes: u32,
    pub request_id: RequestId,
}

fn invalid(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

/// 计算真实编码长度，供服务端在分配输出缓冲前确定一页能装下多少行。
pub fn encoded_size<T: Serialize>(value: &T) -> io::Result<usize> {
    postcard::serialize_with_flavor(value, postcard::ser_flavors::Size::default()).map_err(invalid)
}

impl FrameHeader {
    pub fn decode(bytes: [u8; HEADER_BYTES], max_payload: usize) -> io::Result<Self> {
        if bytes[..4] != MAGIC {
            return Err(invalid("incorrect frame magic"));
        }
        let mut length = [0; 4];
        let mut id = [0; 8];
        length.copy_from_slice(&bytes[4..8]);
        id.copy_from_slice(&bytes[8..]);
        let payload_bytes = u32::from_le_bytes(length);
        let request_id = u64::from_le_bytes(id);
        if payload_bytes == 0 || payload_bytes as usize > max_payload || request_id == 0 {
            return Err(invalid("invalid payload length or request ID"));
        }
        Ok(Self {
            payload_bytes,
            request_id,
        })
    }

    pub fn encode(self) -> [u8; HEADER_BYTES] {
        let mut bytes = [0; HEADER_BYTES];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&self.payload_bytes.to_le_bytes());
        bytes[8..].copy_from_slice(&self.request_id.to_le_bytes());
        bytes
    }
}

fn read_frame<T: DeserializeOwned>(r: &mut impl Read, limit: usize) -> io::Result<(RequestId, T)> {
    let mut header = [0; HEADER_BYTES];
    r.read_exact(&mut header)?;
    let header = FrameHeader::decode(header, limit)?;
    let mut bytes = vec![0; header.payload_bytes as usize];
    r.read_exact(&mut bytes)?;
    let (payload, tail) = postcard::take_from_bytes::<T>(&bytes).map_err(invalid)?;
    if !tail.is_empty() {
        return Err(invalid("trailing payload bytes"));
    }
    Ok((header.request_id, payload))
}

fn write_frame<T: Serialize>(
    w: &mut impl Write,
    id: RequestId,
    value: &T,
    limit: usize,
) -> io::Result<()> {
    if id == 0 {
        return Err(invalid("request ID must be nonzero"));
    }
    let size = encoded_size(value)?;
    if size == 0 || size > limit {
        return Err(invalid("payload length out of range"));
    }
    let mut buffer = vec![0; size];
    let bytes = postcard::to_slice(value, &mut buffer).map_err(invalid)?;
    let header = FrameHeader {
        payload_bytes: bytes.len() as u32,
        request_id: id,
    };
    w.write_all(&header.encode())?;
    w.write_all(bytes)
}

/// 读取单帧请求。服务端执行前还须调用请求的结构校验。
pub fn read_request(r: &mut impl Read) -> io::Result<(RequestId, Request)> {
    read_frame(r, MAX_REQUEST_BYTES)
}

pub fn read_response(r: &mut impl Read) -> io::Result<(RequestId, Response)> {
    read_frame(r, MAX_RESPONSE_BYTES)
}

pub fn write_request(w: &mut impl Write, id: RequestId, value: &Request) -> io::Result<()> {
    write_frame(w, id, value, MAX_REQUEST_BYTES)
}

pub fn write_response(w: &mut impl Write, id: RequestId, value: &Response) -> io::Result<()> {
    write_frame(w, id, value, MAX_RESPONSE_BYTES)
}

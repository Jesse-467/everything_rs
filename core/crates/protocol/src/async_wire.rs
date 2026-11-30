//! Windows 重叠管道使用的异步分帧器，复用 v1 的帧头、上限和写入格式。
use crate::{wire, Request, RequestId, Response};
use serde::de::DeserializeOwned;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

async fn read<T: DeserializeOwned>(
    r: &mut (impl AsyncRead + Unpin),
    max: usize,
) -> io::Result<(RequestId, T)> {
    let mut header = [0; wire::HEADER_BYTES];
    r.read_exact(&mut header).await?;
    let h = wire::FrameHeader::decode(header, max)?;
    let mut data = vec![0; h.payload_bytes as usize];
    r.read_exact(&mut data).await?;
    let (v, rest) = postcard::take_from_bytes(&data).map_err(io::Error::other)?;
    if !rest.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "帧含多余字节"));
    }
    Ok((h.request_id, v))
}
pub async fn read_request(r: &mut (impl AsyncRead + Unpin)) -> io::Result<(RequestId, Request)> {
    read(r, wire::MAX_REQUEST_BYTES).await
}
pub async fn read_response(r: &mut (impl AsyncRead + Unpin)) -> io::Result<(RequestId, Response)> {
    read(r, wire::MAX_RESPONSE_BYTES).await
}
pub async fn write_request(
    w: &mut (impl AsyncWrite + Unpin),
    id: RequestId,
    value: &Request,
) -> io::Result<()> {
    let mut frame = Vec::new();
    wire::write_request(&mut frame, id, value)?;
    w.write_all(&frame).await
}
pub async fn write_response(
    w: &mut (impl AsyncWrite + Unpin),
    id: RequestId,
    value: &Response,
) -> io::Result<()> {
    let mut frame = Vec::new();
    wire::write_response(&mut frame, id, value)?;
    w.write_all(&frame).await
}

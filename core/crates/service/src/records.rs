//! 解析驱动返回的变长记录。所有字段从小端字节读取。
use std::io;

pub fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "NTFS 记录长度或字段无效")
}
pub fn field<const N: usize>(s: &[u8], pos: usize) -> io::Result<[u8; N]> {
    s.get(pos..pos.checked_add(N).ok_or_else(invalid)?)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(invalid)
}
pub fn dword(s: &[u8], p: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(field(s, p)?))
}
#[derive(Clone, Copy)]
pub struct Event {
    pub frn: u64,
    pub parent: u64,
    pub reason: u32,
    pub attrs: u32,
}
pub fn usn(s: &[u8], mut visit: impl FnMut(Event)) -> io::Result<u64> {
    let cursor = u64::from_le_bytes(field(s, 0)?);
    let mut pos = 8;
    while pos < s.len() {
        let head = &s[pos..];
        let n = dword(head, 0)? as usize;
        let record = head.get(..n).ok_or_else(invalid)?;
        if u16::from_le_bytes(field(record, 4)?) != 2 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "USN 记录主版本不受支持",
            ));
        }
        let name_len = u16::from_le_bytes(field(record, 56)?) as usize;
        let start = u16::from_le_bytes(field(record, 58)?) as usize;
        if start < 60
            || !start.is_multiple_of(2)
            || !name_len.is_multiple_of(2)
            || start + name_len > n
        {
            return Err(invalid());
        }
        visit(Event {
            frn: u64::from_le_bytes(field(record, 8)?),
            parent: u64::from_le_bytes(field(record, 16)?),
            reason: dword(record, 40)?,
            attrs: dword(record, 52)?,
        });
        pos += n;
    }
    Ok(cursor)
}

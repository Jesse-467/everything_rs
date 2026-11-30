//! 只读 NTFS 适配层。原始卷句柄私有，只公开三个只读控制操作。
use crate::records::{self, dword, field, invalid, Event};
use rs_index_core::{DirectoryBlock, JournalState};
use rs_protocol::VolumeId;
use std::{
    collections::HashSet,
    ffi::c_void,
    io,
    mem::{offset_of, size_of},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{Ioctl::*, IO::DeviceIoControl},
};

const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
fn nz(s: &[u16]) -> Vec<u16> {
    s.iter().copied().chain([0]).collect()
}
fn terminated(b: &[u16]) -> &[u16] {
    &b[..b.iter().position(|x| *x == 0).unwrap_or(b.len())]
}
fn ok(b: i32) -> io::Result<()> {
    if b == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn own(h: HANDLE) -> io::Result<OwnedHandle> {
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(h) })
    }
}
fn open(path: &[u16], access: u32, flags: u32) -> io::Result<OwnedHandle> {
    let s = nz(path);
    own(unsafe {
        CreateFileW(
            s.as_ptr(),
            access,
            SHARE,
            ptr::null(),
            OPEN_EXISTING,
            flags,
            ptr::null_mut(),
        )
    })
}
fn extended(path: &[u16]) -> Vec<u16> {
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    if path.starts_with(&prefix) {
        path.to_vec()
    } else {
        [prefix, path.to_vec()].concat()
    }
}
fn identity(h: &OwnedHandle) -> io::Result<(u32, u64, u32)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    ok(unsafe { GetFileInformationByHandle(h.as_raw_handle(), &mut info) })?;
    Ok((
        info.dwVolumeSerialNumber,
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        info.dwFileAttributes,
    ))
}
fn path_identity(path: &[u16]) -> io::Result<(u32, u64, u32)> {
    identity(&open(
        &extended(path),
        FILE_READ_ATTRIBUTES,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )?)
}
pub fn inaccessible(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(2 | 3 | 5 | 32 | 33 | 303 | 1168 | 1920)
    )
}
#[derive(Clone)]
pub struct Location {
    pub id: VolumeId,
    pub mount: Vec<u16>,
    pub root: u64,
    pub serial: u32,
    device: Vec<u16>,
}
impl Location {
    fn directory_flags(&self, path: &[u16]) -> u32 {
        // 只有操作系统发现的卷挂载入口可跟随。普通目录项与测试目录始终打开重解析点自身。
        if path == self.mount && !self.device.is_empty() {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
        }
    }
    pub fn mount_visible(&self) -> bool {
        open(
            &extended(&self.mount),
            FILE_READ_ATTRIBUTES,
            self.directory_flags(&self.mount),
        )
        .and_then(|h| identity(&h))
        .is_ok_and(|(serial, id, attrs)| {
            serial == self.serial && id == self.root && attrs & FILE_ATTRIBUTE_DIRECTORY != 0
        })
    }
}
#[cfg(feature = "integration-fixture")]
pub fn fixture_location(mount: Vec<u16>) -> io::Result<Location> {
    let (serial, root, _) = path_identity(&mount)?;
    Ok(Location {
        id: [0x74; 16],
        mount,
        root,
        serial,
        device: Vec::new(),
    })
}
fn describe(root: &[u16], mount: &[u16]) -> io::Result<Location> {
    let rootz = nz(root);
    if unsafe { GetDriveTypeW(rootz.as_ptr()) } != DRIVE_FIXED {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "目标不是固定卷"));
    }
    let mut fs = [0u16; 32];
    ok(unsafe {
        GetVolumeInformationW(
            rootz.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            fs.as_mut_ptr(),
            32,
        )
    })?;
    if !String::from_utf16_lossy(terminated(&fs)).eq_ignore_ascii_case("NTFS") {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "目标不是 NTFS"));
    }
    let mut guid = [0u16; 64];
    ok(unsafe { GetVolumeNameForVolumeMountPointW(rootz.as_ptr(), guid.as_mut_ptr(), 64) })?;
    let text = String::from_utf16_lossy(terminated(&guid));
    let hex = text
        .split_once('{')
        .and_then(|(_, s)| s.split_once('}'))
        .map(|(s, _)| s.replace('-', ""))
        .ok_or_else(invalid)?;
    if hex.len() != 32 || !hex.is_ascii() {
        return Err(invalid());
    }
    let mut id = [0; 16];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| invalid())?
    }
    let device = text.trim_end_matches('\\').encode_utf16().collect();
    let (serial, root, _) = path_identity(terminated(&guid))?;
    Ok(Location {
        id,
        mount: mount.to_vec(),
        root,
        serial,
        device,
    })
}
fn mounts(guid: &[u16]) -> io::Result<Vec<Vec<u16>>> {
    let g = nz(guid);
    let mut buf = vec![0u16; 256];
    let mut n = 0;
    loop {
        if unsafe {
            GetVolumePathNamesForVolumeNameW(g.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, &mut n)
        } != 0
        {
            break;
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(ERROR_MORE_DATA as i32) || n as usize <= buf.len() {
            return Err(e);
        }
        buf.resize(n as usize, 0);
    }
    let mut paths: Vec<_> = buf
        .split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(<[u16]>::to_vec)
        .collect();
    paths.sort_by_key(|s| s.len());
    Ok(paths)
}
pub fn discover(drive: Option<&str>) -> io::Result<Vec<Location>> {
    if let Some(drive) = drive {
        let s = drive.trim_end_matches('\\').as_bytes();
        if s.len() != 2 || !s[0].is_ascii_alphabetic() || s[1] != b':' {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--volume 需要盘符，如 D:\\",
            ));
        }
        let root: Vec<u16> = format!("{}:\\", char::from(s[0].to_ascii_uppercase()))
            .encode_utf16()
            .collect();
        return describe(&root, &root).map(|v| vec![v]);
    }
    struct VolumeSearch(HANDLE);
    impl Drop for VolumeSearch {
        fn drop(&mut self) {
            unsafe {
                FindVolumeClose(self.0);
            }
        }
    }
    let mut buf = [0u16; 96];
    let h = unsafe { FindFirstVolumeW(buf.as_mut_ptr(), 96) };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let h = VolumeSearch(h);
    let mut all = Vec::new();
    loop {
        let guid = terminated(&buf);
        if let Ok(paths) = mounts(guid) {
            if let Some(mount) = paths.first() {
                if let Ok(v) = describe(mount, mount) {
                    all.push(v)
                }
            }
        }
        if unsafe { FindNextVolumeW(h.0, buf.as_mut_ptr(), 96) } == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(e);
        }
    }
    all.sort_by_key(|v| v.id);
    all.dedup_by_key(|v| v.id);
    Ok(all)
}
#[repr(align(8))]
struct Aligned([u8; 65536]);
fn read_directory(
    h: &OwnedHandle,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<DirectoryBlock> {
    let mut out = DirectoryBlock::default();
    let mut buf = Box::new(Aligned([0; 65536]));
    loop {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        buf.0.fill(0);
        if unsafe {
            GetFileInformationByHandleEx(
                h.as_raw_handle(),
                FileIdBothDirectoryInfo,
                buf.0.as_mut_ptr().cast(),
                65536,
            )
        } == 0
        {
            let e = io::Error::last_os_error();
            if matches!(e.raw_os_error(), Some(18 | 38)) {
                return Ok(out);
            }
            return Err(e);
        }
        let mut data = buf.0.as_slice();
        loop {
            let next = dword(data, 0)? as usize;
            let rec = if next == 0 {
                data
            } else {
                data.get(..next).ok_or_else(invalid)?
            };
            let len = dword(rec, offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength))? as usize;
            let start = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            if len == 0 || len > 510 || !len.is_multiple_of(2) {
                return Err(invalid());
            }
            let bytes = rec.get(start..start + len).ok_or_else(invalid)?;
            let name: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            if name != [46]
                && name != [46, 46]
                && !name.iter().any(|c| matches!(c, 0 | 47 | 92 | 58))
            {
                let frn =
                    u64::from_le_bytes(field(rec, offset_of!(FILE_ID_BOTH_DIR_INFO, FileId))?);
                let attrs = dword(rec, offset_of!(FILE_ID_BOTH_DIR_INFO, FileAttributes))?;
                let size =
                    i64::from_le_bytes(field(rec, offset_of!(FILE_ID_BOTH_DIR_INFO, EndOfFile))?);
                let modified = i64::from_le_bytes(field(
                    rec,
                    offset_of!(FILE_ID_BOTH_DIR_INFO, LastWriteTime),
                )?);
                out.push(frn, &name, attrs, u64::try_from(size).ok(), Some(modified))
                    .map_err(|_| invalid())?;
            }
            if next == 0 {
                break;
            }
            data = data.get(next..).ok_or_else(invalid)?;
        }
    }
}
pub fn directory_at(
    path: &[u16],
    location: &Location,
    frn: u64,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<DirectoryBlock> {
    let h = open(
        &extended(path),
        GENERIC_READ,
        location.directory_flags(path),
    )?;
    let (v, id, attr) = identity(&h)?;
    if v != location.serial
        || id != frn
        || attr & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || attr & FILE_ATTRIBUTE_DIRECTORY == 0
    {
        return Err(io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32));
    }
    read_directory(&h, cancel)
}
pub fn visibility(
    path: &[u16],
    location: &Location,
    frn: u64,
    block: &DirectoryBlock,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<Option<Vec<bool>>> {
    let live = match directory_at(path, location, frn, Some(cancel)) {
        Ok(b) => b,
        Err(e) if inaccessible(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let keys: HashSet<_> = live
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            (
                r.frn,
                r.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT),
                live.name(i),
            )
        })
        .collect();
    Ok(Some(
        block
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                keys.contains(&(
                    r.frn,
                    r.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT),
                    block.name(i),
                ))
            })
            .collect(),
    ))
}
pub struct Source {
    pub location: Location,
    handle: OwnedHandle,
}
#[repr(u32)]
enum ReadControl {
    Query = FSCTL_QUERY_USN_JOURNAL,
    Enumerate = FSCTL_ENUM_USN_DATA,
    Changes = FSCTL_READ_USN_JOURNAL,
}
/// 仅降低当前索引线程的资源调度优先级，线程退出时由系统回收。
pub fn background_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    };
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}
impl Source {
    pub fn open(location: Location) -> io::Result<Self> {
        let handle = open(&location.device, GENERIC_READ, 0)?;
        Ok(Self { location, handle })
    }
    fn ioctl<I>(
        &self,
        code: ReadControl,
        input: Option<&I>,
        out: *mut c_void,
        len: u32,
    ) -> io::Result<usize> {
        let mut got = 0;
        let (p, n) = input.map_or((ptr::null(), 0), |v| {
            ((v as *const I).cast(), size_of::<I>() as u32)
        });
        ok(unsafe {
            DeviceIoControl(
                self.handle.as_raw_handle(),
                code as u32,
                p,
                n,
                out,
                len,
                &mut got,
                ptr::null_mut(),
            )
        })?;
        if got > len {
            return Err(invalid());
        }
        Ok(got as usize)
    }
    pub fn journal(&self) -> io::Result<JournalState> {
        let mut j = USN_JOURNAL_DATA_V0::default();
        let n = self.ioctl::<()>(
            ReadControl::Query,
            None,
            (&mut j as *mut USN_JOURNAL_DATA_V0).cast(),
            size_of_val(&j) as u32,
        )?;
        if n < size_of_val(&j) {
            return Err(invalid());
        }
        Ok(JournalState {
            id: j.UsnJournalID,
            first: j.FirstUsn,
            lowest_valid: j.LowestValidUsn,
            next: j.NextUsn,
        })
    }
    pub fn mft(&self, mut cancelled: impl FnMut() -> bool) -> io::Result<HashSet<u64>> {
        let mut input = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: 0,
            LowUsn: 0,
            HighUsn: i64::MAX,
        };
        let mut buf = vec![0u8; 1024 * 1024];
        let mut dirs = HashSet::from([self.location.root]);
        while !cancelled() {
            let n = match self.ioctl(
                ReadControl::Enumerate,
                Some(&input),
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            ) {
                Err(e) if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => return Ok(dirs),
                other => other?,
            };
            let next = records::usn(&buf[..n], |r| {
                if r.attrs & FILE_ATTRIBUTE_DIRECTORY != 0
                    && r.attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0
                {
                    dirs.insert(r.frn);
                }
            })?;
            if next <= input.StartFileReferenceNumber {
                return Err(invalid());
            }
            input.StartFileReferenceNumber = next;
        }
        Err(io::Error::new(io::ErrorKind::Interrupted, "扫描已取消"))
    }
    pub fn changes(
        &self,
        id: u64,
        start: i64,
        buf: &mut [u8],
        mut visit: impl FnMut(Event),
    ) -> io::Result<i64> {
        let req = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: start,
            UsnJournalID: id,
            ReasonMask: u32::MAX,
            ..Default::default()
        };
        let n = self.ioctl(
            ReadControl::Changes,
            Some(&req),
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )?;
        let next = i64::try_from(records::usn(&buf[..n], &mut visit)?).map_err(|_| invalid())?;
        if next < start || (next == start && n > 8) {
            return Err(invalid());
        }
        Ok(next)
    }
    fn by_id(&self, frn: u64, access: u32) -> io::Result<OwnedHandle> {
        let desc = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: frn as i64 },
        };
        own(unsafe {
            OpenFileById(
                self.handle.as_raw_handle(),
                &desc,
                access,
                SHARE,
                ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        })
    }
}
impl crate::delta::Metadata for Source {
    fn directory(&self, frn: u64) -> io::Result<DirectoryBlock> {
        read_directory(&self.by_id(frn, GENERIC_READ)?, None)
    }
    fn file_metadata(&self, frn: u64) -> io::Result<(u64, i64)> {
        let h = self.by_id(frn, FILE_READ_ATTRIBUTES)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        ok(unsafe { GetFileInformationByHandle(h.as_raw_handle(), &mut info) })?;
        let t = info.ftLastWriteTime;
        Ok((
            (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) as i64,
        ))
    }
    /// 硬链接事件可能只带一个名称，按对象重新枚举当前所有链接的父目录。
    fn link_parents(&self, frn: u64) -> io::Result<Vec<u64>> {
        let file = match self.by_id(frn, FILE_READ_ATTRIBUTES) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other?,
        };
        let mut path = vec![0u16; 32768];
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                VOLUME_NAME_GUID | FILE_NAME_NORMALIZED,
            )
        };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len as usize >= path.len() {
            return Err(invalid());
        }
        let mut buffer = vec![0u16; 32768];
        let mut n = buffer.len() as u32;
        struct Find(HANDLE);
        impl Drop for Find {
            fn drop(&mut self) {
                unsafe {
                    FindClose(self.0);
                }
            }
        }
        let raw = unsafe { FindFirstFileNameW(path.as_ptr(), 0, &mut n, buffer.as_mut_ptr()) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let search = Find(raw);
        let mut parents = HashSet::new();
        loop {
            let name = terminated(&buffer);
            if name.first() != Some(&92) {
                return Err(invalid());
            }
            let last = name.iter().rposition(|&c| c == 92).ok_or_else(invalid)?;
            let mut parent = self.location.device.clone();
            parent.extend_from_slice(&name[..last.max(1)]);
            let (serial, id, attrs) = path_identity(&parent)?;
            if serial != self.location.serial || attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
                return Err(invalid());
            }
            parents.insert(id);
            n = buffer.len() as u32;
            if unsafe { FindNextFileNameW(search.0, &mut n, buffer.as_mut_ptr()) } == 0 {
                let e = io::Error::last_os_error();
                if matches!(e.raw_os_error(), Some(18 | 38)) {
                    break;
                }
                return Err(e);
            }
        }
        Ok(parents.into_iter().collect())
    }
}

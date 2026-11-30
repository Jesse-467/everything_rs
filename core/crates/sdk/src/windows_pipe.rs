//! 仅对本机管道申请收发权限，在发送握手前验证服务端身份。
use std::{
    fs::OpenOptions,
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, IntoRawHandle},
    },
    ptr,
};
use tokio::net::windows::named_pipe::NamedPipeClient;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION,
    },
    Storage::FileSystem::{FILE_FLAG_OVERLAPPED, SECURITY_IMPERSONATION, SECURITY_SQOS_PRESENT},
    System::Pipes::GetNamedPipeServerProcessId,
};

pub fn open(name: &str, pid: Option<u32>) -> io::Result<NamedPipeClient> {
    let tail = name
        .strip_prefix(r"\\.\pipe\")
        .filter(|s| !s.is_empty() && !s.contains(['\\', '/', '\0']));
    if tail.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "仅允许本机管道",
        ));
    }
    let file = OpenOptions::new()
        .access_mode(0x0012_0083)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IMPERSONATION)
        .open(name)?;
    let handle = file.as_raw_handle();
    unsafe {
        let trusted = if let Some(expected) = pid {
            let mut actual = 0;
            if GetNamedPipeServerProcessId(handle, &mut actual) == 0 {
                return Err(io::Error::last_os_error());
            }
            actual == expected
        } else {
            let (mut owner, mut descriptor) = (ptr::null_mut(), ptr::null_mut());
            let e = GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            );
            if e != 0 {
                return Err(io::Error::from_raw_os_error(e as i32));
            }
            let ok = !owner.is_null()
                && (IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
                    || IsWellKnownSid(owner, WinLocalSystemSid) != 0);
            LocalFree(descriptor);
            ok
        };
        if !trusted {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "管道所有者或服务进程不匹配",
            ));
        }
        NamedPipeClient::from_raw_handle(file.into_raw_handle())
    }
}

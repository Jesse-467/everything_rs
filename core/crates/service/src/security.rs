//! 仅在同步作用域内模拟客户端。返回线程池之前必须成功恢复线程令牌。
use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    System::{
        Pipes::ImpersonateNamedPipeClient,
        Threading::{GetCurrentThread, OpenThreadToken, SetThreadToken},
    },
};

const CONSOLE_SDDL: &str = "O:BAD:P(A;;GA;;;BA)(A;;GA;;;SY)(A;;0x00120083;;;IU)";
pub fn listener(name: &str, first: bool, fixture: bool) -> io::Result<NamedPipeServer> {
    let sddl = if fixture {
        "D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;0x00120083;;;IU)"
    } else {
        CONSOLE_SDDL
    };
    let text: Vec<_> = sddl.encode_utf16().chain([0]).collect();
    let mut d = ptr::null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut d,
            ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: d,
            bInheritHandle: 0,
        };
        let res = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
            );
        LocalFree(d);
        res
    }
}
struct Revert;
impl Drop for Revert {
    fn drop(&mut self) {
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort()
        }
    }
}
pub struct Token {
    handle: OwnedHandle,
    pub key: [i64; 2],
}
fn luid(x: LUID) -> i64 {
    (i64::from(x.HighPart) << 32) | i64::from(x.LowPart)
}
pub fn token(pipe: usize) -> io::Result<Token> {
    unsafe {
        if ImpersonateNamedPipeClient(pipe as HANDLE) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _guard = Revert;
        let mut raw = ptr::null_mut();
        if OpenThreadToken(
            GetCurrentThread(),
            TOKEN_QUERY | TOKEN_IMPERSONATE,
            1,
            &mut raw,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        let mut stat = TOKEN_STATISTICS::default();
        let mut n = 0;
        if GetTokenInformation(
            raw,
            TokenStatistics,
            (&mut stat as *mut TOKEN_STATISTICS).cast(),
            size_of::<TOKEN_STATISTICS>() as u32,
            &mut n,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if stat.ImpersonationLevel < SecurityImpersonation {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "客户端模拟级别不足",
            ));
        }
        // 每次管道模拟可生成新的 TokenId。同一登录令牌的修改标识在权限改变前保持稳定。
        Ok(Token {
            handle,
            key: [luid(stat.AuthenticationId), luid(stat.ModifiedId)],
        })
    }
}
impl Token {
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> io::Result<T> {
        if unsafe { SetThreadToken(ptr::null(), self.handle.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _guard = Revert;
        Ok(work())
    }
}

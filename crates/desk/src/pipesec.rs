//! Who may open the daemon's named pipe, whether a client runs as this process's user, and whether a pipe belongs to the user its name carries.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetKernelObjectSecurity, GetSecurityDescriptorOwner, GetTokenInformation, LookupAccountNameW,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, RevertToSelf, SECURITY_ATTRIBUTES,
    SECURITY_DESCRIPTOR_RELATIVE, SECURITY_MAX_SID_SIZE, SID_NAME_USE, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::System::Pipes::ImpersonateNamedPipeClient;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
};
use windows::core::{BOOL, HSTRING, PWSTR};

use crate::server::pipe_sddl;

const ADMINISTRATORS: &str = "S-1-5-32-544";
const OWNER_WORDS: usize = (size_of::<SECURITY_DESCRIPTOR_RELATIVE>()
    + SECURITY_MAX_SID_SIZE as usize)
    .div_ceil(size_of::<u64>());
const TOKEN_USER_WORDS: usize =
    (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<u64>());

/// The security descriptor every instance of the daemon's pipe carries.
pub struct Security {
    descriptor: PSECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

// SAFETY: the descriptor is a LocalAlloc block this value alone owns and only reads after it is built.
unsafe impl Send for Security {}
// SAFETY: as above; no method writes through the pointers.
unsafe impl Sync for Security {}

impl Security {
    /// Owned by this process's user; admits SYSTEM, that user, and `group`, an account name or SID string, when set.
    pub fn new(group: Option<&str>) -> Result<Self, String> {
        let group = group.map(sid_of).transpose()?;
        let own = own_sid()?;
        Self::from_sddl(&format!("O:{own}{}", pipe_sddl(own, group.as_deref())))
    }

    /// The `SECURITY_ATTRIBUTES` to create a pipe instance with, valid while `self` lives.
    pub fn attributes(&self) -> *mut c_void {
        (&raw const self.attributes).cast_mut().cast()
    }

    fn from_sddl(sddl: &str) -> Result<Self, String> {
        let sddl = HSTRING::from(sddl);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is a NUL-terminated string that outlives the call; `descriptor` receives a LocalAlloc block.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &raw mut descriptor,
                None,
            )
        }
        .map_err(|e| format!("pipe security {sddl}: {e}"))?;
        Ok(Self {
            descriptor,
            attributes: SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: false.into(),
            },
        })
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: `descriptor` came from ConvertStringSecurityDescriptorToSecurityDescriptorW and is freed once.
        unsafe { LocalFree(Some(HLOCAL(self.descriptor.0))) };
    }
}

/// Whether the client at the far end of `pipe`, a server handle, runs as this process's user.
pub fn client_is_owner(pipe: HANDLE) -> bool {
    client_user(pipe).is_ok_and(|user| own_sid().is_ok_and(|own| user == own))
}

pub fn check_server(pipe: HANDLE, owner: Option<&str>) -> Result<(), String> {
    let owner = match owner {
        Some(owner) => owner,
        None => own_sid()?,
    };
    let found = owner_of(pipe)?;
    if admits(&found, owner, own_sid()?) {
        Ok(())
    } else {
        Err(format!("the pipe belongs to {found}, not to {owner}"))
    }
}

pub fn own_sid() -> Result<&'static str, String> {
    static OWN: OnceLock<Result<String, String>> = OnceLock::new();
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    OWN.get_or_init(|| user_of(unsafe { GetCurrentProcess() }))
        .as_deref()
        .map_err(Clone::clone)
}

/// The SID string of `account`, an account name or a SID string.
pub fn sid_of(account: &str) -> Result<String, String> {
    if account.starts_with("S-1-") {
        let mut sid = PSID::default();
        // SAFETY: the string outlives the call; `sid` receives a LocalAlloc block freed in `sid_string`.
        unsafe { ConvertStringSidToSidW(&HSTRING::from(account), &raw mut sid) }
            .map_err(|e| format!("socket_group {account}: not a SID: {e}"))?;
        return sid_string(sid, true);
    }
    let name = HSTRING::from(account);
    let (mut sid_len, mut domain_len, mut use_) = (0u32, 0u32, SID_NAME_USE::default());
    // SAFETY: a first call with no buffers only reports their sizes.
    let _ = unsafe {
        LookupAccountNameW(
            None,
            &name,
            None,
            &raw mut sid_len,
            None,
            &raw mut domain_len,
            &raw mut use_,
        )
    };
    if sid_len == 0 {
        return Err(format!("socket_group {account}: no such account"));
    }
    let mut sid = vec![0u8; sid_len as usize];
    let mut domain = vec![0u16; domain_len.max(1) as usize];
    // SAFETY: both buffers are as large as the first call reported.
    unsafe {
        LookupAccountNameW(
            None,
            &name,
            Some(PSID(sid.as_mut_ptr().cast())),
            &raw mut sid_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &raw mut domain_len,
            &raw mut use_,
        )
    }
    .map_err(|e| format!("socket_group {account}: {e}"))?;
    sid_string(PSID(sid.as_mut_ptr().cast()), false)
}

fn admits(found: &str, owner: &str, own: &str) -> bool {
    found == owner || (found == ADMINISTRATORS && owner == own)
}

fn owner_of(pipe: HANDLE) -> Result<String, String> {
    let mut buf = [0u64; OWNER_WORDS];
    let descriptor = PSECURITY_DESCRIPTOR(buf.as_mut_ptr().cast());
    let mut len = 0;
    // SAFETY: `pipe` is a live handle opened for reading, which includes READ_CONTROL; `descriptor` points to `buf`, `size_of_val(&buf)` bytes.
    unsafe {
        GetKernelObjectSecurity(
            pipe,
            OWNER_SECURITY_INFORMATION.0,
            Some(descriptor),
            size_of_val(&buf) as u32,
            &raw mut len,
        )
    }
    .map_err(|e| format!("read the pipe's owner: {e}"))?;
    let (mut sid, mut defaulted) = (PSID::default(), BOOL::default());
    // SAFETY: `descriptor` holds the self-relative descriptor just read; `sid` points into it.
    unsafe { GetSecurityDescriptorOwner(descriptor, &raw mut sid, &raw mut defaulted) }
        .map_err(|e| format!("read the pipe's owner: {e}"))?;
    sid_string(sid, false)
}

fn client_user(pipe: HANDLE) -> Result<String, String> {
    // SAFETY: `pipe` is a live server handle of a connected pipe; this thread reverts below before it does anything else.
    unsafe { ImpersonateNamedPipeClient(pipe) }
        .map_err(|e| format!("impersonate the pipe's client: {e}"))?;
    let mut token = HANDLE::default();
    // SAFETY: the pseudo handle of this thread needs no closing; `token_user` closes `token`.
    let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &raw mut token) };
    // SAFETY: RevertToSelf ends the impersonation this thread began above.
    if unsafe { RevertToSelf() }.is_err() {
        std::process::abort();
    }
    opened.map_err(|e| format!("open the client's token: {e}"))?;
    token_user(token)
}

fn user_of(process: HANDLE) -> Result<String, String> {
    let mut token = HANDLE::default();
    // SAFETY: `process` is a live process handle; `token_user` closes `token`.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) }
        .map_err(|e| format!("open the process token: {e}"))?;
    token_user(token)
}

fn token_user(token: HANDLE) -> Result<String, String> {
    let mut buf = [0u64; TOKEN_USER_WORDS];
    let mut len = 0;
    // SAFETY: `buf` holds `size_of_val(&buf)` bytes, aligned for TOKEN_USER.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            size_of_val(&buf) as u32,
            &raw mut len,
        )
    };
    // SAFETY: `token` is a token handle the caller opened, closed once here.
    let _ = unsafe { CloseHandle(token) };
    read.map_err(|e| format!("read the token user: {e}"))?;
    // SAFETY: GetTokenInformation filled `buf` with a TOKEN_USER whose SID points into `buf`.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid, false)
}

fn sid_string(sid: PSID, owned: bool) -> Result<String, String> {
    let mut text = PWSTR::null();
    // SAFETY: `sid` is a valid SID; `text` receives a LocalAlloc string freed below.
    let made = unsafe { ConvertSidToStringSidW(sid, &raw mut text) };
    if owned {
        // SAFETY: an owned `sid` came from ConvertStringSidToSidW and is freed once.
        unsafe { LocalFree(Some(HLOCAL(sid.0))) };
    }
    made.map_err(|e| format!("format a SID: {e}"))?;
    // SAFETY: `text` is a NUL-terminated string from ConvertSidToStringSidW.
    let s = unsafe { text.to_string() }.map_err(|e| format!("format a SID: {e}"));
    // SAFETY: `text` came from ConvertSidToStringSidW and is freed once.
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    s
}

#[cfg(test)]
mod tests {
    use tokio::net::windows::named_pipe::ServerOptions;

    use super::*;

    #[tokio::test]
    async fn a_client_the_group_rights_alone_admit_opens_the_pipe_and_one_without_write_is_refused()
    {
        let me = own_sid().unwrap();
        open("group", &pipe_sddl("SY", Some(me))).await.unwrap();
        let err = open("readonly", &format!("D:P(A;;GA;;;SY)(A;;0x120089;;;{me})"))
            .await
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(5), "{err}");
    }

    #[tokio::test]
    async fn a_client_that_runs_as_this_user_is_the_owner() {
        use std::os::windows::io::AsRawHandle;

        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let name = format!(r"\\.\pipe\shuttle-test-client-owner-{}", std::process::id());
        let security = Security::new(None).unwrap();
        // SAFETY: `security` outlives the call and holds a valid SECURITY_ATTRIBUTES.
        let mut server = unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .create_with_security_attributes_raw(&name, security.attributes())
        }
        .unwrap();
        let mut client = crate::server::connect(&name).await.unwrap();
        server.connect().await.unwrap();
        client.write_all(b"x").await.unwrap();
        server.read_exact(&mut [0; 1]).await.unwrap();
        assert!(client_is_owner(HANDLE(server.as_raw_handle())));
    }

    #[tokio::test]
    async fn a_client_that_hides_its_identity_is_not_the_owner() {
        use std::os::windows::io::AsRawHandle;

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::ClientOptions;

        let name = format!(
            r"\\.\pipe\shuttle-test-client-anonymous-{}",
            std::process::id()
        );
        let security = Security::new(None).unwrap();
        // SAFETY: `security` outlives the call and holds a valid SECURITY_ATTRIBUTES.
        let mut server = unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .create_with_security_attributes_raw(&name, security.attributes())
        }
        .unwrap();
        let mut client = ClientOptions::new()
            .security_qos_flags(0)
            .open(&name)
            .unwrap();
        server.connect().await.unwrap();
        client.write_all(b"x").await.unwrap();
        server.read_exact(&mut [0; 1]).await.unwrap();
        assert!(!client_is_owner(HANDLE(server.as_raw_handle())));
    }

    #[tokio::test]
    async fn the_daemon_pipe_belongs_to_this_user_and_a_client_expecting_another_refuses_it() {
        use std::os::windows::io::AsRawHandle;

        use tokio::net::windows::named_pipe::ClientOptions;

        let me = own_sid().unwrap();
        let name = format!(r"\\.\pipe\shuttle-test-owned-{}", std::process::id());
        let security = Security::new(None).unwrap();
        // SAFETY: `security` outlives the call and holds a valid SECURITY_ATTRIBUTES.
        let _server = unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .create_with_security_attributes_raw(&name, security.attributes())
        }
        .unwrap();
        let client = ClientOptions::new().open(&name).unwrap();
        let pipe = HANDLE(client.as_raw_handle());
        assert_eq!(owner_of(pipe).unwrap(), me);
        check_server(pipe, None).unwrap();
        assert_eq!(
            check_server(pipe, Some("S-1-5-18")).unwrap_err(),
            format!("the pipe belongs to {me}, not to S-1-5-18")
        );
    }

    #[test]
    fn an_administrators_pipe_passes_only_for_this_users_own_endpoint() {
        let me = "S-1-5-21-1-2-3-1001";
        assert!(admits(me, me, me));
        assert!(admits(ADMINISTRATORS, me, me));
        assert!(!admits(ADMINISTRATORS, "S-1-5-18", me));
        assert!(!admits("S-1-5-21-1-2-3-1002", me, me));
        assert!(admits("S-1-5-18", "S-1-5-18", me));
    }

    async fn open(case: &str, sddl: &str) -> std::io::Result<()> {
        let name = format!(r"\\.\pipe\shuttle-test-{case}-{}", std::process::id());
        let security = Security::from_sddl(sddl).unwrap();
        // SAFETY: `security` outlives the call and holds a valid SECURITY_ATTRIBUTES.
        let _server = unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .create_with_security_attributes_raw(&name, security.attributes())
        }
        .unwrap();
        crate::server::connect(&name).await.map(drop)
    }
}

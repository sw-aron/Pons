//! Win32 helpers: wide strings, the current user's SID and security
//! descriptors that let in only that user.

use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle, FromRawHandle as _, OwnedHandle};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, GetLastError, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, GetTokenInformation, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Not in windows-sys's Security module.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Own a handle from a function that returns null on failure.
pub fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh, valid handle nobody else closes.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// [`own`] for functions that also succeed when the named object already
/// exists: that's an error here, because whoever made it first chose who
/// may use it.
pub fn own_new(handle: HANDLE) -> io::Result<OwnedHandle> {
    use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
    // SAFETY: reads the calling thread's last error.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let handle = own(handle)?;
    if existed {
        return Err(io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS as i32));
    }
    Ok(handle)
}

pub fn raw(handle: &impl AsRawHandle) -> HANDLE {
    handle.as_raw_handle()
}

pub fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A SID as `S-1-5-21-…`.
///
/// # Safety
/// `sid` must point at a valid SID.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: `sid` is valid (the caller's promise); `text` is freed below.
    check(unsafe { ConvertSidToStringSidW(sid, &mut text) })?;
    let mut len = 0;
    // SAFETY: a NUL-terminated string from ConvertSidToStringSidW.
    let out = unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    };
    // SAFETY: allocated by ConvertSidToStringSidW.
    unsafe { LocalFree(text as *mut c_void) };
    Ok(out)
}

/// The SID of the user this process runs as.
pub fn user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: `token` receives a handle owned just below.
    check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    let token = own(token)?;
    let mut len = 0u32;
    // SAFETY: asks for the size only; failing with "buffer too small".
    unsafe { GetTokenInformation(raw(&token), TokenUser, null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64s, so the buffer is aligned for TOKEN_USER.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `len` bytes.
    check(unsafe {
        GetTokenInformation(
            raw(&token),
            TokenUser,
            buf.as_mut_ptr() as *mut c_void,
            len,
            &mut len,
        )
    })?;
    // SAFETY: GetTokenInformation filled in a TOKEN_USER, whose SID points
    // into `buf`.
    unsafe { sid_string((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid) }
}

/// The SID of a kernel object's owner.
pub fn owner_sid(handle: &impl AsRawHandle) -> io::Result<String> {
    let mut owner: PSID = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: a valid handle; `owner` points into `sd`, freed below.
    let err = unsafe {
        GetSecurityInfo(
            raw(handle),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let out = if owner.is_null() {
        Err(io::Error::other("it has no owner"))
    } else {
        // SAFETY: non-null, inside `sd`.
        unsafe { sid_string(owner) }
    };
    // SAFETY: allocated by GetSecurityInfo.
    unsafe { LocalFree(sd) };
    out
}

/// The SID of a file's or folder's owner. The handle needs READ_CONTROL.
pub fn file_owner_sid(file: &std::fs::File) -> io::Result<String> {
    let mut owner: PSID = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: a valid handle; `owner` points into `sd`, freed below.
    let err = unsafe {
        GetSecurityInfo(
            raw(file),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let out = if owner.is_null() {
        Err(io::Error::other("it has no owner"))
    } else {
        // SAFETY: non-null, inside `sd`.
        unsafe { sid_string(owner) }
    };
    // SAFETY: allocated by GetSecurityInfo.
    unsafe { LocalFree(sd) };
    out
}

/// Whether an open file belongs to the current user, lets in only that user
/// and inherits nothing: what [`OwnerOnly::file`] makes. The handle needs
/// READ_CONTROL.
pub fn is_owner_only(file: &std::fs::File) -> io::Result<bool> {
    let user = user_sid()?;
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: a valid handle; `owner` and `dacl` point into `sd`, freed below.
    let err = unsafe {
        GetSecurityInfo(
            raw(file),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let only_user = || -> io::Result<bool> {
        let (mut control, mut revision) = (0, 0);
        // SAFETY: a valid descriptor.
        check(unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) })?;
        // A missing list means "everyone".
        if control & SE_DACL_PROTECTED == 0 || owner.is_null() || dacl.is_null() {
            return Ok(false);
        }
        // SAFETY: both are non-null and inside `sd`.
        if unsafe { sid_string(owner) }? != user || unsafe { (*dacl).AceCount } != 1 {
            return Ok(false);
        }
        let mut ace: *mut c_void = null_mut();
        // SAFETY: a valid list with one entry.
        check(unsafe { GetAce(dacl, 0, &mut ace) })?;
        // SAFETY: every entry starts with a header.
        if unsafe { (*(ace as *const ACE_HEADER)).AceType } != ACCESS_ALLOWED_ACE_TYPE {
            return Ok(false);
        }
        // SAFETY: an entry of this type holds a SID from `SidStart` on.
        let sid = unsafe { &raw mut (*(ace as *mut ACCESS_ALLOWED_ACE)).SidStart };
        // SAFETY: as above.
        Ok(unsafe { sid_string(sid as PSID) }? == user)
    };
    let out = only_user();
    // SAFETY: allocated by GetSecurityInfo.
    unsafe { LocalFree(sd) };
    out
}

/// A security descriptor owned by the current user that lets in only that
/// user, and inherits nothing.
pub struct OwnerOnly(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is never changed after it's made.
unsafe impl Send for OwnerOnly {}
// SAFETY: as above.
unsafe impl Sync for OwnerOnly {}

impl OwnerOnly {
    /// For a file or a named pipe.
    pub fn file() -> io::Result<Self> {
        Self::new("FA")
    }

    /// For another kernel object (a job, an event).
    pub fn object() -> io::Result<Self> {
        Self::new("GA")
    }

    fn new(full_access: &str) -> io::Result<Self> {
        let sid = user_sid()?;
        // The owner is named because an elevated process's objects would
        // otherwise belong to the Administrators group. P: protected from
        // inherited entries.
        let sddl = wide(format!("O:{sid}D:P(A;;{full_access};;;{sid})"));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is NUL-terminated; `sd` is freed on drop.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        })?;
        Ok(Self(sd))
    }

    /// Attributes for creating an object (its handle isn't inherited by
    /// child processes). Valid while `self` is.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for OwnerOnly {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptor….
        unsafe { LocalFree(self.0) };
    }
}

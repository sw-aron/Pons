//! Windows Credential Manager: the user's own credentials, encrypted with
//! their login, kept on this machine (not roamed to others).

use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND};
use windows_sys::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
    CredDeleteW, CredFree, CredReadW, CredWriteW,
};

use crate::win::{check, wide};

/// The longest value a credential holds.
pub const MAX_LEN: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;

fn explain(e: io::Error) -> io::Error {
    if e.raw_os_error() == Some(ERROR_NO_SUCH_LOGON_SESSION as i32) {
        return io::Error::other(
            "Windows Credential Manager isn't available to this session (such as an SSH login with a key); sign in to Windows as yourself",
        );
    }
    e
}

/// Store `value` under `target`, replacing what's there. `user` is shown in
/// Credential Manager.
pub fn store(target: &str, user: &str, value: &[u8]) -> io::Result<()> {
    if value.len() > MAX_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "it is {} bytes, and Windows Credential Manager holds at most {MAX_LEN}",
                value.len()
            ),
        ));
    }
    let mut target = wide(target);
    let mut user = wide(user);
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        UserName: user.as_mut_ptr(),
        CredentialBlobSize: value.len() as u32,
        // Only read from.
        CredentialBlob: value.as_ptr() as *mut u8,
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: everything `credential` points at outlives the call.
    check(unsafe { CredWriteW(&credential, 0) }).map_err(explain)
}

/// The value under `target`, if there is one.
pub fn fetch(target: &str) -> io::Result<Option<Vec<u8>>> {
    let target = wide(target);
    let mut found: *mut CREDENTIALW = null_mut();
    // SAFETY: `target` is NUL-terminated; `found` is freed below.
    match check(unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) }) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(ERROR_NOT_FOUND as i32) => return Ok(None),
        Err(e) => return Err(explain(e)),
    }
    // SAFETY: a credential from CredReadW, whose blob is as long as it says.
    unsafe {
        let len = (*found).CredentialBlobSize as usize;
        let value = if len == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts((*found).CredentialBlob, len).to_vec()
        };
        CredFree(found as *const c_void);
        Ok(Some(value))
    }
}

/// Delete what's under `target` (nothing there is fine).
pub fn delete(target: &str) -> io::Result<()> {
    let target = wide(target);
    // SAFETY: `target` is NUL-terminated.
    match check(unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) }) {
        Err(e) if e.raw_os_error() != Some(ERROR_NOT_FOUND as i32) => Err(explain(e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_back() {
        let target = format!("dev.pons.test/{}", std::process::id());
        match fetch(&target) {
            // In an SSH session, say: an error, never "there's none".
            Err(e) => return assert!(e.to_string().contains("to this session"), "{e}"),
            found => assert_eq!(found.unwrap(), None),
        }
        store(&target, "test", b"one").unwrap();
        store(&target, "test", "zwei\n\u{1f511}".as_bytes()).unwrap();
        assert_eq!(
            fetch(&target).unwrap().unwrap(),
            "zwei\n\u{1f511}".as_bytes()
        );
        let err = store(&target, "test", &vec![b'x'; MAX_LEN + 1]).unwrap_err();
        assert!(err.to_string().contains("at most"), "{err}");
        delete(&target).unwrap();
        delete(&target).unwrap();
        assert_eq!(fetch(&target).unwrap(), None);
    }
}

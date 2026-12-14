//! A process birth token for persisted child records. A PID alone can name a
//! different process after a crash or reboot; never signal that replacement.

#[cfg(target_vendor = "apple")]
pub(super) fn birth_token(pid: u32) -> Option<String> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the writable buffer is the requested struct's exact size; read
    // it only when the kernel reports that it filled the whole struct.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: a successful full-size proc_pidinfo initialized every field.
    let info = unsafe { info.assume_init() };
    Some(format!(
        "{}:{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(target_os = "linux")]
pub(super) fn birth_token(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm (field 2) can contain spaces and parentheses. Field 22 is starttime.
    let tail = stat.rsplit_once(')')?.1;
    let start = tail.split_whitespace().nth(19)?.parse::<u64>().ok()?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{}:{start}", boot.trim()))
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
pub(super) fn birth_token(_: u32) -> Option<String> {
    None
}

#[cfg(all(test, any(target_vendor = "apple", target_os = "linux")))]
mod tests {
    #[test]
    fn current_process_has_stable_birth_identity() {
        let pid = std::process::id();
        let token = super::birth_token(pid).expect("current process birth token");
        assert_eq!(super::birth_token(pid).as_deref(), Some(token.as_str()));
        assert!(super::birth_token(u32::MAX).is_none());
    }
}

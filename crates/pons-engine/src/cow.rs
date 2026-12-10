//! Copy-on-write cloning of a working copy into a new lane.
//!
//! On APFS (macOS) each top-level entry is cloned with one `clonefile(2)`
//! call, which clones whole directory trees. On Linux every file is cloned
//! with the `FICLONE` ioctl (btrfs, XFS, bcachefs, ...). Clones share disk
//! blocks with the original until either side writes, so a new lane costs
//! almost no disk and no time spent writing files. Timestamps are kept, so
//! jj's stat cache, copied along with the files, stays valid.
//!
//! Filesystems without reflinks (ext4, tmpfs, network mounts) report
//! [`Unsupported`](std::io::ErrorKind::Unsupported) and the caller falls back
//! to a normal checkout.

use std::io;
use std::path::Path;

/// Whether copy-on-write lanes are allowed. `PONS_COW=off` (or `0`, `false`)
/// forces a full checkout, for benchmarking and as an escape hatch.
pub fn enabled() -> bool {
    !matches!(
        std::env::var("PONS_COW").ok().as_deref().map(str::trim),
        Some("off" | "0" | "false" | "no")
    )
}

/// Clone every top-level entry of `src` into the existing directory `dst`,
/// except names in `skip` and entries `keep_out` says to leave alone.
/// Returns how many top-level entries were cloned.
pub(crate) fn clone_dir_contents(
    src: &Path,
    dst: &Path,
    skip: &[&str],
    keep_out: &dyn Fn(&Path) -> bool,
) -> io::Result<usize> {
    let mut cloned = 0;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if skip.iter().any(|s| name == *s) {
            continue;
        }
        let from = entry.path();
        if keep_out(&from) {
            continue;
        }
        clone_entry(&from, &dst.join(&name))?;
        cloned += 1;
    }
    Ok(cloned)
}

/// Clone one file or folder tree `from` to `to` (which must not exist),
/// keeping timestamps. [`Unsupported`](io::ErrorKind::Unsupported) where
/// the file system can't clone, or `to` is on another one: never a copy.
pub(crate) fn clone_tree(from: &Path, to: &Path) -> io::Result<()> {
    clone_entry(from, to)
}

/// Delete everything in `dir` except the names in `keep`. Used to undo a
/// partial clone before falling back to a normal checkout.
pub(crate) fn clear_dir(dir: &Path, keep: &[&str]) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if keep.iter().any(|k| entry.file_name() == *k) {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn clone_entry(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let src = CString::new(from.as_os_str().as_bytes())?;
    let dst = CString::new(to.as_os_str().as_bytes())?;
    // From <sys/clonefile.h>: clone symlinks themselves, not their targets.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    // SAFETY: both arguments are valid NUL-terminated paths.
    let rc = unsafe { libc::clonefile(src.as_ptr(), dst.as_ptr(), CLONE_NOFOLLOW) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // Not APFS, or src and dst are on different volumes.
        Some(libc::ENOTSUP) | Some(libc::EXDEV) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("clonefile not supported here: {err}"),
        )),
        _ => Err(err),
    }
}

#[cfg(target_os = "linux")]
fn clone_entry(from: &Path, to: &Path) -> io::Result<()> {
    use std::fs::{self, File, FileTimes};
    use std::os::unix::fs::symlink;
    use std::os::unix::io::AsRawFd;

    // _IOW(0x94, 9, int), from linux/fs.h.
    const FICLONE: libc::c_ulong = 0x4004_9409;

    let meta = fs::symlink_metadata(from)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        return symlink(fs::read_link(from)?, to);
    }
    if kind.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            clone_entry(&entry.path(), &to.join(entry.file_name()))?;
        }
        fs::set_permissions(to, meta.permissions())?;
        return Ok(());
    }
    if !kind.is_file() {
        // Sockets, fifos and devices aren't part of a checkout.
        return Ok(());
    }
    let src = File::open(from)?;
    let dst = File::create_new(to)?;
    // SAFETY: both descriptors are open files owned by this function.
    let rc = unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE as _, src.as_raw_fd()) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        drop(dst);
        let _ = fs::remove_file(to);
        return match err.raw_os_error() {
            Some(libc::EOPNOTSUPP)
            | Some(libc::EXDEV)
            | Some(libc::EINVAL)
            | Some(libc::ENOTTY) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("reflinks not supported here: {err}"),
            )),
            _ => Err(err),
        };
    }
    dst.set_permissions(meta.permissions())?;
    dst.set_times(
        FileTimes::new()
            .set_modified(meta.modified()?)
            .set_accessed(meta.accessed()?),
    )?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn clone_entry(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "copy-on-write lanes are only implemented for macOS and Linux",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_keep_contents_and_mtimes_or_report_unsupported() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("a/b")).unwrap();
        std::fs::write(src.path().join("a/b/f.txt"), "hello").unwrap();
        std::fs::write(src.path().join("top.txt"), "top").unwrap();
        std::fs::create_dir(src.path().join(".git")).unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(src.path().join("top.txt"))
            .unwrap()
            .set_modified(old)
            .unwrap();

        match clone_dir_contents(src.path(), dst.path(), &[".git"], &|_| false) {
            Ok(n) => {
                assert_eq!(n, 2);
                assert_eq!(
                    std::fs::read_to_string(dst.path().join("a/b/f.txt")).unwrap(),
                    "hello"
                );
                assert!(!dst.path().join(".git").exists());
                let mtime = std::fs::metadata(dst.path().join("top.txt"))
                    .unwrap()
                    .modified()
                    .unwrap();
                assert_eq!(mtime, old);
            }
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::Unsupported, "{e}"),
        }
        clear_dir(dst.path(), &[]).unwrap();
        assert_eq!(std::fs::read_dir(dst.path()).unwrap().count(), 0);
    }
}

//! How full a volume is: its size and the space this user may still write
//! (what the disk guard in `pons-api` watches).
//!
//! On Unix, `statvfs` (`f_blocks` and `f_bavail`, in `f_frsize` units),
//! and the volume is the path's device number. On Windows,
//! `GetDiskFreeSpaceExW` (the bytes free to the caller, quotas included),
//! and the volume is the path's volume root (`GetVolumePathNameW`).

use std::io;
use std::path::Path;

/// One volume's size and free space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Space {
    /// The volume's size in bytes.
    pub total: u64,
    /// Bytes this user may still write (not counting space reserved for
    /// the system).
    pub free: u64,
    /// Which volume it is: the same for every path on it, different for
    /// paths on others (a device number, or a volume root on Windows).
    pub volume: String,
}

/// The volume holding `path` (which must exist).
pub fn space(path: &Path) -> io::Result<Space> {
    imp::space(path)
}

#[cfg(unix)]
mod imp {
    use super::Space;
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    pub fn space(path: &Path) -> io::Result<Space> {
        let device = std::fs::metadata(path)?.dev();
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a NUL in the path"))?;
        // SAFETY: `c` is a NUL-terminated path and `stat` a zeroed statvfs
        // the call fills in.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // The field types differ between platforms (u32 on macOS, u64 on
        // Linux): widen them all.
        #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
        Ok(from_blocks(
            stat.f_frsize as u64,
            stat.f_bsize as u64,
            stat.f_blocks as u64,
            stat.f_bavail as u64,
            device,
        ))
    }

    /// `statvfs`'s numbers as a [`Space`]: blocks are `frsize` bytes (or
    /// `bsize`, where `frsize` isn't set); free is what this user may
    /// write (`bavail`).
    pub(super) fn from_blocks(
        frsize: u64,
        bsize: u64,
        blocks: u64,
        available: u64,
        device: u64,
    ) -> Space {
        let unit = if frsize > 0 { frsize } else { bsize };
        Space {
            total: blocks.saturating_mul(unit),
            free: available.saturating_mul(unit),
            volume: device.to_string(),
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::Space;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumePathNameW};

    pub fn space(path: &Path) -> io::Result<Space> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let (mut free, mut total, mut all_free) = (0u64, 0u64, 0u64);
        // SAFETY: `wide` is NUL-terminated; the outputs are valid u64s.
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut all_free) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut root = vec![0u16; 1024];
        // SAFETY: `root` holds `root.len()` u16s.
        if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let end = root.iter().position(|&c| c == 0).unwrap_or(root.len());
        let volume = std::ffi::OsString::from_wide(&root[..end])
            .to_string_lossy()
            .to_lowercase();
        Ok(Space {
            total,
            free,
            volume,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// statvfs's numbers, made up: bytes are blocks of `frsize` (`bsize`
    /// where it's 0), free is what's available to this user.
    #[cfg(unix)]
    #[test]
    fn blocks_become_bytes() {
        let s = imp::from_blocks(4096, 1 << 20, 1000, 250, 7);
        assert_eq!(
            s,
            Space {
                total: 4_096_000,
                free: 1_024_000,
                volume: "7".into()
            }
        );
        assert_eq!(imp::from_blocks(0, 512, 10, 4, 1).total, 5120);
        assert_eq!(imp::from_blocks(u64::MAX, 0, 2, 0, 1).total, u64::MAX);
    }

    /// A missing path is an error before anything is measured.
    #[test]
    fn a_missing_path_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(space(&tmp.path().join("missing")).is_err());
    }

    /// The real call on this machine. Opt-in (`cargo test -p pons-platform
    /// -- --ignored`): the ordinary suite never reads real free space, and
    /// this only checks the answer is sane, never what it is.
    #[test]
    #[ignore = "reads this machine's real free space; run with --ignored"]
    fn a_folder_has_a_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let space = space(tmp.path()).unwrap();
        assert!(space.total > 0 && space.free <= space.total, "{space:?}");
        let inner = tmp.path().join("inner");
        std::fs::create_dir(&inner).unwrap();
        assert_eq!(super::space(&inner).unwrap().volume, space.volume);
    }
}

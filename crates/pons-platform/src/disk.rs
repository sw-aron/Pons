//! How full a volume is: its size and the space this user may still write
//! (what the disk guard in `pons-api` watches).
//!
//! On Unix, `statvfs` (`f_blocks` and `f_bavail`, in `f_frsize` units),
//! and the volume is the path's device number. On Windows,
//! `GetDiskFreeSpaceExW` (the bytes free to the caller, quotas included),
//! and the volume is the path's volume root (`GetVolumePathNameW`).
//!
//! Also what one file takes on disk ([`usage`]) and what kind of file
//! system holds a path ([`fs_name`]), for `pons lane cost`. Clones share
//! blocks, so a file's allocated size overstates what it really costs:
//! APFS says how much of a file no other file shares (its private size,
//! `ATTR_CMNEXT_PRIVATESIZE`); Linux and Windows aren't asked (Pons doesn't
//! clone on Windows, and ext4 can't).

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

/// What one file takes on disk, where the file system says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Bytes in the blocks allocated to it (`st_blocks`), blocks it shares
    /// with clones counted in full. `None` on Windows.
    pub allocated: Option<u64>,
    /// Bytes in blocks no other file shares: what deleting it would free,
    /// file system metadata aside. APFS only (`None` elsewhere, and for
    /// anything but a regular file).
    pub private: Option<u64>,
    /// The device it's on (Unix), to tell mounts apart without another
    /// `stat`.
    pub device: Option<u64>,
}

/// What `meta` (the `symlink_metadata` of `path`) takes on disk.
pub fn usage(path: &Path, meta: &std::fs::Metadata) -> Usage {
    imp::usage(path, meta)
}

/// The kind of file system holding `path`, lowercase (`apfs`, `ext4`,
/// `btrfs`, `xfs`, `ntfs`, ...), where it can be told.
pub fn fs_name(path: &Path) -> Option<String> {
    imp::fs_name(path)
}

#[cfg(unix)]
mod imp {
    use super::{Space, Usage};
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

    pub fn usage(path: &Path, meta: &std::fs::Metadata) -> Usage {
        Usage {
            allocated: Some(meta.blocks().saturating_mul(512)),
            private: if meta.is_file() {
                private_size(path)
            } else {
                None
            },
            device: Some(meta.dev()),
        }
    }

    #[cfg(target_os = "macos")]
    fn private_size(path: &Path) -> Option<u64> {
        #[repr(C, packed(4))]
        struct Reply {
            _length: u32,
            returned: libc::attribute_set_t,
            private: libc::off_t,
        }
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: zeroed attrlist and reply are valid; `c` is
        // NUL-terminated; the call writes at most `size_of::<Reply>()`
        // bytes into `reply`.
        let mut list: libc::attrlist = unsafe { std::mem::zeroed() };
        list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
        list.commonattr = libc::ATTR_CMN_RETURNED_ATTRS;
        list.forkattr = libc::ATTR_CMNEXT_PRIVATESIZE;
        let mut reply: Reply = unsafe { std::mem::zeroed() };
        let done = unsafe {
            libc::getattrlist(
                c.as_ptr(),
                (&mut list as *mut libc::attrlist).cast(),
                (&mut reply as *mut Reply).cast(),
                std::mem::size_of::<Reply>(),
                libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED,
            )
        };
        let returned = reply.returned;
        let private = reply.private;
        (done == 0 && returned.forkattr & libc::ATTR_CMNEXT_PRIVATESIZE != 0)
            .then(|| u64::try_from(private).unwrap_or(0))
    }

    #[cfg(not(target_os = "macos"))]
    fn private_size(_: &Path) -> Option<u64> {
        None
    }

    #[cfg(target_os = "macos")]
    pub fn fs_name(path: &Path) -> Option<String> {
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is NUL-terminated and `stat` a zeroed statfs the
        // call fills in; `f_fstypename` is NUL-terminated.
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut stat) } != 0 {
            return None;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()) };
        Some(name.to_string_lossy().to_lowercase())
    }

    #[cfg(target_os = "linux")]
    pub fn fs_name(path: &Path) -> Option<String> {
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is NUL-terminated and `stat` a zeroed statfs the
        // call fills in.
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut stat) } != 0 {
            return None;
        }
        // `f_type`'s width differs between libcs; the magic numbers fit
        // in 32 bits.
        #[allow(clippy::unnecessary_cast)]
        let magic = (stat.f_type as u64) & 0xffff_ffff;
        Some(linux_fs_name(magic))
    }

    /// The name for a Linux file system's magic number (`statfs(2)`).
    #[cfg(target_os = "linux")]
    pub(super) fn linux_fs_name(magic: u64) -> String {
        match magic {
            0xEF53 => "ext4",
            0x9123_683E => "btrfs",
            0x5846_5342 => "xfs",
            0xCA45_1A4E => "bcachefs",
            0x2FC1_2FC1 => "zfs",
            0x0102_1994 => "tmpfs",
            0x794C_7630 => "overlayfs",
            0x6969 => "nfs",
            0xF2F5_2010 => "f2fs",
            0x6573_5546 => "fuse",
            0xFF53_4D42 | 0xFE53_4D42 => "cifs",
            other => return format!("0x{other:x}"),
        }
        .to_owned()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn fs_name(_: &Path) -> Option<String> {
        None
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
    use super::{Space, Usage};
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

    pub fn usage(_: &Path, _: &std::fs::Metadata) -> Usage {
        Usage::default()
    }

    pub fn fs_name(_: &Path) -> Option<String> {
        None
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

    /// A file has an allocated size on Unix; on APFS a fresh copy holds
    /// its blocks alone, and a clone of it shares them all.
    #[test]
    fn usage_of_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a");
        std::fs::write(&file, vec![7u8; 256 * 1024]).unwrap();
        // APFS only gives data blocks (and a private size) once they're
        // written out.
        std::fs::File::open(&file).unwrap().sync_all().unwrap();
        let meta = std::fs::symlink_metadata(&file).unwrap();
        let u = usage(&file, &meta);
        if cfg!(unix) {
            assert!(u.allocated.unwrap() >= 256 * 1024, "{u:?}");
        }
        if fs_name(tmp.path()).as_deref() == Some("apfs") {
            assert_eq!(u.private, Some(u.allocated.unwrap()), "{u:?}");
        }
        let dir_meta = std::fs::symlink_metadata(tmp.path()).unwrap();
        assert_eq!(usage(tmp.path(), &dir_meta).private, None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_names() {
        assert_eq!(imp::linux_fs_name(0xEF53), "ext4");
        assert_eq!(imp::linux_fs_name(0x9123_683E), "btrfs");
        assert_eq!(imp::linux_fs_name(0x1234), "0x1234");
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

//! How much room a file takes on disk, for the storage view (lane storage,
//! stage 3): the blocks allocated to it, and, where the file system can
//! say, how much of that no other file shares.
//!
//! Copy-on-write lanes are clones (APFS `clonefile`, `FICLONE` on Btrfs and
//! XFS), so a lane's files share blocks with the main checkout and other
//! lanes until they're rewritten. Adding up allocated blocks counts those
//! shared blocks once per file: an upper bound. APFS also reports, per
//! file, the bytes "not trapped inside a clone or snapshot, which would be
//! freed immediately if the file were deleted" (`getattrlist`'s
//! `ATTR_CMNEXT_PRIVATESIZE`), a lower bound on what deleting frees. Other
//! file systems give no such figure here ([`Usage::own`] is `None`), and
//! callers must say "up to".

use std::fs::Metadata;
use std::path::Path;

use crate::fs::FileId;

/// What one entry takes (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// Bytes allocated on disk (blocks, so a sparse file counts what it
    /// holds); the length on Windows.
    pub allocated: u64,
    /// For a regular file, the bytes only it holds (deleting it frees
    /// them at once), where the file system says (APFS); `None` where it
    /// can't tell. Folders and links aren't cloned: theirs is
    /// `allocated`.
    pub own: Option<u64>,
    /// Its identity, so a hard-linked file is counted once.
    pub id: FileId,
    /// How many names it has (hard links).
    pub links: u64,
    /// When it last changed, in Unix seconds.
    pub modified: i64,
}

/// [`Usage`] of `path`, whose `meta` (from `symlink_metadata`) the caller
/// already has. Never follows a link.
pub fn usage(path: &Path, meta: &Metadata) -> Usage {
    imp::usage(path, meta)
}

#[cfg(unix)]
mod imp {
    use super::Usage;
    use crate::fs::FileId;
    use std::fs::Metadata;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;

    pub fn usage(path: &Path, meta: &Metadata) -> Usage {
        let allocated = meta.blocks().saturating_mul(512);
        let own = if meta.is_file() {
            private_size(path)
        } else {
            Some(allocated)
        };
        Usage {
            allocated,
            own,
            id: FileId {
                device: meta.dev(),
                inode: meta.ino(),
            },
            links: meta.nlink(),
            modified: meta.mtime(),
        }
    }

    /// APFS's private size of a regular file (see the module docs); `None`
    /// where the file system doesn't report it.
    #[cfg(target_os = "macos")]
    fn private_size(path: &Path) -> Option<u64> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;

        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: attrlist is plain data; all-zero is a valid value.
        let mut list: libc::attrlist = unsafe { std::mem::zeroed() };
        list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
        // Ask which attributes came back, so a file system without private
        // sizes is told apart from a file with none.
        list.commonattr = libc::ATTR_CMN_RETURNED_ATTRS;
        // With FSOPT_ATTR_CMN_EXTENDED, `forkattr` holds ATTR_CMNEXT_* bits.
        list.forkattr = libc::ATTR_CMNEXT_PRIVATESIZE;
        // u32 length, attribute_set_t (5 x u32), then the off_t, packed.
        let mut buf = [0u8; 64];
        // SAFETY: valid C string, attrlist and buffer of the size passed.
        let rc = unsafe {
            libc::getattrlist(
                c_path.as_ptr(),
                (&mut list as *mut libc::attrlist).cast(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED,
            )
        };
        if rc != 0 {
            return None;
        }
        let word = |at: usize| u32::from_ne_bytes(buf[at..at + 4].try_into().expect("4 bytes"));
        let length = word(0) as usize;
        // attribute_set_t: commonattr, volattr, dirattr, fileattr, forkattr.
        let returned_fork = word(4 + 16);
        if returned_fork & libc::ATTR_CMNEXT_PRIVATESIZE == 0 || length < 24 + 8 {
            return None;
        }
        let size = i64::from_ne_bytes(buf[24..32].try_into().expect("8 bytes"));
        u64::try_from(size).ok()
    }

    #[cfg(not(target_os = "macos"))]
    fn private_size(_: &Path) -> Option<u64> {
        None
    }
}

#[cfg(windows)]
mod imp {
    use super::Usage;
    use crate::fs::FileId;
    use std::fs::Metadata;
    use std::path::Path;

    pub fn usage(path: &Path, meta: &Metadata) -> Usage {
        let allocated = meta.len();
        Usage {
            allocated,
            own: if meta.is_file() {
                None
            } else {
                Some(allocated)
            },
            // Hard links are rare on Windows checkouts; each name is its
            // own entry here.
            id: crate::fs::id(path).unwrap_or(FileId {
                device: 0,
                inode: 0,
            }),
            links: 1,
            modified: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_counts_its_blocks_and_a_link_is_never_followed() {
        let dir = tempfile_dir();
        let file = dir.join("data");
        std::fs::write(&file, vec![7u8; 100_000]).unwrap();
        let meta = std::fs::symlink_metadata(&file).unwrap();
        let u = usage(&file, &meta);
        assert!(u.allocated >= 100_000, "{u:?}");
        assert_eq!(u.links, 1);
        if let Some(own) = u.own {
            // Nothing shares a freshly written file's blocks.
            assert!(own >= 100_000, "{u:?}");
        }
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            let meta = std::fs::symlink_metadata(&link).unwrap();
            let l = usage(&link, &meta);
            assert!(l.allocated < 100_000, "{l:?}");
            assert_ne!(l.id, u.id);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A clone's blocks are its source's: APFS says it holds none of its
    /// own until one of them is rewritten.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_apfs_clone_owns_nothing_until_rewritten() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile_dir();
        let file = dir.join("source");
        std::fs::write(&file, vec![3u8; 1_000_000]).unwrap();
        let clone = dir.join("clone");
        let from = CString::new(file.as_os_str().as_bytes()).unwrap();
        let to = CString::new(clone.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid C strings.
        if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } != 0 {
            // Not APFS (a temp folder elsewhere): nothing to check.
            std::fs::remove_dir_all(dir).unwrap();
            return;
        }
        let meta = std::fs::symlink_metadata(&clone).unwrap();
        let u = usage(&clone, &meta);
        assert!(u.allocated >= 1_000_000, "{u:?}");
        assert_eq!(u.own, Some(0), "{u:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_dir() -> std::path::PathBuf {
        tempfile::tempdir().unwrap().keep()
    }
}

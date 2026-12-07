//! Files only their owner can read: mode 0600, or on Windows an access list
//! with just the owner in it, inheriting nothing from the folder.
//!
//! They're private from the moment they exist. There's deliberately no way
//! to make an existing file private: until then someone else could have
//! opened it, and on Windows an open handle keeps the access it was opened
//! with. So every file that holds what people and agents say, commands'
//! output or secrets is opened here.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::Path;

/// Create (or empty) `path` for writing.
pub fn create(path: &Path) -> io::Result<File> {
    imp::create(path)
}

/// Open `path` to add to its end, creating it if it isn't there. On Windows
/// an existing file that others can read is refused.
pub fn append(path: &Path) -> io::Result<File> {
    imp::append(path)
}

/// Create (or replace) `path` with `contents`.
pub fn write(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    create(path)?.write_all(contents.as_ref())
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::fs::{OpenOptions, Permissions};
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    pub fn create(path: &Path) -> io::Result<File> {
        open(path, OpenOptions::new().write(true).truncate(true))
    }

    pub fn append(path: &Path) -> io::Result<File> {
        open(path, OpenOptions::new().append(true))
    }

    fn open(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
        let file = options.create(true).mode(0o600).open(path)?;
        // The mode above only applies to a new file.
        file.set_permissions(Permissions::from_mode(0o600))?;
        Ok(file)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::io::FromRawHandle as _;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{ERROR_FILE_EXISTS, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_CREATION_DISPOSITION,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
        OPEN_EXISTING,
    };

    use crate::win::{OwnerOnly, is_owner_only, wide};

    /// Adding to the end only, as std's `append(true)`.
    const APPEND: u32 = FILE_GENERIC_WRITE & !FILE_WRITE_DATA;

    pub fn create(path: &Path) -> io::Result<File> {
        // The access list only applies to a new file, so an old one goes.
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        create_new(path, GENERIC_WRITE)
    }

    pub fn append(path: &Path) -> io::Result<File> {
        match create_new(path, APPEND) {
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_EXISTS as i32) => {}
            done => return done,
        }
        let file = open(path, APPEND, OPEN_EXISTING)?;
        if !is_owner_only(&file)? {
            return Err(not_private(path));
        }
        Ok(file)
    }

    /// Both opening functions give the handle the right to read who may read
    /// the file (READ_CONTROL).
    fn create_new(path: &Path, access: u32) -> io::Result<File> {
        let file = open(path, access, CREATE_NEW)?;
        // A file system without access lists (FAT, some network shares)
        // ignores the one it's given.
        match is_owner_only(&file) {
            Ok(true) => Ok(file),
            unsafe_file => {
                drop(file);
                let _ = std::fs::remove_file(path);
                Err(unsafe_file.err().unwrap_or_else(|| not_private(path)))
            }
        }
    }

    fn not_private(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} can't be used: it must be readable by you only, and it isn't (delete it, or use a disk that keeps permissions, such as NTFS)",
                path.display()
            ),
        )
    }

    fn open(path: &Path, access: u32, how: FILE_CREATION_DISPOSITION) -> io::Result<File> {
        let owner_only = OwnerOnly::file()?;
        let attributes = owner_only.attributes();
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated and `attributes` outlives the call.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                how,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh, valid file handle.
        Ok(unsafe { File::from_raw_handle(handle) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Who can read the file, as `icacls` or the mode says.
    fn assert_private(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        #[cfg(windows)]
        {
            let out = std::process::Command::new("icacls")
                .arg(path)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let entries: Vec<&str> = text.lines().filter(|l| l.contains(":(")).collect();
            assert_eq!(entries.len(), 1, "{text}");
            assert!(!entries[0].contains("(I)"), "{text}");
            let user = std::env::var("USERNAME").unwrap();
            assert!(
                entries[0].to_lowercase().contains(&user.to_lowercase()),
                "{text}"
            );
        }
    }

    #[test]
    fn created_files_are_private_and_writable() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("secret");
        std::fs::write(&path, "an older, readable file").unwrap();
        create(&path).unwrap().write_all(b"hush").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hush");
        assert_private(&path);
        // Still private after being renamed over another file.
        let target = tmp.path().join("target");
        std::fs::write(&target, "old").unwrap();
        std::fs::rename(&path, &target).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hush");
        assert_private(&target);
    }

    #[test]
    fn files_are_private_before_anything_is_in_them() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, open) in [
            ("created", create as fn(&Path) -> io::Result<File>),
            ("appended", append),
        ] {
            let path = tmp.path().join(name);
            let mut file = open(&path).unwrap();
            assert_eq!(file.metadata().unwrap().len(), 0);
            assert_private(&path);
            file.write_all(b"x").unwrap();
            assert_private(&path);
        }
    }

    #[test]
    fn appending_keeps_what_is_there() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log");
        append(&path).unwrap().write_all(b"one ").unwrap();
        append(&path).unwrap().write_all(b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one two");
        assert_private(&path);
        // Not created in a folder that isn't there.
        assert!(append(&tmp.path().join("missing/log")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn appending_to_a_readable_file_makes_it_private_first() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log");
        std::fs::write(&path, "old ").unwrap();
        append(&path).unwrap().write_all(b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old new");
        assert_private(&path);
    }

    #[cfg(windows)]
    #[test]
    fn appending_to_a_readable_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("log");
        std::fs::write(&path, "old").unwrap();
        let err = append(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    #[test]
    fn writing_replaces() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("file");
        write(&path, "a longer first version").unwrap();
        write(&path, b"second").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        assert_private(&path);
    }
}

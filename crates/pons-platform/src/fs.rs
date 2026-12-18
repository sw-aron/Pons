//! Files and folders without following links: an entry's identity and
//! owner, and folders held open ([`Dir`]) that lane cleanup moves entries
//! out of and deletes trees in (see `pons_engine::clean`).
//!
//! On Unix a [`Dir`] is reached from `/` one folder at a time, each opened
//! with `O_NOFOLLOW`, and everything after works relative to open folders
//! (`openat`, `fstatat` with `AT_SYMLINK_NOFOLLOW`, `renameat`,
//! `unlinkat`): renaming a folder above or inside one, or swapping it for a
//! link, can't redirect a move or a deletion. Each folder opened on the way
//! down is checked against what was just looked at (device and inode) and
//! must be on its parent's file system. A move never copies: across file
//! systems it fails.
//!
//! Windows has no `openat`, so a [`Dir`] can't be opened there, and
//! cleanup isn't supported on Windows yet.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

/// What a file or folder is, whatever it's called: its file system (device
/// or volume) and its number there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

/// The identity of `path` itself: a link is its own entry, not what it
/// points to.
pub fn id(path: &Path) -> io::Result<FileId> {
    imp::id(path)
}

/// Whether `path` itself belongs to the user this process runs as.
pub fn is_mine(path: &Path) -> io::Result<bool> {
    imp::is_mine(path)
}

/// Whether the file system holding the folder `dir` treats names that differ
/// only by case as the same file (APFS and NTFS by default; ext4 doesn't).
/// It's a property of the volume, not the OS, so it's probed: a file with a
/// mixed-case name is created in `dir` and looked up by its upper-case
/// spelling, then removed.
pub fn ignores_case(dir: &Path) -> io::Result<bool> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!(".pons-case-probe-{}-{n}", std::process::id());
    let probe = dir.join(&name);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    let other = std::fs::symlink_metadata(dir.join(name.to_uppercase()));
    let _ = std::fs::remove_file(&probe);
    match other {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// [`ignores_case`] without writing anything, for a folder that can't be
/// written to: an entry already in `dir` whose name has ASCII letters is
/// looked up with their case swapped. The same entry by the other name:
/// ignores case; nothing by it, or another entry: doesn't. None when no
/// entry answers (an empty folder, no such names, lookups that fail), so the
/// caller decides what an unknown means.
pub fn ignores_case_read_only(dir: &Path) -> Option<bool> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.take(64) {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().any(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        let swapped: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_uppercase() {
                    c.to_ascii_lowercase()
                } else {
                    c.to_ascii_uppercase()
                }
            })
            .collect();
        let Ok(this) = id(&dir.join(name)) else {
            continue;
        };
        match id(&dir.join(&swapped)) {
            Ok(other) => return Some(other == this),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(false),
            Err(_) => continue,
        }
    }
    None
}

/// Why [`Dir::remove`] must leave a folder holding an entry of this name,
/// if it must.
pub type Keep<'a> = &'a dyn Fn(&OsStr) -> Option<String>;

/// A folder held open: what's done in it stays in it, whatever happens to
/// the path it was opened by.
pub struct Dir(imp::Dir);

impl Dir {
    /// Create without clobbering, or replace one exact occurrence in a regular
    /// text file. Operations stay relative to this held directory.
    pub fn edit_text(&self, name: &OsStr, old: Option<&str>, new: &str) -> io::Result<()> {
        plain(name)?;
        #[cfg(unix)]
        {
            self.0.edit_text(name, old, new)
        }
        #[cfg(not(unix))]
        {
            let _ = (old, new);
            Err(invalid("direct edits unavailable on this platform"))
        }
    }

    /// Open the folder at the absolute `path` from `/`, one folder at a
    /// time, never following a link: a link anywhere on the path fails it.
    pub fn open(path: &Path) -> io::Result<Dir> {
        imp::Dir::open(path).map(Dir)
    }

    /// What it is.
    pub fn id(&self) -> FileId {
        self.0.id()
    }

    /// Whether it belongs to the user this process runs as.
    pub fn is_mine(&self) -> bool {
        self.0.is_mine()
    }

    /// The folder `name` in it: never a link, and on the same file system.
    pub fn open_child(&self, name: &OsStr) -> io::Result<Dir> {
        plain(name)?;
        self.0.open_child(name).map(Dir)
    }

    /// [`Dir::open_child`], made first (for its owner only) when it isn't
    /// there.
    pub fn make_child(&self, name: &OsStr) -> io::Result<Dir> {
        plain(name)?;
        self.0.make_child(name).map(Dir)
    }

    /// The names of the entries in it.
    pub fn names(&self) -> io::Result<Vec<OsString>> {
        self.0.names()
    }

    /// Move the entry at `rel` (names below this folder) into `to` as
    /// `name`, which must not exist yet. Every folder on the way must be a
    /// real folder (not a link), and the entry itself still `expect`: a
    /// plain file or folder on this file system. Fails, moving nothing,
    /// when any of that doesn't hold or the rename does.
    pub fn move_out(
        &self,
        rel: &[&OsStr],
        expect: FileId,
        to: &Dir,
        name: &OsStr,
    ) -> io::Result<()> {
        let Some((last, parents)) = rel.split_last() else {
            return Err(invalid("nothing to move"));
        };
        for part in rel.iter().chain(std::iter::once(&name)) {
            plain(part)?;
        }
        let here = self.id();
        if expect.device != here.device || to.id().device != here.device {
            return Err(changed("it is on another file system"));
        }
        self.0.move_out(parents, last, expect, &to.0, name)
    }

    /// Delete the entry `name` (which must be `expect`, when given) and
    /// everything in it, never following a link or going into another file
    /// system. A folder holding an entry `keep` gives a reason for stays as
    /// it is, with the folders above it, and the reason is the error; so
    /// does a folder that changes while it's deleted. What went before an
    /// error stays deleted.
    pub fn remove(&self, name: &OsStr, expect: Option<FileId>, keep: Keep<'_>) -> io::Result<()> {
        plain(name)?;
        if let Some(reason) = keep(name) {
            return Err(io::Error::other(reason));
        }
        self.0.remove(name, expect, keep)
    }

    /// Remove the folder `name` if it's empty.
    pub fn remove_empty(&self, name: &OsStr) -> io::Result<()> {
        plain(name)?;
        self.0.remove_empty(name)
    }

    /// Remove every entry in it, at any depth, that isn't a plain file or
    /// folder: links (the link itself, never what it points to), sockets,
    /// fifos and devices. Folders are walked through held descriptors,
    /// never through a link; one on another file system fails it.
    pub fn prune(&self) -> io::Result<()> {
        self.0.prune()
    }
}

/// One name: not empty, `.` or `..`, and no separator or NUL. On Unix a
/// backslash is an ordinary character.
fn plain(name: &OsStr) -> io::Result<()> {
    let bytes = name.as_encoded_bytes();
    let separator = |b: &u8| *b == b'/' || *b == 0 || (cfg!(windows) && *b == b'\\');
    if bytes.is_empty() || name == "." || name == ".." || bytes.iter().any(separator) {
        return Err(invalid("not a plain name"));
    }
    Ok(())
}

/// Recreate the link at `from` as `to`, pointing where it points (which
/// isn't read or followed). On Windows a link to a folder stays one.
pub fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    let target = std::fs::read_link(from)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, to)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt as _;
        if std::fs::symlink_metadata(from)?
            .file_type()
            .is_symlink_dir()
        {
            std::os::windows::fs::symlink_dir(&target, to)
        } else {
            std::os::windows::fs::symlink_file(&target, to)
        }
    }
}

/// Make `path` hold `contents`, private to its owner (0600, or 0700 when
/// `executable`; on Windows an owner-only access list), unless it holds
/// exactly that already. It's written as `tmp` (which mustn't exist)
/// beside it and renamed in, so a reader never sees half of it; a failed
/// write takes `tmp` away again.
pub fn replace_private(
    path: &Path,
    tmp: &Path,
    contents: &[u8],
    executable: bool,
) -> io::Result<()> {
    if std::fs::read(path).is_ok_and(|now| now == contents) {
        return Ok(());
    }
    let written = new_private(tmp, executable)
        .and_then(|mut file| {
            use std::io::Write as _;
            file.write_all(contents)
        })
        .and_then(|()| std::fs::rename(tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    written
}

/// A new owner-only file at `path`, failing if anything is there already.
fn new_private(path: &Path, executable: bool) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let mode = if executable { 0o700 } else { 0o600 };
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)?;
        // The umask may have taken bits away from the mode above.
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        Ok(file)
    }
    #[cfg(windows)]
    {
        // Runnable or not is the file's name there, not its mode.
        let _ = executable;
        if std::fs::symlink_metadata(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists", path.display()),
            ));
        }
        crate::private::create(path)
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.to_owned())
}

fn changed(what: &str) -> io::Error {
    io::Error::other(what.to_owned())
}

#[cfg(unix)]
mod imp {
    use super::{FileId, Keep, changed, invalid};
    use std::ffi::{CStr, CString, OsStr, OsString};
    use std::io;
    use std::mem::zeroed;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Component, Path};

    pub fn id(path: &Path) -> io::Result<FileId> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(FileId {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    pub fn is_mine(path: &Path) -> io::Result<bool> {
        let meta = std::fs::symlink_metadata(path)?;
        // SAFETY: no arguments, can't fail.
        Ok(meta.uid() == unsafe { libc::geteuid() })
    }

    pub struct Dir {
        fd: OwnedFd,
        st: libc::stat,
    }

    impl Dir {
        pub fn open(path: &Path) -> io::Result<Dir> {
            if !path.is_absolute() {
                return Err(invalid("not an absolute path"));
            }
            let mut fd = open_dir(None, c"/")?;
            for part in path.components() {
                match part {
                    Component::RootDir => {}
                    // ELOOP or ENOTDIR when it's a link.
                    Component::Normal(name) => fd = open_dir(Some(&fd), &c(name)?)?,
                    _ => return Err(invalid("not a plain path")),
                }
            }
            let st = stat_fd(&fd)?;
            Ok(Dir { fd, st })
        }

        pub fn id(&self) -> FileId {
            id_of(&self.st)
        }

        pub fn is_mine(&self) -> bool {
            // SAFETY: no arguments, can't fail.
            self.st.st_uid == unsafe { libc::geteuid() }
        }

        pub fn edit_text(&self, name: &OsStr, old: Option<&str>, new: &str) -> io::Result<()> {
            use rustix::fs::{AtFlags, Mode, OFlags, linkat, openat, renameat, unlinkat};
            use std::fs::File;
            use std::io::{Read, Write};
            use std::os::unix::fs::PermissionsExt;
            let dir = &self.fd;
            let mut current = None;
            let mut bytes = String::new();
            if let Some(needle) = old {
                if needle.is_empty() {
                    return Err(invalid("old text must not be empty"));
                }
                let mut file = File::from(openat(
                    dir,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )?);
                let meta = file.metadata()?;
                if !meta.is_file()
                    || meta.nlink() != 1
                    || meta.len() > 4_194_304
                    || meta.permissions().readonly()
                {
                    return Err(invalid(
                        "expected a writable regular text file up to 4 MiB with one link",
                    ));
                }
                Read::by_ref(&mut file)
                    .take(4_194_305)
                    .read_to_string(&mut bytes)?;
                if bytes.len() > 4_194_304
                    || bytes.contains('\0')
                    || bytes.matches(needle).count() != 1
                {
                    return Err(invalid("old text must match exactly once in a text file"));
                }
                bytes = bytes.replacen(needle, new, 1);
                current = Some(meta);
            } else {
                bytes.push_str(new);
            }
            if bytes.len() > 4_194_304 || bytes.contains('\0') {
                return Err(invalid("expected text up to 4 MiB"));
            }
            let mut nonce = [0; 16];
            crate::random(&mut nonce).map_err(io::Error::other)?;
            let temp = format!(".pons-edit-{:032x}", u128::from_be_bytes(nonce));
            let mut file = File::from(openat(
                dir,
                temp.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )?);
            let result = (|| -> io::Result<()> {
                file.write_all(bytes.as_bytes())?;
                if let Some(meta) = current {
                    file.set_permissions(std::fs::Permissions::from_mode(meta.mode() & 0o777))?;
                    let now = stat_at(dir, &c(name)?)?;
                    if now.st_ino != meta.ino()
                        || now.st_size as u64 != meta.len()
                        || now.st_mtime != meta.mtime()
                    {
                        return Err(changed("file changed while editing"));
                    }
                    renameat(dir, temp.as_str(), dir, name)?;
                } else {
                    // linkat fails atomically if the destination now exists.
                    linkat(dir, temp.as_str(), dir, name, AtFlags::empty())?;
                }
                Ok(())
            })();
            let _ = unlinkat(dir, temp.as_str(), AtFlags::empty());
            result
        }
        pub fn open_child(&self, name: &OsStr) -> io::Result<Dir> {
            let fd = open_dir(Some(&self.fd), &c(name)?)?;
            let st = stat_fd(&fd)?;
            if st.st_dev != self.st.st_dev {
                return Err(changed("it is on another file system"));
            }
            Ok(Dir { fd, st })
        }

        pub fn make_child(&self, name: &OsStr) -> io::Result<Dir> {
            let cname = c(name)?;
            // SAFETY: an open folder and a valid C string.
            if unsafe { libc::mkdirat(self.fd.as_raw_fd(), cname.as_ptr(), 0o700) } != 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
            self.open_child(name)
        }

        pub fn names(&self) -> io::Result<Vec<OsString>> {
            names(&self.fd)
        }

        pub fn move_out(
            &self,
            parents: &[&OsStr],
            last: &OsStr,
            expect: FileId,
            to: &Dir,
            to_name: &OsStr,
        ) -> io::Result<()> {
            let mut held: Option<OwnedFd> = None;
            for part in parents {
                // ELOOP or ENOTDIR when a folder on the way is now a link.
                let next = open_dir(Some(held.as_ref().unwrap_or(&self.fd)), &c(part)?)?;
                held = Some(next);
            }
            let dir = held.as_ref().unwrap_or(&self.fd);
            let name = c(last)?;
            let st = stat_at(dir, &name)?;
            let kind = st.st_mode & libc::S_IFMT;
            if kind != libc::S_IFDIR && kind != libc::S_IFREG {
                return Err(changed("it is no longer a plain file or folder"));
            }
            if id_of(&st) != expect {
                return Err(changed("it was replaced"));
            }
            let to_name = c(to_name)?;
            match stat_at(&to.fd, &to_name) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "the destination exists",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            // SAFETY: open folders and valid C strings.
            let rc = unsafe {
                libc::renameat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    to.fd.as_raw_fd(),
                    to_name.as_ptr(),
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn remove(
            &self,
            name: &OsStr,
            expect: Option<FileId>,
            keep: Keep<'_>,
        ) -> io::Result<()> {
            remove_at(&self.fd, self.st.st_dev, &c(name)?, expect, keep)
        }

        pub fn remove_empty(&self, name: &OsStr) -> io::Result<()> {
            unlink_at(&self.fd, &c(name)?, libc::AT_REMOVEDIR)
        }

        pub fn prune(&self) -> io::Result<()> {
            prune_at(&self.fd, self.st.st_dev)
        }
    }

    /// [`super::Dir::prune`] of the open folder `dir`, on file system
    /// `device`.
    fn prune_at(dir: &OwnedFd, device: libc::dev_t) -> io::Result<()> {
        for n in names(dir)? {
            let name = c(&n)?;
            let st = stat_at(dir, &name)?;
            match st.st_mode & libc::S_IFMT {
                libc::S_IFREG => {}
                libc::S_IFDIR => {
                    if st.st_dev != device {
                        return Err(changed("it is on another file system (a mount)"));
                    }
                    // ELOOP or ENOTDIR if it became a link meanwhile.
                    let child = open_dir(Some(dir), &name)?;
                    if id_of(&stat_fd(&child)?) != id_of(&st) {
                        return Err(changed("it changed while it was being walked"));
                    }
                    prune_at(&child, device)?;
                }
                _ => unlink_at(dir, &name, 0)?,
            }
        }
        Ok(())
    }

    /// [`super::Dir::remove`] of `name` in the open folder `dir`, on file
    /// system `device`: a folder is opened (never through a link), checked
    /// to be what was just looked at, listed whole and its names checked
    /// before anything in it goes.
    fn remove_at(
        dir: &OwnedFd,
        device: libc::dev_t,
        name: &CStr,
        expect: Option<FileId>,
        keep: Keep<'_>,
    ) -> io::Result<()> {
        let st = stat_at(dir, name)?;
        if expect.is_some_and(|expect| id_of(&st) != expect) {
            return Err(changed("it was replaced"));
        }
        if st.st_mode & libc::S_IFMT != libc::S_IFDIR {
            // A file, or a link itself (never what it points to).
            return unlink_at(dir, name, 0);
        }
        if st.st_dev != device {
            return Err(changed("it is on another file system (a mount)"));
        }
        let child = open_dir(Some(dir), name)?;
        if id_of(&stat_fd(&child)?) != id_of(&st) {
            return Err(changed("it changed while it was being deleted"));
        }
        let names = names(&child)?;
        if let Some(reason) = names.iter().find_map(|n| keep(n)) {
            return Err(io::Error::other(reason));
        }
        for n in &names {
            remove_at(&child, device, &c(n)?, None, keep)?;
        }
        drop(child);
        unlink_at(dir, name, libc::AT_REMOVEDIR)
    }

    fn c(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name with a NUL byte"))
    }

    /// Open a folder (`at`-relative when given) without following a link
    /// in its last component.
    fn open_dir(at: Option<&OwnedFd>, name: &CStr) -> io::Result<OwnedFd> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: a valid C string and, when given, an open folder.
        let fd = unsafe {
            match at {
                Some(dir) => libc::openat(dir.as_raw_fd(), name.as_ptr(), flags),
                None => libc::open(name.as_ptr(), flags),
            }
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor nobody else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn stat_fd(fd: &OwnedFd) -> io::Result<libc::stat> {
        // SAFETY: plain old data, filled in by fstat.
        let mut st: libc::stat = unsafe { zeroed() };
        // SAFETY: an open descriptor and a stat to fill.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st)
    }

    fn stat_at(dir: &OwnedFd, name: &CStr) -> io::Result<libc::stat> {
        // SAFETY: plain old data, filled in by fstatat.
        let mut st: libc::stat = unsafe { zeroed() };
        // SAFETY: an open folder, a valid C string and a stat to fill.
        let rc = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st)
    }

    fn unlink_at(dir: &OwnedFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
        // SAFETY: an open folder and a valid C string.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The names in an open folder, read through a copy of its descriptor.
    fn names(dir: &OwnedFd) -> io::Result<Vec<OsString>> {
        // SAFETY: duplicating an open descriptor; the stream owns the copy.
        let fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor, the stream's from here on.
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: still ours, since fdopendir failed.
            unsafe { libc::close(fd) };
            return Err(e);
        }
        // The copy shares its read position with the original: start over.
        // SAFETY: an open stream.
        unsafe { libc::rewinddir(stream) };
        let mut out = Vec::new();
        let read = loop {
            set_errno(0);
            // SAFETY: an open stream.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                let e = io::Error::last_os_error();
                break match e.raw_os_error() {
                    Some(0) | None => Ok(()),
                    Some(_) => Err(e),
                };
            }
            // SAFETY: valid until the next readdir; `d_name` ends in NUL.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                out.push(OsString::from_vec(name.to_vec()));
            }
        };
        // SAFETY: an open stream, closed once (its descriptor with it).
        unsafe { libc::closedir(stream) };
        read.map(|()| out)
    }

    /// Clear errno, so the end of a listing tells from an error.
    fn set_errno(value: libc::c_int) {
        // SAFETY: this thread's errno.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        unsafe {
            *libc::__error() = value;
        }
        // SAFETY: this thread's errno.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe {
            *libc::__errno_location() = value;
        }
        // Elsewhere a stale errno fails the listing: deleting nothing.
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android"
        )))]
        let _ = value;
    }

    // `st_dev` is signed on some platforms and already u64 on others.
    #[allow(clippy::unnecessary_cast)]
    fn id_of(st: &libc::stat) -> FileId {
        FileId {
            device: st.st_dev as u64,
            inode: st.st_ino as u64,
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{FileId, Keep};
    use std::ffi::{OsStr, OsString};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, READ_CONTROL,
    };

    /// The entry itself (a reparse point isn't followed), folders too.
    fn open(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    pub fn id(path: &Path) -> io::Result<FileId> {
        let file = open(path)?;
        // SAFETY: plain old data, filled in below.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: an open handle and a struct to fill.
        crate::win::check(unsafe {
            GetFileInformationByHandle(crate::win::raw(&file), &mut info)
        })?;
        Ok(FileId {
            device: u64::from(info.dwVolumeSerialNumber),
            inode: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    pub fn is_mine(path: &Path) -> io::Result<bool> {
        let file = open(path)?;
        Ok(crate::win::file_owner_sid(&file)? == crate::win::user_sid()?)
    }

    /// Windows has no `openat`, so a folder can't be held the way cleanup
    /// needs: none ever is.
    pub enum Dir {}

    impl Dir {
        pub fn open(_: &Path) -> io::Result<Dir> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cleaning build output isn't supported on Windows yet",
            ))
        }

        pub fn id(&self) -> FileId {
            match *self {}
        }

        pub fn is_mine(&self) -> bool {
            match *self {}
        }

        pub fn open_child(&self, _: &OsStr) -> io::Result<Dir> {
            match *self {}
        }

        pub fn make_child(&self, _: &OsStr) -> io::Result<Dir> {
            match *self {}
        }

        pub fn names(&self) -> io::Result<Vec<OsString>> {
            match *self {}
        }

        pub fn move_out(
            &self,
            _: &[&OsStr],
            _: &OsStr,
            _: FileId,
            _: &Dir,
            _: &OsStr,
        ) -> io::Result<()> {
            match *self {}
        }

        pub fn remove(&self, _: &OsStr, _: Option<FileId>, _: Keep<'_>) -> io::Result<()> {
            match *self {}
        }

        pub fn remove_empty(&self, _: &OsStr) -> io::Result<()> {
            match *self {}
        }

        pub fn prune(&self) -> io::Result<()> {
            match *self {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probing_case_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let ignores = ignores_case(tmp.path()).unwrap();
        // Linux file systems are case-sensitive; macOS and Windows default
        // to case-insensitive ones (a tester may have changed that).
        if cfg!(target_os = "linux") {
            assert!(!ignores);
        }
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_read_only_probe_agrees_with_the_writing_one() {
        let tmp = tempfile::tempdir().unwrap();
        // Nothing to look up: no answer.
        assert_eq!(ignores_case_read_only(tmp.path()), None);
        std::fs::write(tmp.path().join("123"), "").unwrap();
        assert_eq!(ignores_case_read_only(tmp.path()), None);
        std::fs::write(tmp.path().join("repo"), "").unwrap();
        let ignores = ignores_case(tmp.path()).unwrap();
        assert_eq!(ignores_case_read_only(tmp.path()), Some(ignores));
        assert_eq!(
            ignores_case_read_only(&tmp.path().join("missing")),
            None,
            "an unreadable folder answers nothing"
        );
    }

    #[cfg(unix)]
    fn dir(path: &Path) -> Dir {
        Dir::open(&std::fs::canonicalize(path).unwrap()).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn moves_a_checked_entry_and_nothing_else() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lane");
        let trash = tmp.path().join("trash");
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::write(root.join("target/debug/app"), "x").unwrap();
        assert!(is_mine(&root).unwrap());
        let (lane, to) = (dir(&root), dir(&trash));
        assert!(lane.is_mine());
        assert_eq!(lane.id(), id(&root).unwrap());
        let entry = id(&root.join("target/debug")).unwrap();
        let rel = [OsStr::new("target"), OsStr::new("debug")];

        // A different identity: refused, nothing moves.
        let other = id(&root.join("target")).unwrap();
        assert!(lane.move_out(&rel, other, &to, OsStr::new("1")).is_err());
        assert!(root.join("target/debug/app").exists());
        // `..` is never a name.
        let up = [OsStr::new(".."), OsStr::new("debug")];
        assert!(lane.move_out(&up, entry, &to, OsStr::new("1")).is_err());

        lane.move_out(&rel, entry, &to, OsStr::new("1")).unwrap();
        assert!(!root.join("target/debug").exists());
        assert!(trash.join("1/app").exists());
        // Never over something already there.
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        let again = id(&root.join("target/debug")).unwrap();
        assert!(lane.move_out(&rel, again, &to, OsStr::new("1")).is_err());
    }

    /// A backslash is an ordinary character in a Unix name.
    #[cfg(unix)]
    #[test]
    fn a_backslash_is_part_of_a_unix_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lane");
        let trash = tmp.path().join("trash");
        std::fs::create_dir_all(root.join("dist/back\\slash")).unwrap();
        std::fs::create_dir_all(&trash).unwrap();
        let entry = id(&root.join("dist/back\\slash")).unwrap();
        let rel = [OsStr::new("dist"), OsStr::new("back\\slash")];
        dir(&root)
            .move_out(&rel, entry, &dir(&trash), OsStr::new("a\\b"))
            .unwrap();
        assert!(trash.join("a\\b").is_dir());
        assert!(plain(OsStr::new("a/b")).is_err());
        assert!(plain(OsStr::new("..")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_fails_the_move() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lane");
        let outside = tmp.path().join("outside");
        let trash = tmp.path().join("trash");
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(outside.join("debug")).unwrap();
        std::fs::create_dir_all(&trash).unwrap();
        let (lane, to) = (dir(&root), dir(&trash));
        let planned = id(&root.join("target/debug")).unwrap();
        // After planning, `target` becomes a link out of the lane.
        std::fs::rename(root.join("target"), tmp.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("target")).unwrap();
        let rel = [OsStr::new("target"), OsStr::new("debug")];
        assert!(lane.move_out(&rel, planned, &to, OsStr::new("1")).is_err());
        // Even with the outside entry's own identity.
        let theirs = id(&outside.join("debug")).unwrap();
        assert!(lane.move_out(&rel, theirs, &to, OsStr::new("1")).is_err());
        assert!(outside.join("debug").is_dir());
    }

    /// A folder is reached from `/` without links: a link anywhere on the
    /// path (not just at its end) fails the open, as does a child that is
    /// a link.
    #[cfg(unix)]
    #[test]
    fn folders_are_reached_without_links() {
        let tmp = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(real.join("lanes/.pons-trash")).unwrap();
        std::os::unix::fs::symlink(real.join("lanes"), real.join("alias")).unwrap();
        assert!(Dir::open(&real.join("lanes/.pons-trash")).is_ok());
        assert!(Dir::open(&real.join("alias/.pons-trash")).is_err());
        assert!(Dir::open(&real.join("alias")).is_err());
        assert!(Dir::open(Path::new("relative")).is_err());
        let top = Dir::open(&real).unwrap();
        assert!(top.open_child(OsStr::new("alias")).is_err());
        let made = top.make_child(OsStr::new("made")).unwrap();
        assert!(made.is_mine());
        assert_eq!(top.make_child(OsStr::new("made")).unwrap().id(), made.id());
        let mut names = top.names().unwrap();
        names.sort();
        assert_eq!(names, ["alias", "lanes", "made"]);
        assert!(top.remove_empty(OsStr::new("lanes")).is_err());
        top.remove_empty(OsStr::new("made")).unwrap();
        assert!(!real.join("made").exists());
    }

    /// Deleting never follows a link (it removes the link) and stops at a
    /// folder holding a name it must keep, leaving that folder and the ones
    /// above it.
    #[cfg(unix)]
    #[test]
    fn removal_never_follows_links_and_keeps_what_it_must() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(tmp.path()).unwrap();
        let outside = real.join("outside");
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::write(outside.join("sub/precious"), "kept").unwrap();
        let trash = real.join("trash");
        std::fs::create_dir_all(trash.join("1/deep/deeper")).unwrap();
        std::fs::write(trash.join("1/deep/deeper/file"), "x").unwrap();
        symlink(&outside, trash.join("1/to-outside")).unwrap();
        symlink(outside.join("sub"), trash.join("1/deep/to-sub")).unwrap();
        std::fs::write(trash.join("2"), "a file").unwrap();
        std::fs::create_dir_all(trash.join("3/pkg/.git")).unwrap();
        std::fs::write(trash.join("3/pkg/.git/HEAD"), "ref").unwrap();
        std::fs::write(trash.join("3/pkg/index.js"), "x").unwrap();

        let keep = |name: &OsStr| (name == ".git").then(|| "it holds .git".to_owned());
        let dir = Dir::open(&trash).unwrap();
        // Only the entry it was told about goes.
        let other = id(&trash.join("2")).unwrap();
        let err = dir.remove(OsStr::new("1"), Some(other), &keep).unwrap_err();
        assert!(err.to_string().contains("replaced"), "{err}");
        assert!(trash.join("1/deep/deeper/file").exists());
        let one = id(&trash.join("1")).unwrap();
        dir.remove(OsStr::new("1"), Some(one), &keep).unwrap();
        dir.remove(OsStr::new("2"), None, &keep).unwrap();
        assert!(!trash.join("1").exists() && !trash.join("2").exists());
        assert_eq!(
            std::fs::read_to_string(outside.join("sub/precious")).unwrap(),
            "kept"
        );
        let err = dir.remove(OsStr::new("3"), None, &keep).unwrap_err();
        assert!(err.to_string().contains(".git"), "{err}");
        assert!(trash.join("3/pkg/.git/HEAD").exists());
        assert!(trash.join("3/pkg/index.js").exists());
        // A name it must keep is never removed, even at the top.
        assert!(dir.remove(OsStr::new(".git"), None, &keep).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn prune_drops_links_at_any_depth_without_following_them() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tree");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::write(outside.join("sub/precious"), "kept").unwrap();
        std::fs::write(root.join("a/b/file"), "x").unwrap();
        symlink(&outside, root.join("top")).unwrap();
        symlink(&outside, root.join("a/b/deep")).unwrap();
        symlink("../b/file", root.join("a/rel")).unwrap();
        symlink(root.join("nowhere"), root.join("a/dangling")).unwrap();
        let dir = dir(&root);
        dir.prune().unwrap();
        for gone in ["top", "a/b/deep", "a/rel", "a/dangling"] {
            assert!(
                std::fs::symlink_metadata(root.join(gone)).is_err(),
                "{gone}"
            );
        }
        assert_eq!(std::fs::read_to_string(root.join("a/b/file")).unwrap(), "x");
        assert_eq!(
            std::fs::read_to_string(outside.join("sub/precious")).unwrap(),
            "kept"
        );
    }

    #[cfg(windows)]
    #[test]
    fn folders_cant_be_held_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let err = Dir::open(tmp.path()).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }
}

//! Named pipes. Any process on the machine can look a pipe up by name, so:
//!
//! - The pipe's access list lets in only the user `ponsd` runs as, and
//!   clients on other machines are refused.
//! - Another process could make a pipe with our name first and wait for
//!   `pons` to connect. `ponsd` creates its pipe as the name's *first
//!   instance*, so it fails instead of joining someone else's, and `pons`
//!   checks that the pipe it reached belongs to its own user before sending
//!   anything (nobody but an administrator can make a pipe owned by someone
//!   else). The connection lets the other end identify the user, not act as
//!   them.

use std::ffi::{OsString, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY};
use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

use crate::win::{OwnerOnly, owner_sid, user_sid};

const PIPES: &str = r"\\.\pipe\";
/// How long a client waits for the listener to be ready for another one.
const BUSY_WAIT: Duration = Duration::from_secs(5);

/// `\\.\pipe\pons-<SID>`: the SID, because two accounts (one local, one in a
/// domain) can have the same name.
pub(super) fn default_pipe() -> Option<PathBuf> {
    Some(PathBuf::from(format!("{PIPES}pons-{}", user_sid().ok()?)))
}

/// The pipe for an address: itself if it is a pipe, else (a file path, as
/// `$PONS_SOCKET` is elsewhere) one named after the path.
fn pipe_name(address: &Path) -> io::Result<OsString> {
    let text = address.to_string_lossy();
    if text.to_ascii_lowercase().starts_with(PIPES) {
        return Ok(address.as_os_str().to_owned());
    }
    use sha2::Digest as _;
    let path = std::path::absolute(address)?;
    let key = path.to_string_lossy().to_lowercase().replace('/', "\\");
    let hash = sha2::Sha256::digest(key.as_bytes());
    let hash: String = hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{PIPES}pons-{}-{hash}", user_sid()?).into())
}

pub enum Stream {
    Client(NamedPipeClient),
    Server(NamedPipeServer),
}

/// The process on the other end of an accepted connection, as the OS says
/// (not as the client says). `None` for a client's end of the pipe.
pub fn peer_pid(stream: &Stream) -> Option<u32> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    let Stream::Server(server) = stream else {
        return None;
    };
    let mut pid = 0u32;
    // SAFETY: a live pipe handle and a place for the pid.
    let ok = unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) };
    (ok != 0 && pid != 0).then_some(pid)
}

pub type ReadHalf = tokio::io::ReadHalf<Stream>;
pub type WriteHalf = tokio::io::WriteHalf<Stream>;

pub fn split(stream: Stream) -> (ReadHalf, WriteHalf) {
    tokio::io::split(stream)
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let polled = match self.get_mut() {
            Stream::Client(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Server(s) => Pin::new(s).poll_read(cx, buf),
        };
        match polled {
            // The other end closed: end of input, as on a socket.
            Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe => Poll::Ready(Ok(())),
            other => other,
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Stream::Client(s) => Pin::new(s).poll_write(cx, buf),
            Stream::Server(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Client(s) => Pin::new(s).poll_flush(cx),
            Stream::Server(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Client(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Server(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub async fn connect(address: &Path) -> io::Result<Stream> {
    let name = pipe_name(address)?;
    let deadline = tokio::time::Instant::now() + BUSY_WAIT;
    let client = loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Ok(client) => break client,
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    };
    let owner = owner_sid(&client)?;
    if owner != user_sid()? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the pipe {} belongs to another user ({owner}), not to your ponsd; nothing was sent",
                name.to_string_lossy()
            ),
        ));
    }
    Ok(Stream::Client(client))
}

pub struct Listener {
    name: OsString,
    access: OwnerOnly,
    /// The instance the next client gets.
    next: NamedPipeServer,
}

fn instance(name: &OsString, access: &OwnerOnly, first: bool) -> io::Result<NamedPipeServer> {
    let mut attributes = access.attributes();
    // SAFETY: a SECURITY_ATTRIBUTES whose descriptor outlives the call.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, &mut attributes as *mut _ as *mut c_void)
    }
}

impl Listener {
    /// Listen on `address`. Refuses if anyone, another `ponsd` or not,
    /// already has a pipe with its name.
    pub async fn bind(address: &Path) -> io::Result<Self> {
        let name = pipe_name(address)?;
        let access = OwnerOnly::file()?;
        let shown = name.to_string_lossy().into_owned();
        match instance(&name, &access, true) {
            Ok(next) => Ok(Self { name, access, next }),
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                let message = match connect(address).await {
                    Ok(_) => format!("another ponsd is already listening on {shown}"),
                    Err(e) => format!(
                        "another process already has the pipe {shown}, and it isn't your ponsd ({e}); ponsd won't start while it's there"
                    ),
                };
                Err(io::Error::new(io::ErrorKind::AddrInUse, message))
            }
            Err(e) => Err(io::Error::new(
                e.kind(),
                format!("creating the pipe {shown}: {e}"),
            )),
        }
    }

    /// The next client. Cancel safe.
    pub async fn accept(&mut self) -> io::Result<Stream> {
        let connected = self.next.connect().await;
        // The next instance first: there's always one, so the name is never
        // free for another process to take. After a failure it also replaces
        // one that may never work again.
        let next = instance(&self.name, &self.access, false)
            .map(|next| std::mem::replace(&mut self.next, next));
        match connected.and(next) {
            Ok(stream) => Ok(Stream::Server(stream)),
            Err(e) => {
                // It could fail again at once.
                tokio::time::sleep(Duration::from_millis(100)).await;
                Err(e)
            }
        }
    }

    pub fn close(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_map_to_the_users_own_pipes() {
        let sid = user_sid().unwrap();
        assert!(sid.starts_with("S-1-"));
        let default = default_pipe().unwrap();
        assert_eq!(pipe_name(&default).unwrap(), default.as_os_str());
        let a = pipe_name(Path::new(r"C:\x\ponsd.sock")).unwrap();
        assert_eq!(a, pipe_name(Path::new("c:/X/ponsd.sock")).unwrap());
        assert_ne!(a, pipe_name(Path::new(r"C:\y\ponsd.sock")).unwrap());
        assert!(a.to_string_lossy().contains(&sid));
    }

    /// A pipe someone else made first: `ponsd` won't join it. (Being owned
    /// by another user, which `connect` refuses, needs a second account.)
    #[tokio::test]
    async fn a_name_taken_first_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let address = tmp.path().join("ponsd.sock");
        let _squatter = ServerOptions::new()
            .create(pipe_name(&address).unwrap())
            .unwrap();
        assert!(Listener::bind(&address).await.is_err());
    }

    #[tokio::test]
    async fn our_pipe_is_owned_by_current_user() {
        let tmp = tempfile::tempdir().unwrap();
        let address = tmp.path().join("ponsd.sock");
        let listener = Listener::bind(&address).await.unwrap();
        assert_eq!(owner_sid(&listener.next).unwrap(), user_sid().unwrap());
    }
}

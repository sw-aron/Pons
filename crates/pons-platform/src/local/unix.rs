use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use tokio::net::{UnixListener, UnixStream};

pub type Stream = UnixStream;
pub type ReadHalf = tokio::net::unix::OwnedReadHalf;
pub type WriteHalf = tokio::net::unix::OwnedWriteHalf;

pub fn split(stream: Stream) -> (ReadHalf, WriteHalf) {
    stream.into_split()
}

/// The process on the other end of an accepted connection, as the OS says
/// (not as the client says). `None` where the OS doesn't tell.
pub fn peer_pid(stream: &Stream) -> Option<u32> {
    let pid = stream.peer_cred().ok()?.pid()?;
    u32::try_from(pid).ok().filter(|pid| *pid != 0)
}

pub async fn connect(address: &Path) -> io::Result<Stream> {
    UnixStream::connect(address).await
}

pub struct Listener {
    inner: UnixListener,
    path: PathBuf,
}

impl Listener {
    /// Listen on `address`, refusing if another daemon is serving it and
    /// cleaning up a stale socket file otherwise.
    pub async fn bind(address: &Path) -> io::Result<Self> {
        let context = |what: &str, path: &Path| {
            let what = format!("{what} {}", path.display());
            move |e: io::Error| io::Error::new(e.kind(), format!("{what}: {e}"))
        };
        if let Some(parent) = address.parent() {
            std::fs::create_dir_all(parent).map_err(context("creating", parent))?;
        }
        if address.exists() {
            if connect(address).await.is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!(
                        "another ponsd is already listening on {}",
                        address.display()
                    ),
                ));
            }
            std::fs::remove_file(address).map_err(context("removing stale", address))?;
        }
        let inner = UnixListener::bind(address).map_err(context("binding", address))?;
        // Only this user may talk to the daemon.
        std::fs::set_permissions(address, std::fs::Permissions::from_mode(0o600))
            .map_err(context("restricting", address))?;
        Ok(Self {
            inner,
            path: address.to_owned(),
        })
    }

    /// The next client. Cancel safe.
    pub async fn accept(&mut self) -> io::Result<Stream> {
        self.inner.accept().await.map(|(stream, _)| stream)
    }

    /// Stop listening and remove the socket file.
    pub fn close(self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

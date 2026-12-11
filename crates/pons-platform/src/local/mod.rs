//! How `pons` talks to `ponsd` on the same machine: a Unix socket, or a
//! named pipe on Windows. Both carry the same newline-delimited JSON, and
//! both are the current user's only.

use std::path::{Path, PathBuf};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{Listener, ReadHalf, Stream, WriteHalf, connect, peer_pid, split};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{Listener, ReadHalf, Stream, WriteHalf, connect, peer_pid, split};

/// Where `ponsd` listens unless told otherwise: `ponsd.sock` in `pons_dir`
/// (`~/.pons`), or on Windows the pipe `\\.\pipe\pons-<the user's SID>`.
pub fn default_address(pons_dir: &Path) -> PathBuf {
    let socket = pons_dir.join("ponsd.sock");
    #[cfg(windows)]
    let socket = windows::default_pipe().unwrap_or(socket);
    socket
}

/// Whether something accepts connections on the Unix socket at `address`
/// now (blocking; for sockets other programs serve, like sccache's). Never
/// on Windows, where nothing Pons starts serves one.
pub fn unix_socket_serving(address: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(address).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = address;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    fn block_on<F: Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    async fn echo_lines(stream: Stream) {
        let (read, mut write) = split(stream);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            write
                .write_all(format!("{line}!\n").as_bytes())
                .await
                .unwrap();
        }
    }

    #[test]
    fn clients_talk_to_the_listener() {
        let tmp = tempfile::tempdir().unwrap();
        let address = tmp.path().join("ponsd.sock");
        block_on(async {
            assert!(connect(&address).await.is_err());
            let mut listener = Listener::bind(&address).await.unwrap();
            tokio::spawn(async move {
                loop {
                    let stream = listener.accept().await.unwrap();
                    tokio::spawn(echo_lines(stream));
                }
            });
            // Two at once, and a line far bigger than a pipe's buffer.
            let mut clients = Vec::new();
            for _ in 0..2 {
                clients.push(split(connect(&address).await.unwrap()));
            }
            for (read, write) in &mut clients {
                let big = "x".repeat(300_000);
                let mut reply = String::new();
                let mut read = BufReader::new(read);
                let line = format!("{big}\n");
                let (sent, got) =
                    tokio::join!(write.write_all(line.as_bytes()), read.read_line(&mut reply));
                sent.unwrap();
                got.unwrap();
                assert_eq!(reply, format!("{big}!\n"));
            }
        });
    }

    #[test]
    fn the_listener_sees_which_process_connected() {
        let tmp = tempfile::tempdir().unwrap();
        let address = tmp.path().join("ponsd.sock");
        block_on(async {
            let mut listener = Listener::bind(&address).await.unwrap();
            let (accepted, _client) = tokio::join!(listener.accept(), connect(&address));
            let pid = peer_pid(&accepted.unwrap());
            assert_eq!(pid, Some(std::process::id()));
            let exe = crate::process::exe_of(pid.unwrap()).unwrap();
            assert_eq!(
                exe.canonicalize().unwrap(),
                std::env::current_exe().unwrap().canonicalize().unwrap()
            );
        });
    }

    #[test]
    fn a_second_listener_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let address = tmp.path().join("ponsd.sock");
        block_on(async {
            let mut first = Listener::bind(&address).await.unwrap();
            tokio::spawn(async move {
                let stream = first.accept().await.unwrap();
                echo_lines(stream).await;
                std::future::pending::<()>().await;
                drop(first);
            });
            let err = Listener::bind(&address).await.err().unwrap();
            assert!(err.to_string().contains("already listening"), "{err}");
        });
    }
}

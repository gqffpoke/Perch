//! Same-user local IPC with bounded versioned frames.
//!
//! Windows uses local-only named pipes, Linux abstract Unix-domain sockets
//! (no stale filesystem endpoint after a crash). Both processes authenticate
//! their peer before any application data is exchanged. Requests are never
//! replayed; when the connection fails the caller must reconcile state.
use interprocess::local_socket::{
    GenericNamespaced, ListenerOptions, Name,
    tokio::{Stream, prelude::*},
};
use std::{
    io::{self, ErrorKind},
    path::Path,
    sync::Arc,
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    runtime::Builder,
    sync::{Semaphore, watch},
    time::timeout,
};

const MAGIC: &[u8; 8] = b"PERCH\x00\x01\n";
const MAX_REQUEST: usize = 1024 * 1024;
const MAX_REPLY: usize = 64 * 1024 * 1024;
const HANDSHAKE: Duration = Duration::from_secs(5);
const COMMAND: Duration = Duration::from_secs(600);

fn endpoint(dir: &Path) -> io::Result<Name<'static>> {
    let path = dir.canonicalize()?;
    #[cfg(windows)]
    let path = path.as_os_str().to_ascii_lowercase();
    let hash = blake3::hash(path.as_os_str().as_encoded_bytes());
    let name = format!("perch-{}", hash.to_hex());
    Ok(name.to_ns_name::<GenericNamespaced>()?.into_owned())
}

#[cfg(windows)]
fn sid(pid: u32) -> io::Result<String> {
    use winsafe::{self as w, co};
    let process = w::HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, pid)
        .map_err(io::Error::other)?;
    let token = process
        .OpenProcessToken(co::TOKEN::QUERY)
        .map_err(io::Error::other)?;
    let user = token
        .GetTokenInformation(co::TOKEN_INFORMATION_CLASS::User)
        .map_err(io::Error::other)?;
    let w::TokenInfo::User(user) = user else {
        return Err(ErrorKind::PermissionDenied.into());
    };
    let id = user.User.Sid().ok_or(ErrorKind::PermissionDenied)?;
    w::ConvertSidToStringSid(id).map_err(io::Error::other)
}

fn listener(name: Name<'static>) -> io::Result<LocalSocketListener> {
    let options = ListenerOptions::new().name(name);
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::{
            local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
        };
        let grant = format!("D:P(A;;GA;;;{})", sid(std::process::id())?);
        let acl = widestring::U16CString::from_str(&grant).map_err(io::Error::other)?;
        options.security_descriptor(SecurityDescriptor::deserialize(&acl)?)
    };
    options.create_tokio()
}

fn verify(stream: &Stream) -> io::Result<()> {
    let peer = stream.peer_creds()?;
    #[cfg(unix)]
    let allowed = peer.euid() == Some(rustix::process::geteuid().as_raw());
    #[cfg(windows)]
    let allowed = sid(peer.pid().ok_or(ErrorKind::PermissionDenied)?)? == sid(std::process::id())?;
    if !allowed {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

async fn magic(stream: &mut Stream) -> io::Result<()> {
    let mut header = [0; 8];
    stream.read_exact(&mut header).await?;
    if &header != MAGIC {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "incompatible Perch IPC version",
        ));
    }
    Ok(())
}

async fn receive(stream: &mut Stream, max: usize) -> io::Result<String> {
    let len = stream.read_u32().await? as usize;
    if len > max {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "oversized IPC message",
        ));
    }
    let mut buffer = vec![0; len];
    stream.read_exact(&mut buffer).await?;
    String::from_utf8(buffer).map_err(|_| ErrorKind::InvalidData.into())
}

async fn send(stream: &mut Stream, text: &str, max: usize) -> io::Result<()> {
    if text.len() > max {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "oversized IPC message",
        ));
    }
    stream.write_u32(text.len() as u32).await?;
    stream.write_all(text.as_bytes()).await?;
    stream.flush().await
}

async fn handle(
    mut stream: Stream,
    f: Arc<impl Fn(String) -> String + Send + Sync + 'static>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    verify(&stream)?;
    let req = tokio::select! {
        biased;
        request = timeout(HANDSHAKE, async {
            magic(&mut stream).await?;
            stream.write_all(MAGIC).await?;
            receive(&mut stream, MAX_REQUEST).await
        }) => request??,
        _ = shutdown.wait_for(|stopped| *stopped) => return Ok(()),
    };
    let answer = tokio::task::spawn_blocking(move || f(req))
        .await
        .map_err(io::Error::other)?;
    timeout(
        Duration::from_secs(30),
        send(&mut stream, &answer, MAX_REPLY),
    )
    .await?
}

/// Owns the listener. Drop it before releasing the profile lock.
pub struct Server {
    shutdown: watch::Sender<bool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    /// Signal the listener to stop accepting requests and abandon incomplete
    /// handshakes. Already dispatched commands are not interrupted or replayed.
    /// This is nonblocking; dropping the server waits for dispatched replies.
    pub fn stop_accepting(&self) {
        self.shutdown.send_replace(true);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop_accepting();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Start a listener for an existing data directory on a dedicated runtime.
/// Hold a [profile lock](crate::ProfileLock) for its entire lifetime. The
/// handler may run concurrently; queue writes through the application owner.
///
/// # Errors
/// Returns startup errors, including an occupied endpoint or invalid path.
pub fn serve(
    data_dir: &Path,
    handler: impl Fn(String) -> String + Send + Sync + 'static,
) -> io::Result<Server> {
    let name = endpoint(data_dir)?;
    let (ready, startup) = std::sync::mpsc::sync_channel(1);
    let (tx, mut rx) = watch::channel(false);
    let runtime = Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(8)
        .build()?;
    let worker = thread::Builder::new()
        .name("perch-ipc".into())
        .spawn(move || {
            runtime.block_on(async move {
                let socket = match listener(name) {
                    Ok(server) => server,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                let callback = Arc::new(handler);
                let limit = Arc::new(Semaphore::new(8));
                let shutdown = rx.clone();
                loop {
                    tokio::select! {
                        biased;
                        _=rx.wait_for(|stopped| *stopped)=>break,
                        connection=socket.accept()=>{
                            let Ok(stream) = connection else {
                                tokio::time::sleep(Duration::from_millis(50)).await;continue;
                            };
                            let Ok(permit)=limit.clone().try_acquire_owned() else {continue;};
                            let callback=callback.clone();
                            let shutdown=shutdown.clone();
                            tokio::spawn(async move{
                                let _permit=permit;
                                let _=handle(stream,callback,shutdown).await;
                            });
                        }
                    }
                }
                // Stop admission first, then wait for every accepted request,
                // including its reply, before the profile lock is released.
                drop(socket);
                let _drained = limit.acquire_many(8).await;
            });
        })?;
    startup.recv().map_err(io::Error::other)??;
    Ok(Server {
        shutdown: tx,
        worker: Some(worker),
    })
}

/// Submit a single framed request without retrying or falling back to a DB write.
/// A blocking call; use a worker thread when called by a UI.
///
/// # Errors
/// Returns transport, version, size and timeout errors, never the request content.
pub fn request(data_dir: &Path, request: &str) -> io::Result<String> {
    thread::scope(|scope| {
        scope
            .spawn(move || {
                Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(request_async(data_dir, request))
            })
            .join()
            .map_err(|_| io::Error::other("IPC transport failed"))?
    })
}

/// Async variant for Tokio callers. Losing the connection or dropping this
/// future does not cancel commands already dispatched by the reader. Use the
/// application's job API for cancellation; never retry by writing directly.
///
/// # Errors
/// Returns transport, version, size and timeout errors, never the request body.
pub async fn request_async(data_dir: &Path, request: &str) -> io::Result<String> {
    if request.len() > MAX_REQUEST {
        return Err(ErrorKind::InvalidInput.into());
    }
    let name = endpoint(data_dir)?;
    let mut stream = timeout(HANDSHAKE, async {
        let mut stream = Stream::connect(name).await?;
        verify(&stream)?;
        stream.write_all(MAGIC).await?;
        magic(&mut stream).await?;
        send(&mut stream, request, MAX_REQUEST).await?;
        Ok::<_, io::Error>(stream)
    })
    .await??;
    timeout(COMMAND, receive(&mut stream, MAX_REPLY)).await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn shutdown_closes_incomplete_frames_without_dispatch() {
        let profile = tempdir().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let server = serve(profile.path(), move |request| {
            tx.send(request).unwrap();
            "ok".to_owned()
        })
        .unwrap();
        assert_eq!(request_async(profile.path(), "ready").await.unwrap(), "ok");
        assert_eq!(rx.recv().unwrap(), "ready");
        let mut pending = Stream::connect(endpoint(profile.path()).unwrap())
            .await
            .unwrap();
        pending.write_all(MAGIC).await.unwrap();
        magic(&mut pending).await.unwrap();
        pending.write_u32(1000).await.unwrap();
        pending.flush().await.unwrap();
        server.stop_accepting();
        let disconnected = timeout(Duration::from_secs(2), receive(&mut pending, MAX_REPLY))
            .await
            .expect("stop closes unfinished handshake without waiting for its deadline");
        assert!(disconnected.is_err());
        drop(server);
        assert!(request_async(profile.path(), "closed").await.is_err());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn bad_version_and_early_disconnect_do_not_dispatch() {
        let profile = tempdir().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let _server = serve(profile.path(), move |request| {
            tx.send(request).unwrap();
            "ok".to_owned()
        })
        .unwrap();
        let mut bad = Stream::connect(endpoint(profile.path()).unwrap())
            .await
            .unwrap();
        bad.write_all(b"PERCH\x00\x02\n").await.unwrap();
        assert!(timeout(HANDSHAKE, magic(&mut bad)).await.unwrap().is_err());
        let mut early = Stream::connect(endpoint(profile.path()).unwrap())
            .await
            .unwrap();
        early.write_all(MAGIC).await.unwrap();
        magic(&mut early).await.unwrap();
        early.write_u32(1000).await.unwrap();
        early.flush().await.unwrap();
        drop(early);
        // Keep the reactor running while the named pipe drains on Windows.
        let path = profile.path().to_owned();
        let answer = tokio::task::spawn_blocking(move || request(&path, "valid"))
            .await
            .unwrap();
        assert_eq!(answer.unwrap(), "ok");
        assert_eq!(rx.recv().unwrap(), "valid");
        assert!(rx.try_recv().is_err());
    }
}

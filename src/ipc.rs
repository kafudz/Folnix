//! Single-instance IPC for the Rust file manager.
//!
//! The transport is a Unix stream socket with the same family of hardening
//! requirements as the target C implementation: newline framing survives split
//! reads, every record/request is bounded, malformed control bytes are
//! discarded, and a bad peer can never abort the application.
//!
//! The first two records are the peer working directory and screen number;
//! remaining records are command-line arguments for the live instance.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

pub const MAX_RECORD_BYTES: usize = 1024 * 1024;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ARGUMENTS: usize = 4096;
const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_IPC_WORKERS: usize = 16;
const MAX_IPC_QUEUE: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    RequestTooLarge,
    RecordTooLarge,
    TooManyArguments,
    InvalidControlByte,
    InvalidUtf8,
    MissingFinalNewline,
    InvalidScreen,
}

impl IpcError {
    pub fn as_io_error(&self) -> io::Error {
        let kind = match self {
            Self::RequestTooLarge
            | Self::RecordTooLarge
            | Self::TooManyArguments
            | Self::InvalidScreen => io::ErrorKind::InvalidData,
            Self::InvalidControlByte | Self::InvalidUtf8 | Self::MissingFinalNewline => {
                io::ErrorKind::InvalidInput
            }
        };
        io::Error::new(kind, format!("{self:?}"))
    }
}

/// Encode arguments as one UTF-8 argument per newline-delimited record.
/// The protocol rejects newline/control characters rather than ambiguously
/// splitting a path into several commands.
pub fn encode_arguments(arguments: &[String]) -> Result<Vec<u8>, IpcError> {
    if arguments.is_empty() {
        return Err(IpcError::InvalidControlByte);
    }
    if arguments.len() > MAX_ARGUMENTS {
        return Err(IpcError::TooManyArguments);
    }

    let mut output = Vec::new();
    for argument in arguments {
        if argument.is_empty() {
            return Err(IpcError::InvalidControlByte);
        }
        if argument.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(IpcError::InvalidControlByte);
        }
        if argument.len() > MAX_RECORD_BYTES {
            return Err(IpcError::RecordTooLarge);
        }
        output.extend_from_slice(argument.as_bytes());
        output.push(b'\n');
        if output.len() > MAX_REQUEST_BYTES {
            return Err(IpcError::RequestTooLarge);
        }
    }
    Ok(output)
}

pub fn decode_arguments(request: &[u8]) -> Result<Vec<String>, IpcError> {
    if request.len() > MAX_REQUEST_BYTES {
        return Err(IpcError::RequestTooLarge);
    }
    if request.is_empty() || request.last() != Some(&b'\n') {
        return Err(IpcError::MissingFinalNewline);
    }

    let mut arguments = Vec::new();
    let payload = &request[..request.len() - 1];
    for record in payload.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            return Err(IpcError::InvalidControlByte);
        }
        if record.len() > MAX_RECORD_BYTES {
            return Err(IpcError::RecordTooLarge);
        }
        if record.iter().any(|b| *b < 0x20 || *b == 0x7f) {
            return Err(IpcError::InvalidControlByte);
        }
        let value = std::str::from_utf8(record).map_err(|_| IpcError::InvalidUtf8)?;
        arguments.push(value.to_owned());
        if arguments.len() > MAX_ARGUMENTS {
            return Err(IpcError::TooManyArguments);
        }
    }
    Ok(arguments)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcRequest {
    pub cwd: PathBuf,
    pub screen: i32,
    pub arguments: Vec<String>,
}

impl IpcRequest {
    pub fn encode(&self) -> Result<Vec<u8>, IpcError> {
        let cwd = self.cwd.to_str().ok_or(IpcError::InvalidUtf8)?.to_owned();
        let screen = self.screen.to_string();
        let mut records = Vec::with_capacity(self.arguments.len() + 2);
        records.push(cwd);
        records.push(screen);
        records.extend(self.arguments.iter().cloned());
        encode_arguments(&records)
    }

    pub fn decode(records: &[String]) -> Result<Self, IpcError> {
        if records.len() < 2 || records.len() > MAX_ARGUMENTS + 2 {
            return Err(IpcError::TooManyArguments);
        }
        let screen = records[1]
            .parse::<i32>()
            .map_err(|_| IpcError::InvalidScreen)?;
        if screen < 0 {
            return Err(IpcError::InvalidScreen);
        }
        Ok(Self {
            cwd: PathBuf::from(&records[0]),
            screen,
            arguments: records[2..].to_vec(),
        })
    }
}

#[cfg(unix)]
fn ensure_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    match fs::create_dir(path) {
        Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o700)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::metadata(path)?;
            use std::os::unix::fs::MetadataExt;
            if !metadata.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} exists but is not a directory", path.display()),
                ));
            }
            if Some(metadata.uid()) != crate::ops::current_uid() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{} is not owned by the current user", path.display()),
                ));
            }
            if metadata.mode() & 0o077 != 0 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Stable per-display socket path, matching the reference naming convention.
pub fn socket_path() -> PathBuf {
    socket_path_for(std::process::id(), true)
}

/// Socket for a process-local IPC server. Independent instances use their
/// PID, while the primary instance keeps the stable display-wide path used
/// for request forwarding.
pub fn socket_path_for(pid: u32, primary: bool) -> PathBuf {
    let display = std::env::var("DISPLAY").unwrap_or_default();
    let (host, number) = match display.rsplit_once(':') {
        Some((host, number)) => (host.to_owned(), number.parse::<u32>().unwrap_or(0)),
        None => (String::new(), 0),
    };
    let host = host.replace(['/', '\\', ':'], "_");
    let suffix = if primary {
        String::new()
    } else {
        format!("-instance-{pid}")
    };
    let name = format!("pcmanfm-rs-socket-{host}-{number}{suffix}");
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        let runtime = PathBuf::from(runtime);
        if runtime.is_dir() {
            return runtime.join(name);
        }
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_owned());
    let base = std::env::temp_dir().join(format!(".pcmanfm-rs-{user}"));
    if let Err(error) = ensure_private_dir(&base) {
        eprintln!(
            "pcmanfm-rs: cannot create private IPC directory {}: {error}",
            base.display()
        );
        return base.join(name);
    }
    base.join(name)
}

pub fn send_request(path: &Path, request: &IpcRequest) -> io::Result<()> {
    let data = request.encode().map_err(|error| error.as_io_error())?;
    #[cfg(unix)]
    {
        let mut stream = UnixStream::connect(path)?;
        stream.set_write_timeout(Some(CLIENT_READ_TIMEOUT))?;
        stream.write_all(&data)?;
        stream.flush()
    }
    #[cfg(not(unix))]
    {
        let _ = (path, data);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "single-instance IPC requires Unix",
        ))
    }
}

pub fn instance_running(path: &Path) -> bool {
    #[cfg(unix)]
    {
        UnixStream::connect(path).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

const PROBE_REQUEST: &[u8] = b"\0pcmanfm-rs-probe\n";
const PROBE_RESPONSE: &[u8] = b"pcmanfm-rs\n";

/// Strict liveness probe for the forwarding path. A live server answers
/// the probe immediately; a stale socket refuses the connection and is
/// treated as dead, so a fresh instance can start instead of hanging on a
/// dead peer.
pub fn instance_responsive(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        let mut stream = match UnixStream::connect(path) {
            Ok(stream) => stream,
            Err(_) => return false,
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
        if stream.write_all(PROBE_REQUEST).is_err() {
            return false;
        }
        let mut buf = [0u8; PROBE_RESPONSE.len()];
        matches!(stream.read_exact(&mut buf), Ok(())) && buf == *PROBE_RESPONSE
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

#[cfg(unix)]
fn is_same_socket_file(path: &Path, listener: &UnixListener) -> bool {
    use std::{
        fs,
        os::{
            fd::{AsFd, AsRawFd},
            unix::fs::MetadataExt,
        },
    };

    let (Ok(path_meta), Ok(proc_meta)) = (
        fs::metadata(path),
        fs::metadata(format!("/proc/self/fd/{}", listener.as_fd().as_raw_fd())),
    ) else {
        return false;
    };
    path_meta.dev() == proc_meta.dev() && path_meta.ino() == proc_meta.ino()
}

/// Background Unix-socket server. The callback runs on the server's client
/// thread; a GUI caller should marshal it onto the toolkit main loop.
#[derive(Debug)]
pub struct IpcServer {
    path: PathBuf,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
    pub fn bind<F>(path: PathBuf, callback: F) -> io::Result<Self>
    where
        F: Fn(IpcRequest) + Send + Sync + 'static,
    {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Never steal a live primary socket. A stale socket file is safe to
        // replace only when it belongs to this user; a responsive peer
        // means this process must not bind here.
        if instance_responsive(&path) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "another pcmanfm-rs instance owns the IPC socket",
            ));
        }
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            use std::os::unix::fs::MetadataExt;
            if Some(metadata.uid()) != crate::ops::current_uid() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("IPC socket {} is owned by another user", path.display()),
                ));
            }
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        listener.set_nonblocking(false)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let callback: Arc<dyn Fn(IpcRequest) + Send + Sync> = Arc::new(callback);
        let thread_shutdown = Arc::clone(&shutdown);
        let socket_path = path.clone();
        let (job_sender, job_receiver) = mpsc::sync_channel::<UnixStream>(MAX_IPC_QUEUE);
        let job_receiver = Arc::new(Mutex::new(job_receiver));
        let accepted = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        for _ in 0..MAX_IPC_WORKERS {
            let queue = Arc::clone(&job_receiver);
            let callback = Arc::clone(&callback);
            let accepted = Arc::clone(&accepted);
            workers.push(
                thread::Builder::new()
                    .name("pcmanfm-rs-ipc-client".into())
                    .spawn(move || loop {
                        let job = {
                            // Recover a poisoned lock instead of killing
                            // every worker after one panic.
                            let guard = queue.lock().unwrap_or_else(|e| e.into_inner());
                            guard.recv()
                        };
                        let Ok(stream) = job else { break };
                        handle_client(stream, Arc::clone(&callback));
                        // Release the in-flight slot: `accepted` bounds
                        // queued + running jobs, not lifetime connections.
                        accepted.fetch_sub(1, Ordering::Relaxed);
                    })
                    .ok(),
            );
        }
        let thread = thread::Builder::new()
            .name("pcmanfm-rs-ipc".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if thread_shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    match incoming {
                        Ok(stream) => {
                            if accepted.fetch_add(1, Ordering::Relaxed) >= MAX_IPC_QUEUE {
                                // Over capacity: drop this connection
                                // without consuming a slot forever.
                                accepted.fetch_sub(1, Ordering::Relaxed);
                                continue;
                            }
                            if job_sender.send(stream).is_err() {
                                break;
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                drop(job_sender);
                for worker in workers.into_iter().flatten() {
                    let _ = worker.join();
                }
                // Only remove the path if it still refers to this
                // listener's socket; a peer may have replaced it.
                if is_same_socket_file(&socket_path, &listener) {
                    let _ = std::fs::remove_file(&socket_path);
                }
            })?;

        Ok(Self {
            path,
            shutdown,
            thread: Some(thread),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Wake the blocking accept() without relying on a polling interval.
        #[cfg(unix)]
        {
            let _ = UnixStream::connect(&self.path);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn handle_client(mut stream: UnixStream, callback: Arc<dyn Fn(IpcRequest) + Send + Sync>) {
    use std::io::Write;

    // The socket lives in a 0700 directory with 0600 permissions and an
    // ownership check at bind time, so only this user can connect.
    let _ = stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT));
    let mut request = Vec::with_capacity(1024);
    let mut buffer = [0u8; 4096];

    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if request.len() + count > MAX_REQUEST_BYTES {
                    return;
                }
                request.extend_from_slice(&buffer[..count]);
                // Answer a liveness probe without treating it as a request.
                // It starts with NUL and is not a valid IPC record.
                if request.starts_with(PROBE_REQUEST) {
                    let _ = stream.write_all(PROBE_RESPONSE);
                    return;
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut =>
            {
                break
            }
            Err(_) => break,
        }
    }
    if !request.is_empty() && request.last() != Some(&b'\n') {
        // A final record without a newline is tolerated, like the reference.
        request.push(b'\n');
    }
    if let Ok(records) = decode_arguments(&request) {
        if let Ok(request) = IpcRequest::decode(&records) {
            callback(request);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_records() {
        let args = vec!["--new-win".to_owned(), "/home/test folder".to_owned()];
        let bytes = encode_arguments(&args).unwrap();
        assert_eq!(decode_arguments(&bytes).unwrap(), args);
    }

    #[test]
    fn rejects_unterminated_or_control_injected_requests() {
        assert_eq!(
            decode_arguments(b"--desktop"),
            Err(IpcError::MissingFinalNewline)
        );
        assert_eq!(
            encode_arguments(&["bad\nargument".into()]),
            Err(IpcError::InvalidControlByte)
        );
    }

    #[test]
    fn request_protocol_carries_cwd_and_screen() {
        let request = IpcRequest {
            cwd: PathBuf::from("/tmp/work"),
            screen: 1,
            arguments: vec!["--desktop".into(), "/tmp".into()],
        };
        let encoded = request.encode().unwrap();
        let records = decode_arguments(&encoded).unwrap();
        assert_eq!(IpcRequest::decode(&records).unwrap(), request);
    }

    #[test]
    fn connections_over_lifetime_do_not_exhaust_accept_budget() {
        // Regression: the accepted counter was never decremented, so
        // after MAX_IPC_QUEUE lifetime connections (probes included)
        // every later connection was dropped.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pcmanfm-rs-ipc-test-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("test-socket");
        let (tx, rx) = std::sync::mpsc::channel();
        let server = IpcServer::bind(socket.clone(), move |request| {
            let _ = tx.send(request);
        })
        .unwrap();
        for _ in 0..(MAX_IPC_QUEUE + 16) {
            assert!(instance_responsive(&socket), "probe should be answered");
        }
        let request = IpcRequest {
            cwd: PathBuf::from("/tmp"),
            screen: 0,
            arguments: vec!["--new-win".to_owned(), "/tmp".to_owned()],
        };
        send_request(&socket, &request).unwrap();
        let received = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("forwarded request after many probes");
        assert_eq!(received, request);
        drop(server);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn request_decoder_rejects_bad_screen() {
        assert_eq!(
            IpcRequest::decode(&["/tmp".into(), "not-a-number".into()]),
            Err(IpcError::InvalidScreen)
        );
    }
}

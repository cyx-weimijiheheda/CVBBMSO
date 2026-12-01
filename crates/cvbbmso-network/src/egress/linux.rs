//! Authenticated ordinary-user client and administrator-owned Linux session.
#![allow(
    unsafe_code,
    reason = "Unix peer identity, installation ownership and process locks"
)]

use super::{EgressPolicy, LocalGuard, backend::linux as filter};
use crate::NetworkError;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{mpsc as async_mpsc, oneshot},
    time::{Instant, timeout},
};

const CLIENT: &str = "/usr/bin/cvbbmso-client";
const HELPER: &str = "/usr/libexec/cvbbmso-egress";
const DIRECTORY: &str = "/run/cvbbmso-egress";
const SOCKET: &str = "/run/cvbbmso-egress/session.sock";
const LEASE: &str = "/run/cvbbmso-egress/lease.json";
const LOCK: &str = "/run/cvbbmso-egress/session.lock";

pub(super) struct Session {
    requests: async_mpsc::Sender<Request>,
}
struct Request {
    operation: u8,
    reply: oneshot::Sender<Result<(), NetworkError>>,
}

impl Session {
    pub(super) async fn install(policy: EgressPolicy) -> Result<Self, NetworkError> {
        if policy.validate()? != policy_from_build()?.validate()? {
            return Err(NetworkError::Policy);
        }
        protected(Path::new(CLIENT))?;
        protected(Path::new(HELPER))?;
        let current = fs::metadata("/proc/self/exe").map_err(|_| NetworkError::Io)?;
        let installed = fs::metadata(CLIENT).map_err(|_| NetworkError::Io)?;
        if (current.dev(), current.ino()) != (installed.dev(), installed.ino()) {
            return Err(NetworkError::PermissionDenied);
        }
        let mut child = tokio::process::Command::new("/usr/bin/pkexec")
            .arg(HELPER)
            .args(["launch", "--client-pid", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| NetworkError::PermissionDenied)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut stream = loop {
            if let Some(status) = child.try_wait().map_err(|_| NetworkError::Io)?
                && !status.success()
            {
                return Err(NetworkError::PermissionDenied);
            }
            if let Ok(stream) = UnixStream::connect(SOCKET).await {
                let peer = stream
                    .peer_cred()
                    .map_err(|_| NetworkError::PermissionDenied)?;
                if peer.uid() != 0 {
                    return Err(NetworkError::PermissionDenied);
                }
                // A regular user cannot inspect a root process's /proc/exe.
                // The root peer and protected socket directory authenticate
                // the privileged endpoint without requiring ptrace rights.
                protected(Path::new(DIRECTORY))?;
                break stream;
            }
            if Instant::now() >= deadline {
                let _ = child.kill().await;
                return Err(NetworkError::Io);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        // Reap pkexec once the helper exits; dropping this task's join handle
        // does not cancel its wait or retain a zombie process.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        let policy = policy_from_build()?;
        let message = serde_json::to_vec(&(
            policy.accoding_origin.as_str(),
            policy.server_origin.as_str(),
        ))
        .map_err(|_| NetworkError::Policy)?;
        timeout(Duration::from_secs(45), async {
            stream
                .write_u16(u16::try_from(message.len()).map_err(|_| NetworkError::Policy)?)
                .await
                .map_err(|_| NetworkError::Io)?;
            stream
                .write_all(&message)
                .await
                .map_err(|_| NetworkError::Io)?;
            if stream.read_u8().await.map_err(|_| NetworkError::Io)? != b'R' {
                return Err(NetworkError::Platform);
            }
            Ok(())
        })
        .await
        .map_err(|_| NetworkError::Io)??;
        let (requests, mut incoming) = async_mpsc::channel::<Request>(1);
        tokio::spawn(async move {
            while let Some(Request { operation, reply }) = incoming.recv().await {
                let result = exchange(&mut stream, operation).await;
                let failed = result.is_err();
                let _ = reply.send(result);
                if failed || operation == b'S' {
                    break;
                }
            }
        });
        Ok(Self { requests })
    }

    pub(super) async fn verify(&self) -> Result<(), NetworkError> {
        self.request(b'V').await
    }
    pub(super) async fn shutdown(self) -> Result<(), NetworkError> {
        self.request(b'S').await
    }

    async fn request(&self, operation: u8) -> Result<(), NetworkError> {
        let (reply, result) = oneshot::channel();
        self.requests
            .send(Request { operation, reply })
            .await
            .map_err(|_| NetworkError::Platform)?;
        result.await.map_err(|_| NetworkError::Platform)?
    }
}

async fn exchange(stream: &mut UnixStream, operation: u8) -> Result<(), NetworkError> {
    timeout(Duration::from_secs(45), async {
        stream
            .write_u8(operation)
            .await
            .map_err(|_| NetworkError::Io)?;
        if stream.read_u8().await.map_err(|_| NetworkError::Io)? != b'K' {
            return Err(NetworkError::Platform);
        }
        Ok(())
    })
    .await
    .map_err(|_| NetworkError::Io)?
}

pub(crate) async fn run(client_pid: Option<u32>) -> Result<(), NetworkError> {
    filter::prepare()?;
    protected(Path::new(HELPER))?;
    fs::create_dir_all(DIRECTORY).map_err(|_| NetworkError::Io)?;
    protected(Path::new(DIRECTORY))?;
    if client_pid.is_none() {
        return tokio::task::spawn_blocking(recover)
            .await
            .map_err(|_| NetworkError::Platform)?;
    }
    let pid = client_pid.ok_or(NetworkError::Policy)?;
    if Path::new("/var/lib/cvbbmso/maintenance").exists() {
        return Err(NetworkError::Platform);
    }
    let uid: u32 = std::env::var("PKEXEC_UID")
        .map_err(|_| NetworkError::PermissionDenied)?
        .parse()
        .map_err(|_| NetworkError::PermissionDenied)?;
    if uid == 0 {
        return Err(NetworkError::PermissionDenied);
    }
    let started = identity(pid, uid, CLIENT)?;
    let lock = lock()?;
    // This file lock owns the helper session across async operations; it does
    // not protect shared in-process data or block the executor's other tasks.
    if Path::new("/var/lib/cvbbmso/maintenance").exists() {
        return Err(NetworkError::Platform);
    }
    require_recovery().await?;
    tokio::task::spawn_blocking(filter::recover)
        .await
        .map_err(|_| NetworkError::Platform)??;
    if Path::new(SOCKET).exists() {
        fs::remove_file(SOCKET).map_err(|_| NetworkError::Io)?;
    }
    let listener = UnixListener::bind(SOCKET).map_err(|_| NetworkError::Io)?;
    // SAFETY: SOCKET is in the protected root-owned directory, was created by
    // this process under its exclusive lock, and uid is the authenticated user.
    if unsafe { libc::chown(c"/run/cvbbmso-egress/session.sock".as_ptr(), uid, u32::MAX) } != 0 {
        return Err(NetworkError::Io);
    }
    fs::set_permissions(SOCKET, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(|_| NetworkError::Io)?;
    let accepted = timeout(Duration::from_secs(45), async {
        loop {
            let (stream, _) = listener.accept().await.map_err(|_| NetworkError::Io)?;
            let peer = stream
                .peer_cred()
                .map_err(|_| NetworkError::PermissionDenied)?;
            if peer.uid() == uid
                && peer.pid().and_then(|peer| u32::try_from(peer).ok()) == Some(pid)
            {
                return Ok(stream);
            }
        }
    })
    .await
    .map_err(|_| NetworkError::Io)?;
    let result = match accepted {
        Ok(stream) => serve(stream, pid, uid, started).await,
        Err(error) => Err(error),
    };
    let cleanup = tokio::task::spawn_blocking(filter::recover)
        .await
        .map_err(|_| NetworkError::Platform)?;
    if cleanup.is_ok() {
        for path in [SOCKET, LEASE] {
            if Path::new(path).exists() {
                fs::remove_file(path).map_err(|_| NetworkError::Io)?;
            }
        }
    }
    drop(lock);
    result.and(cleanup)
}

async fn serve(
    mut stream: UnixStream,
    pid: u32,
    uid: u32,
    started: u64,
) -> Result<(), NetworkError> {
    let mut guard = None;
    let result = async {
        let length = stream.read_u16().await.map_err(|_| NetworkError::Io)?;
        if length > 2048 { return Err(NetworkError::Policy); }
        let mut message = vec![0; usize::from(length)];
        stream.read_exact(&mut message).await.map_err(|_| NetworkError::Io)?;
        let (accoding, server): (String, String) = serde_json::from_slice(&message).map_err(|_| NetworkError::Policy)?;
        let policy = policy_from_build()?;
        if accoding != policy.accoding_origin.as_str() || server != policy.server_origin.as_str() { return Err(NetworkError::Policy); }
        if identity(pid, uid, CLIENT)? != started { return Err(NetworkError::PermissionDenied); }
        save_lease()?;
        guard = Some(LocalGuard::install(policy).await?);
        stream.write_u8(b'R').await.map_err(|_| NetworkError::Io)?;
        let mut health = tokio::time::interval(Duration::from_secs(15));
        let mut renewed = Instant::now();
        loop {
            tokio::select! {
                operation = stream.read_u8() => match operation {
                    Ok(b'V') => {
                        let Some(guard) = &guard else { return Err(NetworkError::Platform) };
                        guard.verify().await?;
                        require_recovery().await?;
                        timeout(Duration::from_secs(2), stream.write_u8(b'K')).await.map_err(|_| NetworkError::Io)?.map_err(|_| NetworkError::Io)?;
                    }
                    Ok(b'S') => {
                        if let Some(guard) = guard.take() { guard.shutdown().await?; }
                        stream.write_u8(b'K').await.map_err(|_| NetworkError::Io)?;
                        return Ok(());
                    }
                    _ => return Ok(()),
                },
                _ = health.tick() => {
                    if identity(pid, uid, CLIENT)? != started { return Err(NetworkError::PermissionDenied); }
                    if renewed.elapsed() >= Duration::from_secs(300) {
                        let Some(guard) = &guard else { return Err(NetworkError::Platform) };
                        guard.verify().await?;
                        save_lease()?;
                        renewed = Instant::now();
                    }
                }
            }
        }
    }.await;
    if let Some(guard) = guard {
        guard.shutdown().await?;
    }
    result
}

#[derive(Serialize, Deserialize)]
struct Lease {
    pid: u32,
    started: u64,
    boot: String,
    expires_ms: u64,
}

fn save_lease() -> Result<(), NetworkError> {
    let pid = std::process::id();
    let lease = Lease {
        pid,
        started: identity(pid, 0, HELPER)?,
        boot: fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map_err(|_| NetworkError::Io)?,
        expires_ms: boot_millis()?.saturating_add(900_000),
    };
    let mut file = tempfile::NamedTempFile::new_in(DIRECTORY).map_err(|_| NetworkError::Io)?;
    serde_json::to_writer(file.as_file_mut(), &lease).map_err(|_| NetworkError::Io)?;
    file.as_file().sync_all().map_err(|_| NetworkError::Io)?;
    file.persist(LEASE).map_err(|_| NetworkError::Io)?;
    Ok(())
}

fn recover() -> Result<(), NetworkError> {
    if let Ok(file) = File::open(LEASE) {
        let lease: Lease = serde_json::from_reader(std::io::Read::take(file, 4096))
            .map_err(|_| NetworkError::Platform)?;
        let boot =
            fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|_| NetworkError::Io)?;
        if lease.boot == boot && identity(lease.pid, 0, HELPER).ok() == Some(lease.started) {
            if boot_millis()? < lease.expires_ms {
                return Ok(());
            }
            kill_expired(&lease)?;
        }
    }
    let _lock = lock()?;
    filter::recover()?;
    for path in [SOCKET, LEASE] {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(NetworkError::Io),
        }
    }
    Ok(())
}

fn kill_expired(lease: &Lease) -> Result<(), NetworkError> {
    use std::os::fd::{FromRawFd, OwnedFd};
    // SAFETY: pidfd_open accepts a numeric PID and no pointers. The owned
    // descriptor pins a process identity rather than a reusable numeric PID.
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, lease.pid, 0) };
    let descriptor = i32::try_from(descriptor).map_err(|_| NetworkError::Io)?;
    if descriptor < 0 {
        return Err(NetworkError::Io);
    }
    // SAFETY: the successful syscall returned a new owned file descriptor.
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    if identity(lease.pid, 0, HELPER)? != lease.started {
        return Err(NetworkError::PermissionDenied);
    }
    // SAFETY: the descriptor is live and was checked against the protected
    // lease after opening it; no siginfo pointer is supplied.
    if unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            descriptor.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    } != 0
    {
        return Err(NetworkError::Io);
    }
    Ok(())
}

fn lock() -> Result<File, NetworkError> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(LOCK)
        .map_err(|_| NetworkError::Io)?;
    protected(Path::new(LOCK))?;
    // SAFETY: file owns the live descriptor for the entire helper session.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(NetworkError::Platform);
    }
    Ok(file)
}

fn protected(path: &Path) -> Result<(), NetworkError> {
    for path in path.ancestors() {
        let metadata = fs::symlink_metadata(path).map_err(|_| NetworkError::PermissionDenied)?;
        if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 || metadata.file_type().is_symlink()
        {
            return Err(NetworkError::PermissionDenied);
        }
    }
    Ok(())
}

fn identity(pid: u32, uid: u32, executable: &str) -> Result<u64, NetworkError> {
    let process =
        fs::metadata(format!("/proc/{pid}")).map_err(|_| NetworkError::PermissionDenied)?;
    let loaded =
        fs::metadata(format!("/proc/{pid}/exe")).map_err(|_| NetworkError::PermissionDenied)?;
    let installed = fs::metadata(executable).map_err(|_| NetworkError::PermissionDenied)?;
    if process.uid() != uid || (loaded.dev(), loaded.ino()) != (installed.dev(), installed.ino()) {
        return Err(NetworkError::PermissionDenied);
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| NetworkError::PermissionDenied)?;
    stat.rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .and_then(|value| value.parse().ok())
        .ok_or(NetworkError::PermissionDenied)
}

fn boot_millis() -> Result<u64, NetworkError> {
    let mut clock = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock is a writable timespec; CLOCK_BOOTTIME includes suspend.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut clock) } != 0 {
        return Err(NetworkError::Io);
    }
    u64::try_from(clock.tv_sec)
        .ok()
        .and_then(|seconds| seconds.checked_mul(1000))
        .and_then(|millis| {
            u64::try_from(clock.tv_nsec / 1_000_000)
                .ok()
                .and_then(|fraction| millis.checked_add(fraction))
        })
        .ok_or(NetworkError::Platform)
}

fn policy_from_build() -> Result<EgressPolicy, NetworkError> {
    Ok(EgressPolicy {
        accoding_origin: url::Url::parse("https://accoding.buaa.edu.cn")
            .map_err(|_| NetworkError::Policy)?,
        server_origin: url::Url::parse(
            option_env!("CVBBMSO_SERVER_ORIGIN").ok_or(NetworkError::Policy)?,
        )
        .map_err(|_| NetworkError::Policy)?,
    })
}

async fn require_recovery() -> Result<(), NetworkError> {
    let state = crate::linux::read(
        "/usr/bin/systemctl",
        &["is-active", "cvbbmso-egress-recover.timer"],
    )
    .await
    .map_err(|_| NetworkError::Platform)?;
    if state.trim() != "active" {
        return Err(NetworkError::Platform);
    }
    Ok(())
}

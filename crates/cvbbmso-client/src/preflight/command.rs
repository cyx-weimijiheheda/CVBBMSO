use std::{future::Future, process::Stdio, time::Duration};

use tokio::{io::AsyncReadExt, process::Command, time::timeout};

use super::Diagnostic;

const MAX_OUTPUT: u64 = 4096;

#[cfg(any(test, windows, target_os = "macos"))]
#[cfg_attr(
    all(test, target_os = "linux"),
    allow(dead_code, reason = "the native smoke binary has a custom harness")
)]
pub(crate) async fn read_probe(
    command: &mut Command,
    deadline: Duration,
) -> Result<Vec<u8>, Diagnostic> {
    let (status, bytes) = read_probe_status(command, deadline).await?;
    if !status.success() {
        return Err(Diagnostic::ProbeFailed);
    }
    Ok(bytes)
}

pub(crate) async fn read_probe_status(
    command: &mut Command,
    deadline: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>), Diagnostic> {
    within_deadline(deadline, async {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Diagnostic::ProbeUnavailable)?;
        let stdout = child.stdout.take().ok_or(Diagnostic::ProbeFailed)?;
        let mut bytes = Vec::new();
        stdout
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Diagnostic::ProbeFailed)?;
        if bytes.len() as u64 > MAX_OUTPUT {
            return Err(Diagnostic::InvalidEvidence);
        }
        let status = child.wait().await.map_err(|_| Diagnostic::ProbeFailed)?;
        Ok((status, bytes))
    })
    .await
}

pub(crate) async fn within_deadline<T>(
    deadline: Duration,
    probe: impl Future<Output = Result<T, Diagnostic>>,
) -> Result<T, Diagnostic> {
    timeout(deadline, probe)
        .await
        .map_err(|_| Diagnostic::TimedOut)?
}

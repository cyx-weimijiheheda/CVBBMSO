//! Bounded, read-only Linux system queries.

use std::{io, process::Stdio, time::Duration};

use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const MAX_OUTPUT: u64 = 1024 * 1024;

/// Runs an installed system utility without a shell or inherited stdin.
pub(crate) async fn read(program: &str, arguments: &[&str]) -> io::Result<String> {
    timeout(Duration::from_secs(2), async {
        let mut child = Command::new(program)
            .args(arguments)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing query output"))?;
        let mut bytes = Vec::new();
        stdout.take(MAX_OUTPUT + 1).read_to_end(&mut bytes).await?;
        if bytes.len() as u64 > MAX_OUTPUT {
            return Err(io::Error::other("system query output exceeds limit"));
        }
        if !child.wait().await?.success() {
            return Err(io::Error::other("system query failed"));
        }
        String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    })
    .await
    .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, error))?
}

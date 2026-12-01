//! Linux guest detection through systemd's architecture-specific probes.

use crate::preflight::{Diagnostic, Verdict, command::read_probe_status};
use std::time::Duration;

pub(crate) async fn detect() -> Verdict {
    let mut command = tokio::process::Command::new("/usr/bin/systemd-detect-virt");
    match read_probe_status(&mut command, Duration::from_secs(5)).await {
        Ok((status, bytes)) => verdict(status.code(), &bytes),
        Err(error) => Verdict::Unknown(error),
    }
}

fn verdict(status: Option<i32>, bytes: &[u8]) -> Verdict {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Verdict::Unknown(Diagnostic::InvalidEvidence);
    };
    match (status, text.trim()) {
        (Some(1), "none") => Verdict::NotDetected(Diagnostic::HardwareIdentity),
        (
            Some(0),
            "kvm" | "qemu" | "vmware" | "microsoft" | "oracle" | "xen" | "bochs" | "uml"
            | "parallels" | "bhyve" | "qnx" | "acrn" | "apple" | "amazon" | "google" | "powervm"
            | "zvm" | "sre" | "docker" | "podman" | "lxc" | "lxc-libvirt" | "systemd-nspawn"
            | "openvz" | "rkt" | "wsl" | "proot" | "pouch",
        ) => Verdict::Detected(Diagnostic::GuestIdentity),
        _ => Verdict::Unknown(Diagnostic::InvalidEvidence),
    }
}

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "the native smoke binary deliberately has no Rust test harness"
)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_a_successful_physical_probe_from_query_failure() {
        assert_eq!(
            verdict(Some(1), b"none\n"),
            Verdict::NotDetected(Diagnostic::HardwareIdentity)
        );
        assert_eq!(
            verdict(Some(0), b"kvm\n"),
            Verdict::Detected(Diagnostic::GuestIdentity)
        );
        assert_eq!(
            verdict(Some(0), b"podman\n"),
            Verdict::Detected(Diagnostic::GuestIdentity)
        );
        assert!(matches!(verdict(Some(1), b""), Verdict::Unknown(_)));
        assert!(matches!(verdict(Some(0), b"none"), Verdict::Unknown(_)));
        assert!(matches!(
            verdict(Some(0), b"unrecognized"),
            Verdict::Unknown(_)
        ));
    }
}

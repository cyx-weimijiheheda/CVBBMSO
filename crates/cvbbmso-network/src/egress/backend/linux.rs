//! An independently owned nftables table; host firewall policy is preserved.
#![allow(
    unsafe_code,
    reason = "Linux privilege queries at the platform boundary"
)]

use super::{GuardBackend, InstallResult};
use crate::{
    NetworkError,
    egress::policy::{Plan, Service, Transport},
};
use serde_json::Value;
use std::fmt::Write as _;
use std::{
    io::{Read, Seek, Write},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TABLE: &str = "cvbbmso_egress";
const OWNER: &str = "CVBBMSO managed egress";

pub(crate) fn prepare() -> Result<(), NetworkError> {
    // SAFETY: geteuid has no pointer or lifetime preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err(NetworkError::PermissionDenied);
    }
    Ok(())
}

pub(crate) fn install(plan: &Plan) -> Result<InstallResult, NetworkError> {
    prepare()?;
    if exists()? {
        return Err(NetworkError::Platform);
    }
    execute(&["-f", "-"], Some(&rules(plan)))?;
    let installed = snapshot()?;
    Ok(Arc::new(Backend {
        installed: Mutex::new(installed),
    }))
}

struct Backend {
    installed: Mutex<Value>,
}

impl GuardBackend for Backend {
    fn apply(&self, plan: &Plan) -> Result<(), NetworkError> {
        self.verify()?;
        execute(
            &["-f", "-"],
            Some(&format!("delete table inet {TABLE}\n{}", rules(plan))),
        )?;
        let updated = snapshot()?;
        *self.installed.lock().map_err(|_| NetworkError::Platform)? = updated;
        Ok(())
    }

    fn verify(&self) -> Result<(), NetworkError> {
        let expected = self
            .installed
            .lock()
            .map_err(|_| NetworkError::Platform)?
            .clone();
        if snapshot()? != expected {
            return Err(NetworkError::Platform);
        }
        Ok(())
    }

    fn revert(&self) -> Result<(), NetworkError> {
        recover()
    }
}

/// Removes only the reserved table after verifying its project ownership.
pub(crate) fn recover() -> Result<(), NetworkError> {
    prepare()?;
    if !exists()? {
        return Ok(());
    }
    snapshot()?;
    execute(&["delete", "table", "inet", TABLE], None)?;
    if exists()? {
        return Err(NetworkError::Platform);
    }
    Ok(())
}

fn exists() -> Result<bool, NetworkError> {
    let value: Value = serde_json::from_str(&execute(&["-j", "list", "tables"], None)?)
        .map_err(|_| NetworkError::Platform)?;
    let entries = value
        .get("nftables")
        .and_then(Value::as_array)
        .ok_or(NetworkError::Platform)?;
    Ok(entries.iter().any(|entry| {
        entry.pointer("/table/name").and_then(Value::as_str) == Some(TABLE)
            && entry.pointer("/table/family").and_then(Value::as_str) == Some("inet")
    }))
}

fn snapshot() -> Result<Value, NetworkError> {
    let value: Value = serde_json::from_str(&execute(
        &["-s", "-j", "list", "table", "inet", TABLE],
        None,
    )?)
    .map_err(|_| NetworkError::Platform)?;
    let entries = value
        .get("nftables")
        .and_then(Value::as_array)
        .ok_or(NetworkError::Platform)?;
    if !entries
        .iter()
        .any(|entry| entry.pointer("/table/comment").and_then(Value::as_str) == Some(OWNER))
    {
        return Err(NetworkError::Platform);
    }
    Ok(value)
}

fn rules(plan: &Plan) -> String {
    let mut text = format!(
        "add table inet {TABLE} {{ comment \"{OWNER}\"; }}\nadd chain inet {TABLE} output {{ type filter hook output priority 0; policy drop; }}\nadd chain inet {TABLE} input {{ type filter hook input priority 0; policy accept; }}\nadd rule inet {TABLE} output oifname \"lo\" accept\nadd rule inet {TABLE} input iifname \"lo\" accept\n"
    );
    for target in [&plan.accoding, &plan.server] {
        for address in &target.addresses {
            for transport in [Transport::Tcp, Transport::Udp] {
                allow(&mut text, Service::new(*address, target.port, transport));
            }
        }
    }
    for address in &plan.certificate {
        allow(
            &mut text,
            Service {
                remote: *address,
                transport: Transport::Tcp,
            },
        );
    }
    for service in &plan.services {
        allow(&mut text, *service);
    }
    // Link configuration and path-MTU control are necessary for the permitted
    // IPv6 connections; arbitrary echo traffic remains subject to host policy.
    let _ = write!(
        text,
        "add rule inet {TABLE} output meta l4proto ipv6-icmp icmpv6 type {{ nd-router-solicit, nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert, packet-too-big, destination-unreachable, time-exceeded, parameter-problem }} accept\nadd rule inet {TABLE} input meta l4proto {{ tcp, udp }} drop\n"
    );
    text
}

fn allow(text: &mut String, service: Service) {
    let family = if service.remote.is_ipv4() {
        "ip"
    } else {
        "ip6"
    };
    let protocol = match service.transport {
        Transport::Tcp => "tcp",
        Transport::Udp => "udp",
    };
    let address = service.remote.ip();
    let port = service.remote.port();
    let _ = write!(
        text,
        "add rule inet {TABLE} output {family} daddr {address} {protocol} dport {port} accept\nadd rule inet {TABLE} input {family} saddr {address} {protocol} sport {port} accept\n"
    );
}

/// Runs nft in a blocking worker, with capped output and no shell expansion.
fn execute(arguments: &[&str], input: Option<&str>) -> Result<String, NetworkError> {
    use std::os::unix::process::CommandExt;
    let mut output = tempfile::tempfile().map_err(|_| NetworkError::Io)?;
    let mut command = Command::new("/usr/sbin/nft");
    let parent = std::process::id();
    // SAFETY: the pre-exec closure uses only async-signal-safe Linux syscalls.
    // The parent check closes the race where it died before PDEATHSIG was set.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                || u32::try_from(libc::getppid()).ok() != Some(parent)
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .args(arguments)
        .env("LC_ALL", "C")
        .stdout(output.try_clone().map_err(|_| NetworkError::Io)?)
        .stderr(Stdio::null());
    if let Some(input) = input {
        let mut file = tempfile::tempfile().map_err(|_| NetworkError::Io)?;
        file.write_all(input.as_bytes())
            .map_err(|_| NetworkError::Io)?;
        file.rewind().map_err(|_| NetworkError::Io)?;
        command.stdin(file);
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().map_err(|_| NetworkError::Io)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().map_err(|_| NetworkError::Io)? {
            if !status.success() {
                return Err(NetworkError::Platform);
            }
            break;
        }
        if Instant::now() >= deadline
            || output.metadata().map_err(|_| NetworkError::Io)?.len() > 1024 * 1024
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(NetworkError::Io);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    output.rewind().map_err(|_| NetworkError::Io)?;
    let mut bytes = Vec::new();
    output
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| NetworkError::Io)?;
    if bytes.len() > 1024 * 1024 {
        return Err(NetworkError::Platform);
    }
    String::from_utf8(bytes).map_err(|_| NetworkError::Platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress::policy::Target;

    #[test]
    fn both_directions_are_restricted_without_bypassing_host_policy() {
        let plan = Plan::new(
            Target::new(vec!["192.0.2.1".parse().expect("IPv4")], 443),
            Target::new(vec!["2001:db8::1".parse().expect("IPv6")], 8443),
            Vec::new(),
            vec![Service::new(
                "192.0.2.53".parse().expect("DNS"),
                53,
                Transport::Udp,
            )],
        );
        let rules = rules(&plan);
        assert!(rules.contains("output ip daddr 192.0.2.1 tcp dport 443 accept"));
        assert!(rules.contains("input ip6 saddr 2001:db8::1 tcp sport 8443 accept"));
        assert!(rules.contains("output ip daddr 192.0.2.53 udp dport 53 accept"));
        assert!(rules.contains("input meta l4proto { tcp, udp } drop"));
        assert!(!rules.contains("ct state"));
        assert!(!rules.contains("flush ruleset"));
    }
}

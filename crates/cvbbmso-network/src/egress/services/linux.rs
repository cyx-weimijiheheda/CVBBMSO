//! Effective Linux resolver and lease data, selected by running services.

use super::Services;
use crate::{NetworkError, egress::policy::Transport};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::Path,
    time::Duration,
};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy};

pub(super) fn discover() -> Result<Services, NetworkError> {
    tokio::runtime::Handle::current().block_on(async {
        tokio::time::timeout(Duration::from_secs(5), effective())
            .await
            .map_err(|_| NetworkError::Io)?
    })
}

async fn effective() -> Result<Services, NetworkError> {
    let connection = Connection::system()
        .await
        .map_err(|_| NetworkError::Platform)?;
    let bus = zbus::fdo::DBusProxy::new(&connection)
        .await
        .map_err(|_| NetworkError::Platform)?;
    let names = bus.list_names().await.map_err(|_| NetworkError::Platform)?;
    let active = |name: &str| names.iter().any(|candidate| candidate.as_str() == name);
    let resolved = active("org.freedesktop.resolve1");
    let mut services = Services::default();
    if resolved {
        resolver(&connection, &mut services).await?;
    }
    if active("org.freedesktop.NetworkManager") {
        manager(&connection, &mut services, !resolved).await?;
    }
    if !resolved {
        resolv_conf(
            &mut services,
            &std::fs::read_to_string("/etc/resolv.conf").map_err(|_| NetworkError::Io)?,
        )?;
    }
    if active("org.freedesktop.network1") {
        let leases = match std::fs::read_dir("/run/systemd/netif/leases") {
            Ok(leases) => Some(leases),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(NetworkError::Io),
        };
        for entry in leases.into_iter().flatten() {
            let path = entry.map_err(|_| NetworkError::Io)?.path();
            if path.is_file() {
                lease(
                    &mut services,
                    &std::fs::read_to_string(path).map_err(|_| NetworkError::Io)?,
                )?;
            }
        }
    }
    if active("org.freedesktop.timesync1") {
        let proxy = proxy(
            &connection,
            "org.freedesktop.timesync1",
            "/org/freedesktop/timesync1",
            "org.freedesktop.timesync1.Manager",
        )
        .await?;
        let (family, bytes): (i32, Vec<u8>) = proxy
            .get_property("ServerAddress")
            .await
            .map_err(|_| NetworkError::Platform)?;
        if !bytes.is_empty() {
            services.add(address(family, &bytes)?, 123, Transport::Udp);
        }
    }
    if Path::new("/run/chrony/chronyd.sock").exists()
        || Path::new("/var/run/chrony/chronyd.sock").exists()
    {
        let sources = crate::linux::read("/usr/bin/chronyc", &["-n", "-c", "sources"])
            .await
            .map_err(|_| NetworkError::Io)?;
        for source in sources.lines().flat_map(|line| line.split(',')) {
            if let Ok(address) = source.parse() {
                services.add(address, 123, Transport::Udp);
            }
        }
    }
    Ok(services)
}

async fn proxy<'a>(
    connection: &Connection,
    name: &'a str,
    path: &'a str,
    interface: &'a str,
) -> Result<Proxy<'a>, NetworkError> {
    Proxy::new(connection, name, path, interface)
        .await
        .map_err(|_| NetworkError::Platform)
}

async fn resolver(connection: &Connection, services: &mut Services) -> Result<(), NetworkError> {
    let manager = proxy(
        connection,
        "org.freedesktop.resolve1",
        "/org/freedesktop/resolve1",
        "org.freedesktop.resolve1.Manager",
    )
    .await?;
    let servers: Vec<(i32, i32, Vec<u8>, u16, String)> = manager
        .get_property("DNSEx")
        .await
        .map_err(|_| NetworkError::Platform)?;
    for (index, family, bytes, port, _) in servers {
        let mode: String = if index > 0 {
            let path: OwnedObjectPath = manager
                .call("GetLink", &(index,))
                .await
                .map_err(|_| NetworkError::Platform)?;
            let link = proxy(
                connection,
                "org.freedesktop.resolve1",
                path.as_str(),
                "org.freedesktop.resolve1.Link",
            )
            .await?;
            link.get_property("DNSOverTLS")
                .await
                .map_err(|_| NetworkError::Platform)?
        } else {
            manager
                .get_property("DNSOverTLS")
                .await
                .map_err(|_| NetworkError::Platform)?
        };
        let address = address(family, &bytes)?;
        match mode.as_str() {
            "yes" => services.add(address, if port == 0 { 853 } else { port }, Transport::Tcp),
            "opportunistic" => {
                services.add(address, if port == 0 { 853 } else { port }, Transport::Tcp);
                services.add_plain_dns(address, if port == 0 { 53 } else { port });
            }
            "no" | "" => services.add_plain_dns(address, if port == 0 { 53 } else { port }),
            _ => return Err(NetworkError::Platform),
        }
    }
    Ok(())
}

async fn manager(
    connection: &Connection,
    services: &mut Services,
    dns: bool,
) -> Result<(), NetworkError> {
    let manager = proxy(
        connection,
        "org.freedesktop.NetworkManager",
        "/org/freedesktop/NetworkManager",
        "org.freedesktop.NetworkManager",
    )
    .await?;
    let active: Vec<OwnedObjectPath> = manager
        .get_property("ActiveConnections")
        .await
        .map_err(|_| NetworkError::Platform)?;
    for path in active {
        let active = proxy(
            connection,
            "org.freedesktop.NetworkManager",
            path.as_str(),
            "org.freedesktop.NetworkManager.Connection.Active",
        )
        .await?;
        if dns {
            for (property, interface) in [
                ("Ip4Config", "org.freedesktop.NetworkManager.IP4Config"),
                ("Ip6Config", "org.freedesktop.NetworkManager.IP6Config"),
            ] {
                let path: OwnedObjectPath = active
                    .get_property(property)
                    .await
                    .map_err(|_| NetworkError::Platform)?;
                if path.as_str() == "/" {
                    continue;
                }
                let config = proxy(
                    connection,
                    "org.freedesktop.NetworkManager",
                    path.as_str(),
                    interface,
                )
                .await?;
                let data: Vec<HashMap<String, OwnedVariant>> = config
                    .get_property("NameserverData")
                    .await
                    .map_err(|_| NetworkError::Platform)?;
                for server in data {
                    let value = server.get("address").ok_or(NetworkError::Platform)?;
                    let text = <&str>::try_from(value).map_err(|_| NetworkError::Platform)?;
                    services.add_plain_dns(text.parse().map_err(|_| NetworkError::Platform)?, 53);
                }
            }
        }
        for (property, interface) in [
            ("Dhcp4Config", "org.freedesktop.NetworkManager.DHCP4Config"),
            ("Dhcp6Config", "org.freedesktop.NetworkManager.DHCP6Config"),
        ] {
            let path: OwnedObjectPath = active
                .get_property(property)
                .await
                .map_err(|_| NetworkError::Platform)?;
            if path.as_str() == "/" {
                continue;
            }
            let config = proxy(
                connection,
                "org.freedesktop.NetworkManager",
                path.as_str(),
                interface,
            )
            .await?;
            let options: HashMap<String, OwnedVariant> = config
                .get_property("Options")
                .await
                .map_err(|_| NetworkError::Platform)?;
            for (key, value) in options {
                if let Ok(value) = <&str>::try_from(&value) {
                    option(services, &key, value)?;
                }
            }
        }
    }
    Ok(())
}

fn address(family: i32, bytes: &[u8]) -> Result<IpAddr, NetworkError> {
    match family {
        2 => Ok(IpAddr::V4(Ipv4Addr::from(
            <[u8; 4]>::try_from(bytes).map_err(|_| NetworkError::Platform)?,
        ))),
        10 => Ok(IpAddr::V6(Ipv6Addr::from(
            <[u8; 16]>::try_from(bytes).map_err(|_| NetworkError::Platform)?,
        ))),
        _ => Err(NetworkError::Platform),
    }
}

fn resolv_conf(services: &mut Services, contents: &str) -> Result<(), NetworkError> {
    for line in contents.lines() {
        let mut words = line
            .split(['#', ';'])
            .next()
            .unwrap_or("")
            .split_whitespace();
        if words.next() == Some("nameserver") {
            let server = words
                .next()
                .ok_or(NetworkError::Platform)?
                .parse()
                .map_err(|_| NetworkError::Platform)?;
            services.add_plain_dns(server, 53);
        }
    }
    Ok(())
}

fn lease(services: &mut Services, contents: &str) -> Result<(), NetworkError> {
    for line in contents.lines().filter(|line| !line.starts_with('#')) {
        if let Some((key, value)) = line.split_once('=') {
            option(services, key, value)?;
        }
    }
    Ok(())
}

fn option(services: &mut Services, key: &str, value: &str) -> Result<(), NetworkError> {
    match key {
        "SERVER_ADDRESS" | "dhcp_server_identifier" => services.add(
            value.parse().map_err(|_| NetworkError::Platform)?,
            67,
            Transport::Udp,
        ),
        "NTP" | "ntp_servers" => services
            .time_hosts
            .extend(value.split_whitespace().map(str::to_owned)),
        "DNS" => {
            for address in value.split_whitespace() {
                services.add_plain_dns(address.parse().map_err(|_| NetworkError::Platform)?, 53);
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress::policy::Service;

    #[test]
    fn resolver_comments_and_both_address_families_are_preserved() {
        let mut services = Services::default();
        resolv_conf(
            &mut services,
            "nameserver 192.0.2.53 # configured\nnameserver 2001:db8::53\nsearch example.org\n",
        )
        .expect("resolver");
        assert!(services.rules.contains(&Service::new(
            "2001:db8::53".parse().expect("IPv6"),
            53,
            Transport::Tcp
        )));
        assert!(resolv_conf(&mut services, "nameserver invalid").is_err());
    }

    #[test]
    fn networkd_leases_keep_service_ports_narrow() {
        let mut services = Services::default();
        lease(
            &mut services,
            "SERVER_ADDRESS=192.0.2.1\nDNS=192.0.2.53\nNTP=192.0.2.123 ntp.example.org\n",
        )
        .expect("lease");
        assert!(services.rules.contains(&Service::new(
            "192.0.2.1".parse().expect("DHCP"),
            67,
            Transport::Udp
        )));
        assert_eq!(services.time_hosts, ["192.0.2.123", "ntp.example.org"]);
        assert!(address(10, &[0; 4]).is_err());
    }
}

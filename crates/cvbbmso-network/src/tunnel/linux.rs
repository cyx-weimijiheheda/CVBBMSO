//! Inspect kernel routes in every table, including policy-routing VPN tables.

use serde_json::Value;

use crate::{NetworkError, linux::read};

pub(super) async fn inspect() -> Result<bool, NetworkError> {
    let links = read("/usr/sbin/ip", &["-j", "-d", "link", "show"])
        .await
        .map_err(|_| NetworkError::Io)?;
    let links = parse_array(&links)?;
    for family in ["-4", "-6"] {
        let routes = read(
            "/usr/sbin/ip",
            &["-j", family, "route", "show", "table", "all"],
        )
        .await
        .map_err(|_| NetworkError::Io)?;
        if has_tunnel_route(&parse_array(&routes)?, &links)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn parse_array(text: &str) -> Result<Vec<Value>, NetworkError> {
    serde_json::from_str(text).map_err(|_| NetworkError::Platform)
}

fn internet_route(route: &Value) -> bool {
    matches!(
        route.get("dst").and_then(Value::as_str),
        Some(
            "default"
                | "0.0.0.0/0"
                | "::/0"
                | "0.0.0.0/1"
                | "128.0.0.0/1"
                | "::/1"
                | "8000::/1"
                | "2000::/3"
        )
    )
}

fn has_tunnel_route(routes: &[Value], links: &[Value]) -> Result<bool, NetworkError> {
    for route in routes.iter().filter(|route| internet_route(route)) {
        let mut devices = Vec::new();
        if let Some(device) = route.get("dev").and_then(Value::as_str) {
            devices.push(device);
        }
        if let Some(hops) = route.get("nexthops").and_then(Value::as_array) {
            devices.extend(
                hops.iter()
                    .filter_map(|hop| hop.get("dev").and_then(Value::as_str)),
            );
        }
        for device in devices {
            let link = links
                .iter()
                .find(|link| link.get("ifname").and_then(Value::as_str) == Some(device))
                .ok_or(NetworkError::Platform)?;
            let up = link
                .get("flags")
                .and_then(Value::as_array)
                .ok_or(NetworkError::Platform)?
                .iter()
                .any(|flag| flag.as_str() == Some("UP"));
            let kind = link.pointer("/linkinfo/info_kind").and_then(Value::as_str);
            if up
                && matches!(
                    kind,
                    Some(
                        "tun"
                            | "wireguard"
                            | "gre"
                            | "gretap"
                            | "ip6gre"
                            | "ip6gretap"
                            | "ipip"
                            | "sit"
                            | "vti"
                            | "vti6"
                            | "xfrm"
                    )
                )
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn links() -> Vec<Value> {
        vec![
            json!({"ifname":"vpn0","flags":["UP"],"linkinfo":{"info_kind":"wireguard"}}),
            json!({"ifname":"eth0","flags":["UP"]}),
            json!({"ifname":"docker0","flags":["UP"],"linkinfo":{"info_kind":"bridge"}}),
        ]
    }

    #[test]
    fn policy_and_split_default_tunnels_are_detected() {
        for destination in [
            "default",
            "0.0.0.0/1",
            "128.0.0.0/1",
            "::/1",
            "8000::/1",
            "2000::/3",
        ] {
            assert!(
                has_tunnel_route(
                    &[json!({"dst":destination,"dev":"vpn0","table":51820})],
                    &links()
                )
                .expect("routes")
            );
        }
    }

    #[test]
    fn idle_tunnels_private_routes_and_bridges_are_not_blocked() {
        for (destination, device) in [
            ("default", "eth0"),
            ("default", "docker0"),
            ("10.0.0.0/8", "vpn0"),
        ] {
            assert!(
                !has_tunnel_route(&[json!({"dst":destination,"dev":device})], &links())
                    .expect("routes")
            );
        }
        assert!(!has_tunnel_route(&[], &links()).expect("idle tunnel"));
    }

    #[test]
    fn multipath_routes_and_missing_interfaces_are_not_ignored() {
        assert!(
            has_tunnel_route(
                &[json!({"dst":"default","nexthops":[{"dev":"vpn0"}]})],
                &links()
            )
            .expect("multipath")
        );
        assert!(has_tunnel_route(&[json!({"dst":"default","dev":"missing"})], &links()).is_err());
        assert!(parse_array("permission denied").is_err());
    }
}

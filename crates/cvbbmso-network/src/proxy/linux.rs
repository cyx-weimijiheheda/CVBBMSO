//! Effective user-session proxy settings, independent of the distribution.

use super::{ProxyFacts, ProxyState};
use crate::{NetworkError, linux::read};

pub(super) async fn inspect() -> Result<ProxyState, NetworkError> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let kde = desktop
        .split(':')
        .any(|part| part.eq_ignore_ascii_case("KDE"));
    let gnome = desktop
        .split(':')
        .any(|part| part.eq_ignore_ascii_case("GNOME"));
    let mut states = Vec::new();
    // WebKitGTK can consult GSettings even outside GNOME. Read it whenever
    // the schema exists, without treating unrelated desktop settings as active.
    match read("/usr/bin/gsettings", &["list-schemas"]).await {
        Ok(schemas) if schemas.lines().any(|line| line == "org.gnome.system.proxy") => {
            states.push(gnome_state().await);
        }
        Ok(_) if !gnome => {}
        Err(error) if !gnome && error.kind() == std::io::ErrorKind::NotFound => {}
        _ => states.push(ProxyState::Unknown),
    }
    if kde {
        states.push(kde_state().await);
    }
    // An unrecognised session must not be certified by absence of settings.
    if states.is_empty() {
        return Ok(ProxyState::Unknown);
    }
    Ok(combine(&states))
}

fn combine(states: &[ProxyState]) -> ProxyState {
    if states.contains(&ProxyState::Configured) {
        ProxyState::Configured
    } else if states.contains(&ProxyState::Unknown) {
        ProxyState::Unknown
    } else {
        ProxyState::Clear
    }
}

async fn setting(schema: &str, key: &str) -> Option<String> {
    read("/usr/bin/gsettings", &["get", schema, key]).await.ok()
}

async fn gnome_state() -> ProxyState {
    let Some(mode) = setting("org.gnome.system.proxy", "mode").await else {
        return ProxyState::Unknown;
    };
    let mode = mode.trim();
    match mode {
        "'none'" => ProxyState::Clear,
        "'auto'" => pac_state(
            setting("org.gnome.system.proxy", "autoconfig-url")
                .await
                .as_deref(),
        ),
        "'manual'" => {
            let mut facts = ProxyFacts::default();
            for schema in [
                "org.gnome.system.proxy.http",
                "org.gnome.system.proxy.https",
                "org.gnome.system.proxy.socks",
            ] {
                let host = setting(schema, "host").await;
                let port = setting(schema, "port").await;
                let state = manual_state(host.as_deref(), port.as_deref());
                facts.target |= state == ProxyState::Configured;
                facts.unreadable |= state == ProxyState::Unknown;
            }
            facts.state()
        }
        _ => ProxyState::Unknown,
    }
}

fn nonempty_variant(value: &str) -> bool {
    let value = value.trim();
    value.len() >= 2
        && value.starts_with('\'')
        && value.ends_with('\'')
        && !value[1..value.len() - 1].trim().is_empty()
}

fn manual_state(host: Option<&str>, port: Option<&str>) -> ProxyState {
    let (Some(host), Some(port)) = (host, port) else {
        return ProxyState::Unknown;
    };
    let Ok(port) = port.trim().parse::<u16>() else {
        return ProxyState::Unknown;
    };
    if host.trim().len() < 2 || !host.trim().starts_with('\'') || !host.trim().ends_with('\'') {
        return ProxyState::Unknown;
    }
    if nonempty_variant(host) {
        if port == 0 {
            ProxyState::Unknown
        } else {
            ProxyState::Configured
        }
    } else {
        ProxyState::Clear
    }
}

fn pac_state(url: Option<&str>) -> ProxyState {
    if url.is_some_and(nonempty_variant) {
        ProxyState::Configured
    } else {
        ProxyState::Unknown
    }
}

async fn kde_state() -> ProxyState {
    // KConfig performs XDG cascading and immutable-key handling; hand-parsing
    // ~/.config/kioslaverc would miss administrator overrides.
    let version = std::env::var("KDE_SESSION_VERSION").ok();
    for program in kde_programs(version.as_deref()) {
        match read(program, &kde_arguments("ProxyType", "0")).await {
            Ok(mode) => return kde_settings(program, &mode).await,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return ProxyState::Unknown,
        }
    }
    ProxyState::Unknown
}

fn kde_programs(version: Option<&str>) -> &'static [&'static str] {
    match version {
        Some("5") => &["/usr/bin/kreadconfig5"],
        Some("6") => &["/usr/bin/kreadconfig6"],
        None | Some("") => &["/usr/bin/kreadconfig6", "/usr/bin/kreadconfig5"],
        _ => &[],
    }
}

async fn kde_settings(program: &str, mode: &str) -> ProxyState {
    match mode.trim() {
        "0" => ProxyState::Clear,
        "1" => {
            let mut targets = Vec::new();
            for key in ["httpProxy", "httpsProxy", "socksProxy", "ftpProxy"] {
                let Some(target) = kde_setting(program, key, "").await else {
                    return ProxyState::Unknown;
                };
                targets.push(target);
            }
            kde_manual(&targets)
        }
        "2" => match kde_setting(program, "Proxy Config Script", "").await {
            Some(script) if !script.trim().is_empty() => ProxyState::Configured,
            _ => ProxyState::Unknown,
        },
        "4" => {
            for key in ["httpProxy", "httpsProxy", "socksProxy", "ftpProxy"] {
                let Some(variable) = kde_setting(program, key, "").await else {
                    return ProxyState::Unknown;
                };
                if !variable.trim().is_empty()
                    && std::env::var(variable.trim()).is_ok_and(|value| !value.trim().is_empty())
                {
                    return ProxyState::Configured;
                }
            }
            ProxyState::Clear
        }
        _ => ProxyState::Unknown,
    }
}

fn kde_manual(targets: &[String]) -> ProxyState {
    if targets.iter().any(|target| !target.trim().is_empty()) {
        ProxyState::Configured
    } else {
        ProxyState::Unknown
    }
}

async fn kde_setting(program: &str, key: &str, default: &str) -> Option<String> {
    read(program, &kde_arguments(key, default)).await.ok()
}

fn kde_arguments<'a>(key: &'a str, default: &'a str) -> [&'a str; 8] {
    [
        "--file",
        "kioslaverc",
        "--group",
        "Proxy Settings",
        "--key",
        key,
        "--default",
        default,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kde_uses_the_session_major_version() {
        assert_eq!(kde_programs(Some("5")), &["/usr/bin/kreadconfig5"]);
        assert_eq!(kde_programs(Some("6")), &["/usr/bin/kreadconfig6"]);
        assert_eq!(
            kde_programs(None),
            &["/usr/bin/kreadconfig6", "/usr/bin/kreadconfig5"]
        );
        assert_eq!(kde_programs(Some("unknown")), &[] as &[&str]);
    }

    #[test]
    fn enabled_sources_are_aggregated_conservatively() {
        assert_eq!(
            combine(&[ProxyState::Clear, ProxyState::Unknown]),
            ProxyState::Unknown
        );
        assert_eq!(
            combine(&[ProxyState::Unknown, ProxyState::Configured]),
            ProxyState::Configured
        );
        assert_eq!(combine(&[ProxyState::Clear]), ProxyState::Clear);
    }

    #[test]
    fn manual_proxy_requires_readable_settings() {
        assert_eq!(manual_state(Some("'"), Some("8080")), ProxyState::Unknown);
        assert_eq!(
            manual_state(Some("'proxy.example'"), Some("8080")),
            ProxyState::Configured
        );
        assert_eq!(manual_state(Some("''"), Some("8080")), ProxyState::Clear);
        assert_eq!(
            manual_state(Some("'proxy.example'"), Some("0")),
            ProxyState::Unknown
        );
        assert_eq!(manual_state(None, Some("8080")), ProxyState::Unknown);
        assert_eq!(
            manual_state(Some("'proxy.example'"), Some("65536")),
            ProxyState::Unknown
        );
    }

    #[test]
    fn empty_kde_manual_mode_is_not_certified_clear() {
        assert_eq!(kde_manual(&[String::new()]), ProxyState::Unknown);
        assert_eq!(
            kde_manual(&[String::new(), "socks://127.0.0.1:7890".into()]),
            ProxyState::Configured
        );
    }

    #[test]
    fn pac_is_never_executed_to_certify_a_direct_connection() {
        assert_eq!(
            pac_state(Some("'https://proxy.example/config.pac'")),
            ProxyState::Configured
        );
        assert_eq!(pac_state(Some("''")), ProxyState::Unknown);
        assert_eq!(pac_state(None), ProxyState::Unknown);
    }
}

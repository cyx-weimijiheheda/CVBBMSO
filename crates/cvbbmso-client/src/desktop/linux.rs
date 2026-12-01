//! Native GTK/WebKitGTK integration in the ordinary user's desktop session.

use super::{admission::Failure, cookie_scope::matches_cookie};
use cvbbmso_exam::{CaptureSource, DisplayHint};
use gtk::prelude::*;
use std::io;
use tauri::{AppHandle, Manager, Webview};
use url::Url;
use webkit2gtk::{SettingsExt, WebViewExt};

#[cfg(not(test))]
pub(super) fn is_root() -> bool {
    // SAFETY: geteuid has no arguments or pointer preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "shared native cookie boundary owns the identity URL"
)]
pub(super) fn cookie_pairs(
    browser: &Webview,
    identity: Url,
) -> tauri::Result<Vec<(String, String)>> {
    Ok(browser
        .cookies()?
        .into_iter()
        .filter(|cookie| {
            matches_cookie(
                &identity,
                cookie.domain(),
                cookie.path(),
                cookie.secure().unwrap_or(false),
            ) && cookie
                .expires_datetime()
                .is_none_or(|expires| expires > time::OffsetDateTime::now_utc())
        })
        .map(|cookie| (cookie.name().to_owned(), cookie.value().to_owned()))
        .collect())
}

pub(super) fn lock_down(browser: &Webview) -> tauri::Result<()> {
    browser.with_webview(|native| {
        if let Some(settings) = WebViewExt::settings(&native.inner()) {
            settings.set_enable_developer_extras(false);
        }
    })
}

#[cfg(test)]
pub(super) fn assert_locked(browser: &Webview) -> tauri::Result<()> {
    let (send, receive) = std::sync::mpsc::channel();
    browser.with_webview(move |native| {
        let locked = WebViewExt::settings(&native.inner())
            .is_some_and(|settings| !settings.enables_developer_extras());
        let _ = send.send(locked);
    })?;
    if receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .map_err(io::Error::other)?
    {
        Ok(())
    } else {
        Err(io::Error::other("WebKitGTK debugging is enabled").into())
    }
}

pub(super) async fn capture_source(app: &AppHandle, label: &str) -> Result<CaptureSource, Failure> {
    let (send, receive) = tokio::sync::oneshot::channel();
    let current = app.clone();
    let label = label.to_owned();
    app.run_on_main_thread(move || {
        let hint = (|| -> tauri::Result<DisplayHint> {
            let native = current
                .get_window(&label)
                .ok_or_else(|| io::Error::other("exam window is closed"))?
                .gtk_window()?;
            let window = native
                .window()
                .ok_or_else(|| io::Error::other("exam window is not mapped"))?;
            let monitor = native
                .display()
                .monitor_at_window(&window)
                .ok_or_else(|| io::Error::other("exam display is unavailable"))?;
            let bounds = monitor.geometry();
            let scale = if std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var("XDG_SESSION_TYPE").is_ok_and(|session| session == "wayland")
            {
                1
            } else {
                monitor.scale_factor()
            };
            let coordinate = |value: i32| {
                value
                    .checked_mul(scale)
                    .ok_or_else(|| io::Error::other("display geometry overflow"))
            };
            DisplayHint::new(
                coordinate(bounds.x())?,
                coordinate(bounds.y())?,
                coordinate(bounds.width())?,
                coordinate(bounds.height())?,
            )
            .map_err(|error| io::Error::other(error).into())
        })();
        let _ = send.send(hint);
    })
    .map_err(|_| Failure::LinuxScreenUnavailable)?;
    let hint = receive
        .await
        .map_err(|_| Failure::LinuxScreenUnavailable)?
        .map_err(|_| Failure::LinuxScreenUnavailable)?;
    tauri::async_runtime::spawn_blocking(move || {
        let source =
            CaptureSource::detect(Some(&hint)).map_err(cvbbmso_exam::ExamError::Recording)?;
        source.check().map_err(cvbbmso_exam::ExamError::Recording)?;
        Ok::<_, cvbbmso_exam::ExamError>(source)
    })
    .await
    .map_err(|_| Failure::LinuxScreenUnavailable)?
    .map_err(|error| {
        tracing::warn!(%error, "screen preflight failed");
        Failure::LinuxScreenUnavailable
    })
}

/// Check tools before asking for administrator authorization.
pub(super) async fn check_environment() -> Result<(), Failure> {
    tokio::task::spawn_blocking(|| {
        use std::os::unix::fs::PermissionsExt;
        for path in [
            "/usr/bin/pkexec",
            "/usr/sbin/nft",
            "/usr/sbin/ip",
            "/usr/bin/gsettings",
            "/usr/bin/systemd-detect-virt",
            "/usr/bin/systemctl",
        ] {
            let metadata = std::fs::metadata(path).map_err(|_| Failure::LinuxToolsUnavailable)?;
            if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                return Err(Failure::LinuxToolsUnavailable);
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| Failure::LinuxToolsUnavailable)??;
    let mut command = tokio::process::Command::new("/usr/bin/systemctl");
    command
        .args(["is-active", "cvbbmso-egress-recover.timer"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(std::time::Duration::from_secs(3), command.status()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(Failure::LinuxServicesUnavailable),
    }
}

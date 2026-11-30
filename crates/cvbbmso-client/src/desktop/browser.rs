use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{
    LogicalPosition, LogicalSize, Rect, WebviewBuilder, Window, webview::NewWindowResponse,
};

#[cfg(any(windows, target_os = "linux"))]
use super::platform;
use super::{
    AppHandle, Desktop, Manager, OJ, OJ_WINDOW, PREFLIGHT_BLOCKED, Preflight, Url, Webview,
    WebviewUrl, WindowEvent, admission, exam, is_local_ui,
};
use crate::policy::permits;

pub(super) const TOOLBAR: &str = "accoding-toolbar";
const TOOLBAR_PATH: &str = "accoding.html";
const TOOLBAR_HEIGHT: f64 = 48.0;
const BOOTSTRAP: &str = "about:blank";
const TOOLBAR_ERROR: &str = "当前页面暂无法执行该操作，请稍后再试。";

pub(super) fn open(app: &AppHandle, desktop: &Desktop) -> tauri::Result<()> {
    if let Some(browser) = app.get_webview(OJ) {
        if !app.state::<exam::ExamSession>().needs_sign_in() {
            return show(&browser);
        }
        // Keep the window and persistent cookie store, but discard the old account's history.
        browser.close()?;
    }

    std::fs::create_dir_all(&desktop.data_dir)?;
    let window = match app.get_window(OJ_WINDOW) {
        Some(window) => window,
        None => tauri::WindowBuilder::new(app, OJ_WINDOW)
            .title("Accoding")
            .inner_size(1120.0, 780.0)
            .min_inner_size(360.0, 260.0)
            .visible(false)
            .build()?,
    };
    let result = initialize(&window, app, desktop);
    if result.is_err() {
        let _ = window.destroy();
    }
    result
}

fn initialize(window: &Window, app: &AppHandle, desktop: &Desktop) -> tauri::Result<()> {
    let size = window.inner_size()?.to_logical(window.scale_factor()?);
    if window.get_webview(TOOLBAR).is_none() {
        let toolbar = WebviewBuilder::new(TOOLBAR, WebviewUrl::App(TOOLBAR_PATH.into()))
            .devtools(false)
            .on_navigation(|url| is_local_ui(url) && url.path() == "/accoding.html")
            .on_new_window(|_, _| NewWindowResponse::Deny);
        window.add_child(
            toolbar,
            LogicalPosition::new(0.0, 0.0),
            LogicalSize::new(size.width, TOOLBAR_HEIGHT),
        )?;
    }
    let browser = window.add_child(
        restricted_webview(app, desktop)?,
        LogicalPosition::new(0.0, TOOLBAR_HEIGHT),
        LogicalSize::new(size.width, (size.height - TOOLBAR_HEIGHT).max(0.0)),
    )?;
    #[cfg(any(windows, target_os = "linux"))]
    platform::lock_down(&browser)?;
    // The empty startup document may not emit a page-load event. Navigate
    // natively after the platform restrictions have been applied.
    browser.navigate(desktop.login.clone())?;
    resize(window);
    show(&browser)
}

fn show(browser: &Webview) -> tauri::Result<()> {
    let window = browser.window();
    window.show()?;
    window.set_focus()?;
    browser.set_focus()
}

pub(super) fn handle_window_event(window: &Window, event: &WindowEvent) {
    match event {
        // Hiding preserves both the page history and the native cookie store.
        WindowEvent::CloseRequested { api, .. } if window.hide().is_ok() => api.prevent_close(),
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => resize(window),
        _ => {}
    }
}

fn resize(window: &Window) {
    let (Ok(size), Ok(scale)) = (window.inner_size(), window.scale_factor()) else {
        return;
    };
    let size = size.to_logical::<f64>(scale);
    if let Some(toolbar) = window.get_webview(TOOLBAR) {
        let _ = toolbar.set_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(size.width, TOOLBAR_HEIGHT).into(),
        });
    }
    if let Some(browser) = window.get_webview(OJ) {
        let _ = browser.set_bounds(Rect {
            position: LogicalPosition::new(0.0, TOOLBAR_HEIGHT).into(),
            size: LogicalSize::new(size.width, (size.height - TOOLBAR_HEIGHT).max(0.0)).into(),
        });
    }
}

fn restricted_webview(
    app: &AppHandle,
    desktop: &Desktop,
) -> tauri::Result<WebviewBuilder<tauri::Wry>> {
    let origin = desktop.login.origin();
    let navigation_app = app.clone();
    let popup_origin = origin.clone();
    let popup_app = app.clone();
    #[cfg(test)]
    let blocked = desktop.blocked.clone();
    #[cfg(test)]
    let blocked_popup = blocked.clone();
    let blank = Url::parse(BOOTSTRAP).map_err(tauri::Error::InvalidUrl)?;
    let first_navigation = AtomicBool::new(true);
    Ok(WebviewBuilder::new(OJ, WebviewUrl::External(blank))
        .incognito(cfg!(test))
        .data_directory(desktop.data_dir.join("accoding"))
        .devtools(false)
        .on_navigation(move |url| {
            if first_navigation.swap(false, Ordering::Relaxed) && url.as_str() == BOOTSTRAP {
                return true;
            }
            let allowed = permits(&origin, url);
            if !allowed {
                report_denied_origin(&navigation_app, &origin, url);
                #[cfg(test)]
                if let Some(report) = &blocked {
                    let _ = report.send(("navigation", url.clone()));
                }
            }
            allowed
        })
        .on_new_window(move |url, _| {
            if permits(&popup_origin, &url) {
                let app = popup_app.clone();
                let _ = popup_app.run_on_main_thread(move || {
                    if let Some(browser) = app.get_webview(OJ) {
                        let _ = browser.navigate(url);
                    }
                });
            } else {
                report_denied_origin(&popup_app, &popup_origin, &url);
                #[cfg(test)]
                if let Some(report) = &blocked_popup {
                    let _ = report.send(("popup", url));
                }
            }
            NewWindowResponse::Deny
        }))
}

fn report_denied_origin(app: &AppHandle, allowed: &url::Origin, url: &Url) {
    if let Some(sessions) = app.try_state::<exam::ExamSession>() {
        sessions.navigation_denied(allowed, url);
    }
}

#[cfg(target_os = "macos")]
pub(super) fn is_home(url: &Url) -> bool {
    let routes_away_from_home = url
        .fragment()
        .is_some_and(|fragment| fragment.starts_with('/') && !matches!(fragment, "/" | "/index"));
    matches!(url.path(), "/" | "/index") && !routes_away_from_home
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Navigation {
    Back,
    Reload,
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "Tauri owns command arguments"
)]
#[tauri::command]
pub(super) fn navigate_accoding(
    app: AppHandle,
    webview: Webview,
    action: Navigation,
) -> Result<(), &'static str> {
    require_toolbar(&app, &webview)?;
    let browser = app.get_webview(OJ).ok_or(TOOLBAR_ERROR)?;
    let login = app.state::<Desktop>().login.clone();
    let origin =
        serde_json::to_string(&login.origin().ascii_serialization()).map_err(|_| TOOLBAR_ERROR)?;
    match action {
        #[cfg(any(windows, target_os = "linux"))]
        Navigation::Back => {
            let login_path = serde_json::to_string(login.path()).map_err(|_| TOOLBAR_ERROR)?;
            let script = include_str!("browser-navigation.js");
            browser
                .eval(format!("{script}({origin}, {login_path})"))
                .map_err(|_| TOOLBAR_ERROR)
        }
        #[cfg(target_os = "macos")]
        Navigation::Back => super::platform::go_back(&browser, login).map_err(|_| TOOLBAR_ERROR),
        Navigation::Reload => browser
            .eval(format!(
                "if (window.location.origin === {origin}) window.location.reload()"
            ))
            .map_err(|_| TOOLBAR_ERROR),
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "Tauri owns command arguments"
)]
#[tauri::command]
pub(super) fn accoding_address(
    app: AppHandle,
    webview: Webview,
) -> Result<Option<String>, &'static str> {
    require_toolbar(&app, &webview)?;
    let origin = app.state::<Desktop>().login.origin();
    Ok(app
        .get_webview(OJ)
        .and_then(|browser| browser.url().ok())
        .filter(|url| permits(&origin, url))
        .map(String::from))
}

fn require_toolbar(app: &AppHandle, webview: &Webview) -> Result<(), &'static str> {
    if webview.label() != TOOLBAR || webview.window().label() != OJ_WINDOW {
        return Err(TOOLBAR_ERROR);
    }
    if !app.state::<Preflight>().is_admitted() {
        return Err(PREFLIGHT_BLOCKED);
    }
    app.state::<admission::Admission>().require_ready()
}

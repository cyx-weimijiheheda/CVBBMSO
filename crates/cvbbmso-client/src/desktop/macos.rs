use std::{io, path::Path, ptr::NonNull, sync::mpsc, time::Duration};

use block2::RcBlock;
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSArray, NSHTTPCookie, NSURL};
use objc2_web_kit::WKWebView;
use tauri::Webview;
use url::Url;

#[path = "macos/authorization.rs"]
pub(super) mod authorization;
#[path = "macos/cookie_scope.rs"]
mod cookie_scope;

use super::admission::Failure;
use super::browser::is_home;
use crate::policy::permits;
use cookie_scope::matches_cookie;

#[cfg(not(test))]
pub(super) fn is_root() -> bool {
    // SAFETY: geteuid has no arguments or memory preconditions.
    unsafe { libc::geteuid() == 0 }
}

pub(super) fn is_in_installed_bundle() -> bool {
    const INSTALLED: &str =
        "/Library/Application Support/com.cvbbmso-client/CVBBMSO.app/Contents/MacOS/cvbbmso-client";
    running_at(INSTALLED)
}

pub(super) fn is_in_applications() -> bool {
    running_at("/Applications/CVBBMSO.app/Contents/MacOS/cvbbmso-client")
}

fn running_at(expected: &str) -> bool {
    let Ok(expected) = Path::new(expected).canonicalize() else {
        return false;
    };
    std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .is_ok_and(|path| path == expected)
}

pub(super) fn screen_permission() -> Result<(), Failure> {
    if CGPreflightScreenCaptureAccess() {
        return Ok(());
    }
    let granted = CGRequestScreenCaptureAccess();
    if CGPreflightScreenCaptureAccess() {
        Ok(())
    } else if granted {
        Err(Failure::ScreenRestartRequired)
    } else {
        Err(Failure::ScreenPermission)
    }
}

pub(super) fn go_back(browser: &Webview, login: Url) -> tauri::Result<()> {
    let home = login.join("/index").map_err(tauri::Error::InvalidUrl)?;
    let home = serde_json::to_string(home.as_str()).map_err(io::Error::other)?;
    let origin = login.origin();
    let browser_for_home = browser.clone();
    browser.with_webview(move |native| {
        // SAFETY: Tauri supplies the live WKWebView on its UI thread. The
        // target item is taken from that same view's current back list.
        unsafe {
            let webview = &*native.inner().cast::<WKWebView>();
            let Some(current) = webview.URL().as_deref().and_then(parse_native_url) else {
                return;
            };
            if !permits(&origin, &current) || current.path() == login.path() || is_home(&current) {
                return;
            }
            if let Some(item) = webview.backForwardList().backItem()
                && parse_native_url(&item.URL()).is_some_and(|previous| {
                    permits(&origin, &previous) && previous.path() != login.path()
                })
            {
                let _ = webview.goToBackForwardListItem(&item);
                return;
            }
        }
        let _ = browser_for_home.eval(format!("window.location.replace({home})"));
    })
}

fn parse_native_url(url: &NSURL) -> Option<Url> {
    Url::parse(&url.absoluteString()?.to_string()).ok()
}

pub(super) fn cookie_pairs(
    browser: &Webview,
    identity: Url,
) -> tauri::Result<Vec<(String, String)>> {
    // Tauri's URL helper uses Wry's exact-domain lookup on WebKit. Read the
    // original domain and path to also handle valid parent-domain cookies.
    let (send, receive) = mpsc::channel();
    browser.with_webview(move |native| {
        // SAFETY: Tauri supplies a live WKWebView on its UI thread for this callback.
        unsafe {
            let webview = &*native.inner().cast::<WKWebView>();
            let store = webview.configuration().websiteDataStore().httpCookieStore();
            store.getAllCookies(&RcBlock::new(
                move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
                    let pairs = cookies
                        .as_ref()
                        .to_vec()
                        .into_iter()
                        .filter(|cookie| {
                            matches_cookie(
                                &identity,
                                Some(&cookie.domain().to_string()),
                                Some(&cookie.path().to_string()),
                                cookie.isSecure(),
                            ) && cookie
                                .expiresDate()
                                .is_none_or(|date| date.timeIntervalSinceNow() > 0.0)
                        })
                        .map(|cookie| (cookie.name().to_string(), cookie.value().to_string()))
                        .collect();
                    let _ = send.send(pairs);
                },
            ));
        }
    })?;
    receive
        .recv_timeout(Duration::from_secs(10))
        .map_err(|error| io::Error::other(error).into())
}

#[cfg(test)]
pub(super) fn assert_locked(browser: &Webview) -> tauri::Result<()> {
    let (send, receive) = mpsc::channel();
    browser.with_webview(move |native| {
        // SAFETY: The smoke environment runs macOS 13.3 or later. This is the
        // live WKWebView on its owning UI thread.
        let inspectable = unsafe { (&*native.inner().cast::<WKWebView>()).isInspectable() };
        let _ = send.send(inspectable);
    })?;
    if receive
        .recv_timeout(Duration::from_secs(10))
        .map_err(io::Error::other)?
    {
        return Err(io::Error::other("WKWebView inspection is enabled").into());
    }
    Ok(())
}

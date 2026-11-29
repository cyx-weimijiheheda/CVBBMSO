use std::{cell::Cell, io, rc::Rc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::Webview;
use tokio::sync::{mpsc, oneshot};
use url::{Origin, Url};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2,
    NavigationCompletedEventHandler, NavigationStartingEventHandler, take_pwstr,
};
use windows_core::{BOOL, HSTRING, PWSTR};

use crate::{desktop::browser::NavigationOutcome, policy::permits};

const BACK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Plan {
    Unchanged,
    Navigate(Request),
}

#[derive(Deserialize, Serialize)]
struct Request {
    source: String,
    current_key: Option<String>,
    target: String,
    key: Option<String>,
}

pub(in crate::desktop) async fn go_back(
    browser: &Webview,
    login: &Url,
) -> tauri::Result<NavigationOutcome> {
    tokio::time::timeout(BACK_TIMEOUT, back(browser, login))
        .await
        .map_err(io::Error::other)?
}

async fn back(browser: &Webview, login: &Url) -> tauri::Result<NavigationOutcome> {
    let origin = login.origin();
    let serialized_origin =
        serde_json::to_string(&origin.ascii_serialization()).map_err(io::Error::other)?;
    let login_path = serde_json::to_string(login.path()).map_err(io::Error::other)?;
    let script = include_str!("../browser-navigation.js");
    let (send_plan, plan) = oneshot::channel();
    let send_plan = std::sync::Mutex::new(Some(send_plan));
    browser.eval_with_callback(
        format!("{script}({serialized_origin}, {login_path})"),
        move |result| {
            if let Ok(mut send) = send_plan.lock()
                && let Some(send) = send.take()
            {
                let _ = send.send(result);
            }
        },
    )?;
    let plan = plan.await.map_err(io::Error::other)?;
    let Plan::Navigate(request) = serde_json::from_str(&plan).map_err(io::Error::other)? else {
        return Ok(NavigationOutcome::Unchanged);
    };
    let source = Url::parse(&request.source).map_err(tauri::Error::InvalidUrl)?;
    let target = Url::parse(&request.target).map_err(tauri::Error::InvalidUrl)?;
    if !permits(&origin, &source)
        || !permits(&origin, &target)
        || target.path() == login.path()
        || (request.key.is_none()
            && target != login.join("/index").map_err(tauri::Error::InvalidUrl)?)
    {
        return Err(io::Error::other("Back target is not allowed").into());
    }

    let script = include_str!("back.js");
    let request = serde_json::to_string(&request).map_err(io::Error::other)?;
    let parameters = HSTRING::from(
        json!({
            "expression": format!("{script}({request}, {})", BACK_TIMEOUT.as_millis()),
            "awaitPromise": true,
            "returnByValue": true,
        })
        .to_string(),
    );
    let (send_listeners, listeners) = oneshot::channel();
    let (send_outcome, mut outcome) = mpsc::unbounded_channel();
    let browser_for_cleanup = browser.clone();
    browser.with_webview(move |native| {
        if send_listeners.is_closed() {
            return;
        }
        // SAFETY: Tauri supplies a live controller and calls this on its UI thread.
        let result = unsafe { native.controller().CoreWebView2() }
            .and_then(|core| start(&core, origin, target, &parameters, send_outcome))
            .map(|tokens| Listeners {
                browser: browser_for_cleanup,
                tokens,
            });
        let _ = send_listeners.send(result);
    })?;
    let _listeners = listeners
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
    if outcome.recv().await == Some(true) {
        Ok(NavigationOutcome::Committed)
    } else {
        Err(io::Error::other("Back navigation did not commit").into())
    }
}

fn start(
    core: &ICoreWebView2,
    origin: Origin,
    target: Url,
    parameters: &HSTRING,
    outcome: mpsc::UnboundedSender<bool>,
) -> windows_core::Result<(i64, i64)> {
    let id = Rc::new(Cell::new(None));
    let started_id = Rc::clone(&id);
    let starting = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args.filter(|_| started_id.get().is_none()) else {
            return Ok(());
        };
        let mut uri = PWSTR::null();
        let mut navigation_id = 0;
        // SAFETY: WebView2 supplies live event args on the UI thread and the outputs are writable.
        unsafe {
            args.Uri(&raw mut uri)?;
            if Url::parse(&take_pwstr(uri)).is_ok_and(|url| url == target) {
                args.NavigationId(&raw mut navigation_id)?;
                started_id.set(Some(navigation_id));
            }
        }
        Ok(())
    }));
    let native_outcome = outcome.clone();
    let completed = NavigationCompletedEventHandler::create(Box::new(move |core, args| {
        if let (Some(core), Some(args), Some(started_id)) = (core, args, id.get()) {
            let mut navigation_id = 0;
            let mut success = BOOL::default();
            let mut uri = PWSTR::null();
            // SAFETY: The native subscription and all event arguments belong to this UI thread.
            unsafe {
                args.NavigationId(&raw mut navigation_id)?;
                if navigation_id != started_id {
                    return Ok(());
                }
                args.IsSuccess(&raw mut success)?;
                core.Source(&raw mut uri)?;
            }
            let allowed = Url::parse(&take_pwstr(uri)).is_ok_and(|url| permits(&origin, &url));
            let _ = native_outcome.send(success.as_bool() && allowed);
        }
        Ok(())
    }));
    let evaluated =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, value| {
            // Cross-document traversals can destroy the old execution context.
            // An explicit script result handles same-document commits and cancellations.
            if status.is_ok()
                && let Ok(value) = serde_json::from_str::<Value>(&value)
            {
                match value["result"]["value"].as_str() {
                    Some("committed") => {
                        let _ = outcome.send(true);
                    }
                    Some("failed") => {
                        let _ = outcome.send(false);
                    }
                    _ => {}
                }
            }
            Ok(())
        }));

    let mut starting_token = 0;
    let mut completed_token = 0;
    // SAFETY: The core and callbacks are owned by the UI thread; registration
    // and removal use the same core. The callback only observes navigation.
    unsafe {
        core.add_NavigationStarting(&starting, &raw mut starting_token)?;
        if let Err(error) = core.add_NavigationCompleted(&completed, &raw mut completed_token) {
            let _ = core.remove_NavigationStarting(starting_token);
            return Err(error);
        }
        let method = HSTRING::from("Runtime.evaluate");
        if let Err(error) = core.CallDevToolsProtocolMethod(&method, parameters, &evaluated) {
            let _ = core.remove_NavigationStarting(starting_token);
            let _ = core.remove_NavigationCompleted(completed_token);
            return Err(error);
        }
    }
    Ok((starting_token, completed_token))
}

struct Listeners {
    browser: Webview,
    tokens: (i64, i64),
}

impl Drop for Listeners {
    fn drop(&mut self) {
        let (starting, completed) = self.tokens;
        let _ = self.browser.with_webview(move |native| {
            // SAFETY: This runs on the original WebView2 UI thread and removes
            // only the subscriptions belonging to this return attempt.
            unsafe {
                if let Ok(core) = native.controller().CoreWebView2() {
                    let _ = core.remove_NavigationStarting(starting);
                    let _ = core.remove_NavigationCompleted(completed);
                }
            }
        });
    }
}

use std::{cell::Cell, io, rc::Rc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::Webview;
use tokio::sync::oneshot;
use url::{Origin, Url};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ContentLoadingEventHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, take_pwstr,
};
use windows_core::{BOOL, HSTRING, PWSTR};

use crate::policy::permits;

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

#[derive(Debug, thiserror::Error)]
pub(in crate::desktop) enum BackError {
    #[error(transparent)]
    Failed(#[from] tauri::Error),
    #[error("Back navigation could not be confirmed before the deadline")]
    Unconfirmed,
}

pub(in crate::desktop) async fn go_back(browser: &Webview, login: &Url) -> Result<(), BackError> {
    tokio::select! {
        biased;
        result = back(browser, login) => result.map_err(BackError::Failed),
        () = tokio::time::sleep(BACK_TIMEOUT) => Err(BackError::Unconfirmed),
    }
}

async fn back(browser: &Webview, login: &Url) -> tauri::Result<()> {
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
        return Ok(());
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
            "expression": format!("{script}({request})"),
            "awaitPromise": true,
            "returnByValue": true,
        })
        .to_string(),
    );
    let (send_listeners, listeners) = oneshot::channel();
    let (send_outcome, outcome) = oneshot::channel();
    let browser_for_cleanup = browser.clone();
    browser.with_webview(move |native| {
        if send_listeners.is_closed() {
            return;
        }
        // SAFETY: Tauri supplies a live controller and calls this on its UI thread.
        let result = unsafe { native.controller().CoreWebView2() }
            .and_then(|core| start(&core, origin, source, target, &parameters, send_outcome))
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
    match outcome.await.map_err(io::Error::other)? {
        Outcome::Committed => Ok(()),
        Outcome::Rejected => Err(io::Error::other("Back navigation did not commit").into()),
    }
}

enum Outcome {
    Committed,
    Rejected,
}

struct Attempt {
    id: Cell<Option<u64>>,
    outcome: Cell<Option<oneshot::Sender<Outcome>>>,
}

impl Attempt {
    fn settle(&self, outcome: Outcome) {
        if let Some(reply) = self.outcome.take() {
            let _ = reply.send(outcome);
        }
    }
}

fn start(
    core: &ICoreWebView2,
    origin: Origin,
    source: Url,
    target: Url,
    parameters: &HSTRING,
    outcome: oneshot::Sender<Outcome>,
) -> windows_core::Result<Subscriptions> {
    let attempt = Rc::new(Attempt {
        id: Cell::new(None),
        outcome: Cell::new(Some(outcome)),
    });
    let started = Rc::clone(&attempt);
    let starting = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args.filter(|_| started.id.get().is_none()) else {
            return Ok(());
        };
        let mut uri = PWSTR::null();
        let mut navigation_id = 0;
        // SAFETY: WebView2 supplies live event args on the UI thread and the outputs are writable.
        unsafe {
            args.Uri(&raw mut uri)?;
            if Url::parse(&take_pwstr(uri)).is_ok_and(|url| url == target) {
                args.NavigationId(&raw mut navigation_id)?;
                started.id.set(Some(navigation_id));
            }
        }
        Ok(())
    }));
    let committed = Rc::clone(&attempt);
    let commit_origin = origin.clone();
    let content = ContentLoadingEventHandler::create(Box::new(move |core, args| {
        if let (Some(core), Some(args), Some(started_id)) = (core, args, committed.id.get()) {
            let mut navigation_id = 0;
            let mut error_page = BOOL::default();
            // SAFETY: The event arguments are live on the UI thread and the outputs are writable.
            unsafe {
                args.NavigationId(&raw mut navigation_id)?;
                if navigation_id != started_id {
                    return Ok(());
                }
                args.IsErrorPage(&raw mut error_page)?;
            }
            // SourceChanged precedes ContentLoading. The new document is
            // committed even when its subresources have yet to finish.
            if error_page.as_bool() {
                committed.settle(Outcome::Rejected);
            } else if current_source(&core)?.is_some_and(|url| permits(&commit_origin, &url)) {
                committed.settle(Outcome::Committed);
            }
        }
        Ok(())
    }));
    let finished = Rc::clone(&attempt);
    let completed = NavigationCompletedEventHandler::create(Box::new(move |core, args| {
        if let (Some(core), Some(args), Some(started_id)) = (core, args, finished.id.get()) {
            let mut navigation_id = 0;
            let mut success = BOOL::default();
            // SAFETY: The native subscription and all event arguments belong to this UI thread.
            unsafe {
                args.NavigationId(&raw mut navigation_id)?;
                if navigation_id != started_id {
                    return Ok(());
                }
                args.IsSuccess(&raw mut success)?;
            }
            if !success.as_bool() {
                finished.settle(Outcome::Rejected);
            } else if current_source(&core)?
                .is_some_and(|url| url != source && permits(&origin, &url))
            {
                finished.settle(Outcome::Committed);
            }
        }
        Ok(())
    }));
    let evaluated_attempt = Rc::downgrade(&attempt);
    let evaluated =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, value| {
            // Cross-document traversals can destroy the old execution context.
            // An explicit script result handles same-document commits and cancellations.
            if let Some(attempt) = evaluated_attempt.upgrade()
                && status.is_ok()
                && let Ok(value) = serde_json::from_str::<Value>(&value)
            {
                match value["result"]["value"].as_str() {
                    Some("committed") => attempt.settle(Outcome::Committed),
                    Some("failed") => attempt.settle(Outcome::Rejected),
                    _ => {}
                }
            }
            Ok(())
        }));

    let mut starting_token = 0;
    // SAFETY: The core and callbacks are owned by the UI thread; registration
    // and removal use the same core. The callback only observes navigation.
    unsafe {
        core.add_NavigationStarting(&starting, &raw mut starting_token)?;
        let mut tokens = Subscriptions {
            starting: starting_token,
            content: None,
            completed: None,
        };
        let result = (|| {
            let mut token = 0;
            core.add_ContentLoading(&content, &raw mut token)?;
            tokens.content = Some(token);
            core.add_NavigationCompleted(&completed, &raw mut token)?;
            tokens.completed = Some(token);
            let method = HSTRING::from("Runtime.evaluate");
            core.CallDevToolsProtocolMethod(&method, parameters, &evaluated)
        })();
        if let Err(error) = result {
            tokens.detach(core);
            return Err(error);
        }
        Ok(tokens)
    }
}

fn current_source(core: &ICoreWebView2) -> windows_core::Result<Option<Url>> {
    let mut uri = PWSTR::null();
    // SAFETY: Called on the owning UI thread with a live WebView2 and writable output.
    unsafe { core.Source(&raw mut uri)? };
    Ok(Url::parse(&take_pwstr(uri)).ok())
}

#[derive(Clone, Copy)]
struct Subscriptions {
    starting: i64,
    content: Option<i64>,
    completed: Option<i64>,
}

impl Subscriptions {
    fn detach(self, core: &ICoreWebView2) {
        // SAFETY: The caller is on the UI thread of the same WebView2 used to register these tokens.
        unsafe {
            let _ = core.remove_NavigationStarting(self.starting);
            if let Some(content) = self.content {
                let _ = core.remove_ContentLoading(content);
            }
            if let Some(completed) = self.completed {
                let _ = core.remove_NavigationCompleted(completed);
            }
        }
    }
}

struct Listeners {
    browser: Webview,
    tokens: Subscriptions,
}

impl Drop for Listeners {
    fn drop(&mut self) {
        let tokens = self.tokens;
        let _ = self.browser.with_webview(move |native| {
            // SAFETY: This runs on the original WebView2 UI thread and removes
            // only the subscriptions belonging to this return attempt.
            unsafe {
                if let Ok(core) = native.controller().CoreWebView2() {
                    tokens.detach(&core);
                }
            }
        });
    }
}

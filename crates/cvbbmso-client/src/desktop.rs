use std::{io, path::PathBuf, sync::Mutex};

mod admission;
mod browser;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod cookie_scope;
mod exam;
#[cfg(test)]
mod smoke;

use cvbbmso_accoding::{AccodingCookies, AccodingError};
use cvbbmso_exam::ExamError;
use cvbbmso_protocol::ExamSummary;
use reqwest::StatusCode;
use serde::Serialize;
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, Webview, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent, Wry, async_runtime, webview::NewWindowResponse,
};
use url::Url;

use crate::{
    host_probe,
    monitor::{Monitor, MonitorError},
    policy::{IDENTITY_URL, LOGIN_URL, server_origin},
    preflight::{Preflight, Verdict},
};

#[cfg_attr(target_os = "macos", path = "desktop/macos.rs")]
#[cfg_attr(windows, path = "desktop/windows.rs")]
#[cfg_attr(target_os = "linux", path = "desktop/linux.rs")]
mod platform;

const UI: &str = "student";
const OJ: &str = "accoding";
const OJ_WINDOW: &str = "accoding-window";
const SESSION_EVENT: &str = "accoding-session";

struct Desktop {
    login: Url,
    identity: Url,
    data_dir: PathBuf,
    browser_opening: Mutex<()>,
    monitor: Result<Monitor, MonitorError>,
    #[cfg(test)]
    blocked: Option<tokio::sync::mpsc::UnboundedSender<(&'static str, Url)>>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum SessionObservation {
    CookieAvailable,
    CookieMissing,
}

impl Desktop {
    fn deployed(
        data_dir: PathBuf,
        raw_origin: Option<&str>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let origin = raw_origin
            .map(|raw| {
                server_origin(raw).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "CVBBMSO_SERVER_ORIGIN must be an HTTPS origin",
                    )
                })
            })
            .transpose()?;
        Ok(Self {
            login: Url::parse(LOGIN_URL)?,
            identity: Url::parse(IDENTITY_URL)?,
            data_dir,
            browser_opening: Mutex::new(()),
            monitor: Monitor::new(origin),
            #[cfg(test)]
            blocked: None,
        })
    }
}

pub fn run() -> tauri::Result<()> {
    #[cfg(test)]
    {
        #[cfg(target_os = "macos")]
        admission::fixture::check_startup_network_recovery();
        match std::env::args().nth(1).as_deref() {
            Some("--native-smoke") => return smoke::run(smoke::Case::Desktop, None),
            Some("--native-smoke-detected") => return smoke::run(smoke::Case::Detected, None),
            Some("--native-admission-exit") => {
                return smoke::run(smoke::Case::ExitDuringInstall, None);
            }
            Some("--native-admission-cleanup-failure") => {
                return smoke::run(smoke::Case::CleanupFailure, None);
            }
            Some("--native-exam-smoke") => return smoke::exams::launch(),
            Some("--native-recording-smoke") => return smoke::exams::launch_recording(),
            Some("--native-exam-smoke-child") => {
                let identity = std::env::args_os().nth(2).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "Missing fixture TLS identity")
                })?;
                let mode = std::env::args_os().nth(3);
                let case = match mode.as_deref().and_then(std::ffi::OsStr::to_str) {
                    Some("guard-loss") => smoke::Case::GuardLoss,
                    Some("recording") => smoke::Case::Recording,
                    Some("restored-recording") => smoke::Case::RestoredRecording,
                    _ => smoke::Case::Exam,
                };
                return smoke::run(case, Some(PathBuf::from(identity)));
            }
            Some("--native-vm-probe") => {
                let start = std::time::Instant::now();
                let verdict = async_runtime::block_on(host_probe::detect());
                println!(
                    "Native VM probe completed in {} ms.",
                    start.elapsed().as_millis()
                );
                println!(
                    "{}",
                    serde_json::to_string(&verdict).map_err(io::Error::other)?
                );
            }
            _ => {}
        }
        Ok(())
    }
    #[cfg(not(test))]
    {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if platform::is_root() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "CVBBMSO must run as the current console user",
            )
            .into());
        }
        let app = builder()
            .setup(|app| {
                let data_dir = app.path().app_local_data_dir()?;
                app.manage(Desktop::deployed(
                    data_dir,
                    option_env!("CVBBMSO_SERVER_ORIGIN"),
                )?);
                build_ui(app.handle())?;
                Ok(())
            })
            .build(tauri::generate_context!())?;
        let handle = app.handle().clone();
        let runtime_code = app.run_return(|app, event| exam::handle_exit(app, &event));
        let code = exam::exit_code(&handle, runtime_code);
        if code != 0 {
            std::process::exit(code);
        }
        Ok(())
    }
}

fn builder() -> tauri::Builder<Wry> {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            vm_preflight,
            admission::admission_status,
            #[cfg(target_os = "macos")]
            admission::authorize_macos_egress,
            open_accoding,
            browser::navigate_accoding,
            browser::accoding_address,
            inspect_session,
            list_exams,
            exam::open_exam,
            exam::get_exam_status,
            exam::close_exam,
            exam::confirm_exit,
        ])
        .on_window_event(|window, event| {
            if window.label() == OJ_WINDOW {
                browser::handle_window_event(window, event);
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.label() == UI
            {
                api.prevent_close();
                #[cfg(target_os = "macos")]
                if window
                    .app_handle()
                    .state::<admission::Admission>()
                    .is_authorizing()
                {
                    return;
                }
                let _ = window
                    .app_handle()
                    .emit_to(EventTarget::webview(UI), "confirm-exit", ());
            }
        })
}

fn build_ui(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    app.manage(Preflight::new());
    admission::Admission::launch(app);
    exam::ExamSession::launch(app);
    let window = WebviewWindowBuilder::new(app, UI, WebviewUrl::App("index.html".into()))
        .title("CVBBMSO")
        .inner_size(560.0, 540.0)
        .min_inner_size(340.0, 320.0)
        .devtools(false)
        .on_navigation(|url| is_local_ui(url) && matches!(url.path(), "" | "/" | "/index.html"))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build()?;
    schedule_preflight(app, false);
    Ok(window)
}

fn is_local_ui(url: &Url) -> bool {
    let origin = if cfg!(windows) {
        ("http", Some("tauri.localhost"))
    } else {
        ("tauri", Some("localhost"))
    };
    (url.scheme(), url.host_str()) == origin && url.port().is_none()
}

fn schedule_preflight(app: &AppHandle, retry: bool) {
    let probe = {
        #[cfg(test)]
        let app = app.clone();
        async move {
            #[cfg(test)]
            if let Some(probe) = app.try_state::<smoke::FakeProbe>() {
                return probe.next();
            }
            host_probe::detect().await
        }
    };
    if let Some(work) = app.state::<Preflight>().schedule(retry, probe) {
        let app = app.clone();
        async_runtime::spawn(async move {
            work.await;
            app.state::<admission::Admission>().start(&app, false);
        });
    }
}

#[tauri::command]
async fn vm_preflight(app: AppHandle, retry: bool) -> Verdict {
    if retry {
        schedule_preflight(&app, true);
    }
    app.state::<Preflight>().verdict().await
}

const PREFLIGHT_BLOCKED: &str = "请先等待设备检查通过后再继续操作。";

#[tauri::command]
async fn open_accoding(app: AppHandle) -> Result<(), &'static str> {
    const ERROR: &str = "无法打开 Accoding 窗口，请稍后重试；若持续失败，请重启客户端。";
    if !app.state::<Preflight>().is_admitted() {
        return Err(PREFLIGHT_BLOCKED);
    }
    app.state::<admission::Admission>().require_ready()?;
    async_runtime::spawn_blocking(move || {
        let desktop = app.state::<Desktop>();
        let _opening = desktop.browser_opening.lock().map_err(|_| ERROR)?;
        app.state::<admission::Admission>().require_ready()?;
        browser::open(&app, &desktop).map_err(|_| ERROR)
    })
    .await
    .map_err(|_| ERROR)?
}

fn read_cookies(browser: &Webview, identity: Url) -> Result<AccodingCookies, ReadSessionError> {
    let pairs = platform::cookie_pairs(browser, identity).map_err(|_| ReadSessionError::Native)?;
    AccodingCookies::from_pairs(pairs).map_err(ReadSessionError::Invalid)
}

enum ReadSessionError {
    BrowserClosed,
    Native,
    Invalid(AccodingError),
}

async fn current_cookies(app: &AppHandle) -> Result<AccodingCookies, ReadSessionError> {
    let browser = app.get_webview(OJ).ok_or(ReadSessionError::BrowserClosed)?;
    let identity = app.state::<Desktop>().identity.clone();
    async_runtime::spawn_blocking(move || read_cookies(&browser, identity))
        .await
        .map_err(|_| ReadSessionError::Native)?
}

#[tauri::command]
async fn inspect_session(app: AppHandle) -> Result<(), &'static str> {
    if !app.state::<Preflight>().is_admitted() {
        return Err(PREFLIGHT_BLOCKED);
    }
    app.state::<admission::Admission>().require_ready()?;
    let retry = app.state::<exam::ExamSession>().cookie_retry();
    let observation = match current_cookies(&app).await {
        Ok(cookies) => {
            if let Some(retry) = retry {
                retry.submit(cookies).await;
            }
            SessionObservation::CookieAvailable
        }
        Err(ReadSessionError::Invalid(AccodingError::MissingSession)) => {
            SessionObservation::CookieMissing
        }
        Err(ReadSessionError::BrowserClosed) => {
            return Err(
                "尚未打开 Accoding 窗口。请先点击「打开 Accoding」并登录账号，再点击「检查会话」。",
            );
        }
        Err(ReadSessionError::Invalid(_)) => {
            return Err("登录状态异常，请在 Accoding 窗口退出后重新登录，再点击「检查会话」。");
        }
        Err(ReadSessionError::Native) => {
            return Err(
                "暂时无法读取 Accoding 登录状态，请重试；若仍失败，请在 Accoding 窗口重新登录。",
            );
        }
    };
    app.emit_to(EventTarget::webview(UI), SESSION_EVENT, observation)
        .map_err(|_| "无法刷新登录状态显示，请重试。")
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ListExamsError {
    PreflightBlocked,
    SignInRequired,
    SessionUnreadable,
    MonitorUnconfigured,
    ConnectionFailed,
    ServiceUnavailable,
    UnexpectedResponse,
}

impl From<&MonitorError> for ListExamsError {
    fn from(error: &MonitorError) -> Self {
        match error {
            MonitorError::Configuration => Self::MonitorUnconfigured,
            MonitorError::Initialization(_) | MonitorError::Request(ExamError::Http(Some(_))) => {
                Self::ConnectionFailed
            }
            MonitorError::Request(ExamError::Auth) => Self::SignInRequired,
            MonitorError::Request(ExamError::HttpStatus(StatusCode::SERVICE_UNAVAILABLE)) => {
                Self::ServiceUnavailable
            }
            MonitorError::Request(_) => Self::UnexpectedResponse,
        }
    }
}

#[tauri::command]
async fn list_exams(app: AppHandle) -> Result<Vec<ExamSummary>, ListExamsError> {
    if !app.state::<Preflight>().is_admitted() {
        return Err(ListExamsError::PreflightBlocked);
    }
    let desktop = app.state::<Desktop>();
    let monitor = match desktop.monitor.as_ref() {
        Err(MonitorError::Configuration) => return Err(ListExamsError::MonitorUnconfigured),
        _ if !app.state::<admission::Admission>().is_ready() => {
            return Err(ListExamsError::PreflightBlocked);
        }
        monitor => monitor.map_err(ListExamsError::from)?,
    };
    let cookies = current_cookies(&app).await.map_err(|error| match error {
        ReadSessionError::BrowserClosed
        | ReadSessionError::Invalid(AccodingError::MissingSession) => {
            ListExamsError::SignInRequired
        }
        ReadSessionError::Native | ReadSessionError::Invalid(_) => {
            ListExamsError::SessionUnreadable
        }
    })?;
    monitor
        .list_exams(&cookies)
        .await
        .map(|response| response.items)
        .map_err(|error| ListExamsError::from(&error))
}

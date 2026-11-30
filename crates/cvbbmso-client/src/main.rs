//! Desktop entry point for the CVBBMSO student application.

#![cfg_attr(
    all(windows, not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod desktop;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[cfg_attr(target_os = "macos", path = "preflight/macos.rs")]
#[cfg_attr(windows, path = "preflight/windows.rs")]
#[cfg_attr(target_os = "linux", path = "preflight/linux.rs")]
mod host_probe;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod monitor;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod policy;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod preflight;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn main() -> tauri::Result<()> {
    desktop::run()
}

#[cfg(all(not(any(target_os = "macos", target_os = "linux", windows)), not(test)))]
fn main() {
    eprintln!("CVBBMSO Desktop requires Windows, macOS or Linux.");
    std::process::exit(1);
}

#[cfg(all(not(any(target_os = "macos", target_os = "linux", windows)), test))]
fn main() {}

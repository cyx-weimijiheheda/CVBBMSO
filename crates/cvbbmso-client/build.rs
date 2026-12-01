//! Generates the Windows/macOS application manifest and capability schemas.

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = tauri_build::AppManifest::new().commands(&[
        "vm_preflight",
        "admission_status",
        "authorize_macos_egress",
        "open_accoding",
        "navigate_accoding",
        "accoding_address",
        "inspect_session",
        "list_exams",
        "open_exam",
        "get_exam_status",
        "close_exam",
        "confirm_exit",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn main() {}

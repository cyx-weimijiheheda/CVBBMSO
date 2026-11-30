//! Diagnose native display capture without an exam or network guard.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = cvbbmso_recorder::CaptureSource::detect(None)?;
    println!("Selected source: {source:?}");
    source.check()?;
    println!("Received a display frame successfully.");
    Ok(())
}

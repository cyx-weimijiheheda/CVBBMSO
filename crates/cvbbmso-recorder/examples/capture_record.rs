//! Record ten seconds of the real display without an exam or network guard.

use std::{path::PathBuf, time::Duration};

use cvbbmso_protocol::RecordingPolicy;
use cvbbmso_recorder::{CaptureSource, Recorder, RecorderEvent};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        std::env::var_os("CVBBMSO_CAPTURE_DIR")
            .ok_or("Set CVBBMSO_CAPTURE_DIR to a new directory for this local recording")?,
    );
    if root.exists() {
        return Err("Choose a new output directory to avoid resuming an earlier recording".into());
    }
    let source = tokio::task::spawn_blocking(|| CaptureSource::detect(None)).await??;
    println!("Selected source: {source:?}");
    let exam = uuid::Uuid::from_u128(1);
    let candidate = root.join(exam.to_string()).join("1");
    let (mut recorder, mut events) = Recorder::open(
        exam,
        1,
        candidate.clone(),
        RecordingPolicy::new(3, 10)?,
        Some(source),
    )
    .await?;
    let progress = tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                RecorderEvent::SegmentFinalized(meta) => println!("Sealed segment {}", meta.index),
                RecorderEvent::Fault(error) => return Err(error),
                _ => {}
            }
        }
        Ok(())
    });
    recorder.start().await?;
    println!("Recording the display for ten seconds...");
    tokio::time::sleep(Duration::from_secs(10)).await;
    let summary = recorder.finish().await?;
    drop(recorder);
    progress.await??;
    println!(
        "Merged {} segments: {}",
        summary.segment_count,
        candidate.join("recording/final.mp4").display()
    );
    Ok(())
}

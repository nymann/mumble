use anyhow::Result;
use tracing::{info, warn};

use crate::ports::{
    ActiveContextProvider, AudioSource, HotkeyEvent, HotkeySource, PostProcessor,
    RecordingIndicator, TextInserter, Transcriber,
};

pub struct Orchestrator {
    pub hotkey: Box<dyn HotkeySource>,
    pub audio: Box<dyn AudioSource>,
    pub transcriber: Box<dyn Transcriber>,
    pub post: Box<dyn PostProcessor>,
    pub context: Box<dyn ActiveContextProvider>,
    pub inserter: Box<dyn TextInserter>,
    pub indicator: Box<dyn RecordingIndicator>,
}

impl Orchestrator {
    pub fn run(mut self) -> Result<()> {
        let events = self.hotkey.events();
        info!("mumble: waiting for hotkey");

        loop {
            match events.recv()? {
                HotkeyEvent::Pressed => {
                    let recording = match self.audio.start() {
                        Ok(r) => r,
                        Err(err) => {
                            warn!(?err, "failed to start recording");
                            continue;
                        }
                    };
                    self.indicator.start();
                    info!("recording");

                    // Block until released. Ignore any further Pressed events
                    // (key auto-repeat) while recording.
                    loop {
                        match events.recv()? {
                            HotkeyEvent::Released => break,
                            HotkeyEvent::Pressed => {}
                        }
                    }

                    let frame = match recording.stop() {
                        Ok(f) => f,
                        Err(err) => {
                            self.indicator.stop();
                            warn!(?err, "failed to stop recording");
                            continue;
                        }
                    };
                    self.indicator.stop();
                    info!(
                        samples = frame.samples.len(),
                        sample_rate = frame.sample_rate,
                        "captured"
                    );

                    let ctx = self.context.current().unwrap_or_default();
                    info!(?ctx.bundle_id, ?ctx.app_name, "active context");

                    let transcript = match self.transcriber.transcribe(&frame) {
                        Ok(t) => t,
                        Err(err) => {
                            warn!(?err, "transcription failed");
                            continue;
                        }
                    };

                    let text = match self.post.process(transcript, &ctx) {
                        Ok(t) => t,
                        Err(err) => {
                            warn!(?err, "post-processing failed");
                            continue;
                        }
                    };

                    if text.trim().is_empty() {
                        info!("empty transcript, nothing to insert");
                        continue;
                    }

                    info!(text = %text, "inserting");
                    if let Err(err) = self.inserter.insert(&text) {
                        warn!(?err, "insertion failed");
                    }
                }
                HotkeyEvent::Released => {
                    // Stray release (e.g., we were already idle). Ignore.
                }
            }
        }
    }
}

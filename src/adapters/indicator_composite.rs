use crate::ports::RecordingIndicator;

/// Fans `start`/`stop` out to each wrapped indicator in order.
pub struct CompositeIndicator(Vec<Box<dyn RecordingIndicator>>);

impl CompositeIndicator {
    pub fn new(parts: Vec<Box<dyn RecordingIndicator>>) -> Self {
        Self(parts)
    }
}

impl RecordingIndicator for CompositeIndicator {
    fn start(&self) {
        for p in &self.0 {
            p.start();
        }
    }
    fn stop(&self) {
        for p in &self.0 {
            p.stop();
        }
    }
}

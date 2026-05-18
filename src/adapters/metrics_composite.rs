use crate::ports::{Metrics, MetricsSink};

/// Fans `record` out to each wrapped sink. Mirrors `CompositeIndicator`.
pub struct CompositeMetricsSink(Vec<Box<dyn MetricsSink>>);

impl CompositeMetricsSink {
    pub fn new(parts: Vec<Box<dyn MetricsSink>>) -> Self {
        Self(parts)
    }
}

impl MetricsSink for CompositeMetricsSink {
    fn record(&self, m: &Metrics) {
        for p in &self.0 {
            p.record(m);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::UNIX_EPOCH;

    use super::*;

    struct CountingSink {
        count: AtomicUsize,
        last_words: Mutex<usize>,
    }
    impl CountingSink {
        fn new() -> Self {
            Self {
                count: AtomicUsize::new(0),
                last_words: Mutex::new(0),
            }
        }
    }
    impl MetricsSink for CountingSink {
        fn record(&self, m: &Metrics) {
            self.count.fetch_add(1, Ordering::Relaxed);
            *self.last_words.lock().unwrap() = m.total_words;
        }
    }

    fn sample() -> Metrics {
        Metrics {
            timestamp: UNIX_EPOCH,
            audio_duration_sec: 1.0,
            speech_duration_sec: 0.5,
            pause_ratio: 0.5,
            segment_count: 1,
            total_words: 7,
            wpm: None,
            filler_count: 0,
            filler_density: None,
            restart_count: 0,
            app_bundle_id: None,
            app_name: None,
        }
    }

    #[test]
    fn fans_out_to_all_children() {
        // The composite owns the sinks, but we want to read state out of
        // them — keep parallel handles via raw pointers cast back through
        // Box. Simpler: ship counts through atomics, read via separate
        // `Arc`s isn't possible with `Box<dyn _>`, so build the composite
        // from leaked counters and inspect after.
        use std::sync::Arc;
        struct Forward(Arc<CountingSink>);
        impl MetricsSink for Forward {
            fn record(&self, m: &Metrics) {
                self.0.record(m);
            }
        }
        let a = Arc::new(CountingSink::new());
        let b = Arc::new(CountingSink::new());
        let composite = CompositeMetricsSink::new(vec![
            Box::new(Forward(a.clone())),
            Box::new(Forward(b.clone())),
        ]);
        composite.record(&sample());
        composite.record(&sample());
        assert_eq!(a.count.load(Ordering::Relaxed), 2);
        assert_eq!(b.count.load(Ordering::Relaxed), 2);
        assert_eq!(*a.last_words.lock().unwrap(), 7);
        assert_eq!(*b.last_words.lock().unwrap(), 7);
    }
}

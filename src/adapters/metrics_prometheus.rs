use std::thread;

use anyhow::{Context, Result};
use prometheus::{CounterVec, Encoder, HistogramOpts, HistogramVec, Opts, Registry, TextEncoder};
use tiny_http::{Header, Method, Response, Server};
use tracing::{info, warn};

use crate::ports::{Metrics, MetricsSink};

/// Default bind address; overridable via `MUMBLE_METRICS_ADDR`.
const DEFAULT_ADDR: &str = "127.0.0.1:9091";

/// `mode` label value for the existing metrics path. Only the polish path
/// computes metrics today; assist deliberately doesn't.
const MODE_POLISH: &str = "polish";

/// Prometheus adapter for `MetricsSink`. Holds a `Registry` plus all the
/// counter/histogram vectors. `prometheus`'s metric handles are `Send +
/// Sync` and use interior mutability, so the sink itself needs no extra
/// locking.
pub struct PrometheusMetricsSink {
    registry: Registry,

    recordings_total: CounterVec,
    words_total: CounterVec,
    fillers_total: CounterVec,
    restarts_total: CounterVec,
    speech_seconds_total: CounterVec,

    wpm: HistogramVec,
    pause_ratio: HistogramVec,
    filler_density: HistogramVec,
    audio_duration_seconds: HistogramVec,
}

impl PrometheusMetricsSink {
    /// Build the sink and spawn the `/metrics` server. The server failure
    /// is non-fatal: counters/histograms still update, the user just
    /// can't scrape them. Returns the sink either way.
    pub fn new() -> Result<Self> {
        let sink = Self::build()?;
        let addr = std::env::var("MUMBLE_METRICS_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.into());
        match Server::http(&addr) {
            Ok(server) => {
                info!(%addr, "prometheus /metrics endpoint listening");
                let registry = sink.registry.clone();
                thread::Builder::new()
                    .name("mumble-prometheus".into())
                    .spawn(move || serve(server, registry))
                    .context("spawn prometheus server thread")?;
            }
            Err(err) => {
                warn!(%addr, ?err, "prometheus server disabled (bind failed)");
            }
        }
        Ok(sink)
    }

    /// Build just the registry + metric handles. Split from `new()` so
    /// tests can exercise `record()` without binding a TCP port.
    fn build() -> Result<Self> {
        let registry = Registry::new();
        let labels = &["app", "mode"];

        let recordings_total = CounterVec::new(
            Opts::new("mumble_recordings_total", "Total recordings processed."),
            labels,
        )?;
        let words_total = CounterVec::new(
            Opts::new("mumble_words_total", "Total words spoken."),
            labels,
        )?;
        let fillers_total = CounterVec::new(
            Opts::new("mumble_fillers_total", "Total filler words detected."),
            labels,
        )?;
        let restarts_total = CounterVec::new(
            Opts::new("mumble_restarts_total", "Total consecutive-restart pairs detected."),
            labels,
        )?;
        let speech_seconds_total = CounterVec::new(
            Opts::new("mumble_speech_seconds_total", "Total spoken seconds."),
            labels,
        )?;

        let wpm = HistogramVec::new(
            HistogramOpts::new("mumble_wpm", "Words per minute per recording.")
                .buckets(vec![60.0, 90.0, 120.0, 150.0, 180.0, 210.0, 240.0, 300.0]),
            labels,
        )?;
        let pause_ratio = HistogramVec::new(
            HistogramOpts::new("mumble_pause_ratio", "Pause ratio per recording (0..1).")
                .buckets(vec![0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0]),
            labels,
        )?;
        let filler_density = HistogramVec::new(
            HistogramOpts::new("mumble_filler_density", "Fillers per word.")
                .buckets(vec![0.0, 0.01, 0.02, 0.05, 0.1, 0.15, 0.2, 0.3]),
            labels,
        )?;
        let audio_duration_seconds = HistogramVec::new(
            HistogramOpts::new("mumble_audio_duration_seconds", "Captured audio length.")
                .buckets(vec![1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 60.0, 120.0, 300.0]),
            labels,
        )?;

        registry.register(Box::new(recordings_total.clone()))?;
        registry.register(Box::new(words_total.clone()))?;
        registry.register(Box::new(fillers_total.clone()))?;
        registry.register(Box::new(restarts_total.clone()))?;
        registry.register(Box::new(speech_seconds_total.clone()))?;
        registry.register(Box::new(wpm.clone()))?;
        registry.register(Box::new(pause_ratio.clone()))?;
        registry.register(Box::new(filler_density.clone()))?;
        registry.register(Box::new(audio_duration_seconds.clone()))?;

        // CounterVec / HistogramVec only emit time series for label
        // combinations that have been touched at least once. Without a
        // sentinel set, `/metrics` returns an empty body until the first
        // recording — which makes the Prometheus target look broken on a
        // fresh install. Instantiate every family with a placeholder so
        // HELP/TYPE lines (and zero-valued series) appear from boot.
        let sentinel = &["bootstrap", "polish"][..];
        recordings_total.with_label_values(sentinel);
        words_total.with_label_values(sentinel);
        fillers_total.with_label_values(sentinel);
        restarts_total.with_label_values(sentinel);
        speech_seconds_total.with_label_values(sentinel);
        wpm.with_label_values(sentinel);
        pause_ratio.with_label_values(sentinel);
        filler_density.with_label_values(sentinel);
        audio_duration_seconds.with_label_values(sentinel);

        Ok(Self {
            registry,
            recordings_total,
            words_total,
            fillers_total,
            restarts_total,
            speech_seconds_total,
            wpm,
            pause_ratio,
            filler_density,
            audio_duration_seconds,
        })
    }

    #[cfg(test)]
    fn new_without_server() -> Result<Self> {
        Self::build()
    }

    #[cfg(test)]
    pub fn registry(&self) -> &Registry {
        &self.registry
    }
}

impl MetricsSink for PrometheusMetricsSink {
    fn record(&self, m: &Metrics) {
        let app = m.app_bundle_id.as_deref().unwrap_or("unknown");
        let labels = &[app, MODE_POLISH];

        self.recordings_total.with_label_values(labels).inc();
        self.words_total
            .with_label_values(labels)
            .inc_by(m.total_words as f64);
        self.fillers_total
            .with_label_values(labels)
            .inc_by(m.filler_count as f64);
        self.restarts_total
            .with_label_values(labels)
            .inc_by(m.restart_count as f64);
        self.speech_seconds_total
            .with_label_values(labels)
            .inc_by(m.speech_duration_sec as f64);

        if let Some(v) = m.wpm {
            self.wpm.with_label_values(labels).observe(v as f64);
        }
        self.pause_ratio
            .with_label_values(labels)
            .observe(m.pause_ratio as f64);
        if let Some(v) = m.filler_density {
            self.filler_density
                .with_label_values(labels)
                .observe(v as f64);
        }
        self.audio_duration_seconds
            .with_label_values(labels)
            .observe(m.audio_duration_sec as f64);
    }
}

/// Serve `/metrics` forever. Anything else returns 404.
fn serve(server: Server, registry: Registry) {
    for request in server.incoming_requests() {
        if request.method() != &Method::Get || request.url() != "/metrics" {
            let _ = request.respond(Response::empty(404));
            continue;
        }
        let families = registry.gather();
        let mut buf = Vec::new();
        if let Err(err) = TextEncoder::new().encode(&families, &mut buf) {
            warn!(?err, "prometheus encode failed");
            let _ = request.respond(Response::empty(500));
            continue;
        }
        // text/plain; version=0.0.4 is the Prometheus exposition content type.
        let header = Header::from_bytes(
            &b"Content-Type"[..],
            &b"text/plain; version=0.0.4"[..],
        )
        .expect("static header");
        let resp = Response::from_data(buf).with_header(header);
        let _ = request.respond(resp);
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;
    use prometheus::proto::MetricFamily;

    fn sample_metrics() -> Metrics {
        Metrics {
            timestamp: UNIX_EPOCH,
            audio_duration_sec: 10.0,
            speech_duration_sec: 6.0,
            pause_ratio: 0.4,
            segment_count: 3,
            total_words: 18,
            wpm: Some(180.0),
            filler_count: 2,
            filler_density: Some(0.1),
            restart_count: 1,
            app_bundle_id: Some("com.example.app".into()),
            app_name: Some("Example".into()),
        }
    }

    fn family<'a>(fs: &'a [MetricFamily], name: &str) -> &'a MetricFamily {
        fs.iter()
            .find(|f| f.get_name() == name)
            .unwrap_or_else(|| panic!("missing family {name}"))
    }

    /// Find the first metric whose `app` label matches `app`. Needed
    /// because each family ships with a zero-valued bootstrap series
    /// (`app="bootstrap"`) so `/metrics` is non-empty from boot — the
    /// test series sits alongside it.
    fn metric_for_app<'a>(
        family: &'a MetricFamily,
        app: &str,
    ) -> &'a prometheus::proto::Metric {
        family
            .get_metric()
            .iter()
            .find(|m| {
                m.get_label()
                    .iter()
                    .any(|l| l.get_name() == "app" && l.get_value() == app)
            })
            .unwrap_or_else(|| panic!("no metric for app={app} in {}", family.get_name()))
    }

    #[test]
    fn record_increments_counters_and_observes_histograms() {
        let sink = PrometheusMetricsSink::new_without_server().expect("build");
        sink.record(&sample_metrics());
        let fs = sink.registry().gather();
        let app = "com.example.app";

        let metric = metric_for_app(family(&fs, "mumble_recordings_total"), app);
        let labels: Vec<_> = metric
            .get_label()
            .iter()
            .map(|l| (l.get_name(), l.get_value()))
            .collect();
        assert!(labels.contains(&("app", app)));
        assert!(labels.contains(&("mode", "polish")));
        assert_eq!(metric.get_counter().get_value(), 1.0);

        let m = metric_for_app(family(&fs, "mumble_words_total"), app);
        assert_eq!(m.get_counter().get_value(), 18.0);

        let m = metric_for_app(family(&fs, "mumble_fillers_total"), app);
        assert_eq!(m.get_counter().get_value(), 2.0);

        let m = metric_for_app(family(&fs, "mumble_restarts_total"), app);
        assert_eq!(m.get_counter().get_value(), 1.0);

        let m = metric_for_app(family(&fs, "mumble_speech_seconds_total"), app);
        assert_eq!(m.get_counter().get_value(), 6.0);

        let m = metric_for_app(family(&fs, "mumble_wpm"), app);
        assert_eq!(m.get_histogram().get_sample_count(), 1);

        let m = metric_for_app(family(&fs, "mumble_pause_ratio"), app);
        assert_eq!(m.get_histogram().get_sample_count(), 1);

        let m = metric_for_app(family(&fs, "mumble_filler_density"), app);
        assert_eq!(m.get_histogram().get_sample_count(), 1);

        let m = metric_for_app(family(&fs, "mumble_audio_duration_seconds"), app);
        assert_eq!(m.get_histogram().get_sample_count(), 1);
    }

    #[test]
    fn record_with_none_wpm_skips_observation() {
        let sink = PrometheusMetricsSink::new_without_server().expect("build");
        let mut m = sample_metrics();
        m.wpm = None;
        m.filler_density = None;
        sink.record(&m);
        let fs = sink.registry().gather();
        let app = "com.example.app";

        // Counter for this app fired.
        let recordings = metric_for_app(family(&fs, "mumble_recordings_total"), app);
        assert_eq!(recordings.get_counter().get_value(), 1.0);

        // wpm/filler_density: no observation for this app — only the
        // zero-valued bootstrap series exists in those families.
        let no_app_series = |name: &str| {
            !family(&fs, name).get_metric().iter().any(|m| {
                m.get_label()
                    .iter()
                    .any(|l| l.get_name() == "app" && l.get_value() == app)
            })
        };
        assert!(no_app_series("mumble_wpm"), "wpm shouldn't observe when None");
        assert!(
            no_app_series("mumble_filler_density"),
            "filler_density shouldn't observe when None"
        );

        // Pause-ratio and audio-duration are unconditional and should still fire.
        let pause = metric_for_app(family(&fs, "mumble_pause_ratio"), app);
        assert_eq!(pause.get_histogram().get_sample_count(), 1);
    }

    #[test]
    fn unlabeled_app_collapses_to_unknown() {
        let sink = PrometheusMetricsSink::new_without_server().expect("build");
        let mut m = sample_metrics();
        m.app_bundle_id = None;
        sink.record(&m);
        let fs = sink.registry().gather();
        let metric = metric_for_app(family(&fs, "mumble_recordings_total"), "unknown");
        let app_label = metric
            .get_label()
            .iter()
            .find(|l| l.get_name() == "app")
            .map(|l| l.get_value().to_string())
            .unwrap_or_default();
        assert_eq!(app_label, "unknown");
        assert_eq!(metric.get_counter().get_value(), 1.0);
    }

    #[test]
    fn text_encoder_emits_expected_families() {
        let sink = PrometheusMetricsSink::new_without_server().expect("build");
        sink.record(&sample_metrics());
        let fs = sink.registry().gather();
        let mut buf = Vec::new();
        TextEncoder::new().encode(&fs, &mut buf).expect("encode");
        let text = String::from_utf8(buf).expect("utf8");
        for name in [
            "mumble_recordings_total",
            "mumble_words_total",
            "mumble_fillers_total",
            "mumble_restarts_total",
            "mumble_speech_seconds_total",
            "mumble_wpm_bucket",
            "mumble_pause_ratio_bucket",
            "mumble_filler_density_bucket",
            "mumble_audio_duration_seconds_bucket",
        ] {
            assert!(text.contains(name), "missing {name} in:\n{text}");
        }
        assert!(text.contains("app=\"com.example.app\""));
        assert!(text.contains("mode=\"polish\""));
    }
}

use std::path::PathBuf;

use anyhow::{Context, Result};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use tracing::debug;
use transcribe_rs::onnx::{
    Quantization,
    parakeet::{ParakeetModel, ParakeetParams, TimestampGranularity},
};

use crate::ports::{AudioFrame, Segment, Transcript, Transcriber};

const PARAKEET_SAMPLE_RATE: u32 = 16_000;

pub struct ParakeetTranscriber {
    engine: ParakeetModel,
}

impl ParakeetTranscriber {
    /// `model_dir` is the directory containing the Parakeet ONNX bundle
    /// (encoder + decoder/joint + preprocessor + vocab), as distributed
    /// by transcribe-rs.
    pub fn load(model_dir: PathBuf) -> Result<Self> {
        let engine = ParakeetModel::load(&model_dir, &Quantization::Int8)
            .with_context(|| format!("loading Parakeet model from {}", model_dir.display()))?;
        Ok(Self { engine })
    }
}

impl Transcriber for ParakeetTranscriber {
    fn transcribe(&mut self, audio: &AudioFrame) -> Result<Transcript> {
        let audio_16k = resample_to_16k(&audio.samples, audio.sample_rate)?;
        debug!(
            input_len = audio.samples.len(),
            output_len = audio_16k.len(),
            "resampled to 16k"
        );

        let params = ParakeetParams {
            timestamp_granularity: Some(TimestampGranularity::Segment),
            ..Default::default()
        };
        let result = self
            .engine
            .transcribe_with(&audio_16k, &params)
            .context("Parakeet inference failed")?;

        let segments = result
            .segments
            .unwrap_or_default()
            .into_iter()
            .map(|s| Segment {
                text: s.text,
                start_sec: s.start,
                end_sec: s.end,
            })
            .collect();

        Ok(Transcript {
            text: result.text,
            segments,
        })
    }
}

fn resample_to_16k(samples: &[f32], from_rate: u32) -> Result<Vec<f32>> {
    if from_rate == PARAKEET_SAMPLE_RATE {
        return Ok(samples.to_vec());
    }
    let ratio = PARAKEET_SAMPLE_RATE as f64 / from_rate as f64;
    let params = SincInterpolationParameters {
        sinc_len: 128,
        f_cutoff: 0.95,
        interpolation: SincInterpolationType::Linear,
        oversampling_factor: 128,
        window: WindowFunction::BlackmanHarris2,
    };
    let chunk_size = 1024;
    let mut resampler =
        SincFixedIn::<f32>::new(ratio, 2.0, params, chunk_size, 1).context("build resampler")?;

    let mut out: Vec<f32> = Vec::with_capacity((samples.len() as f64 * ratio) as usize + 1024);
    let mut pos = 0;
    while pos + chunk_size <= samples.len() {
        let input = vec![samples[pos..pos + chunk_size].to_vec()];
        let resampled = resampler.process(&input, None).context("resample chunk")?;
        out.extend_from_slice(&resampled[0]);
        pos += chunk_size;
    }
    if pos < samples.len() {
        let mut tail = samples[pos..].to_vec();
        tail.resize(chunk_size, 0.0);
        let input = vec![tail];
        let resampled = resampler.process(&input, None).context("resample tail")?;
        let keep = ((samples.len() - pos) as f64 * ratio).ceil() as usize;
        out.extend(resampled[0].iter().take(keep).copied());
    }
    Ok(out)
}

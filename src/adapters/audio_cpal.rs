use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use cpal::{
    SampleFormat, Stream,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use tracing::debug;

use crate::ports::{AudioFrame, AudioSource, Recording};

/// Captures from the default input device at its native sample rate
/// and channel count. Downmixing to mono and resampling to whatever
/// the transcriber wants is the transcriber's problem (see
/// `transcribe_parakeet::ParakeetTranscriber`).
pub struct CpalDefaultMic;

impl CpalDefaultMic {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }
}

impl AudioSource for CpalDefaultMic {
    fn start(&self) -> Result<Box<dyn Recording>> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow!("no default input device"))?;
        let config = device
            .default_input_config()
            .context("query default input config")?;
        let sample_rate = config.sample_rate().0;
        let channels = config.channels() as usize;
        debug!(?sample_rate, ?channels, fmt = ?config.sample_format(), "input config");

        let buf: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
        let err_fn = |err| tracing::warn!(?err, "cpal stream error");

        let stream = match config.sample_format() {
            SampleFormat::F32 => {
                let buf = buf.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[f32], _| append_mono(&buf, data, channels),
                    err_fn,
                    None,
                )?
            }
            SampleFormat::I16 => {
                let buf = buf.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[i16], _| {
                        let mono = i16_to_mono_f32(data, channels);
                        buf.lock().unwrap().extend_from_slice(&mono);
                    },
                    err_fn,
                    None,
                )?
            }
            SampleFormat::U16 => {
                let buf = buf.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[u16], _| {
                        let mono = u16_to_mono_f32(data, channels);
                        buf.lock().unwrap().extend_from_slice(&mono);
                    },
                    err_fn,
                    None,
                )?
            }
            other => return Err(anyhow!("unsupported sample format: {:?}", other)),
        };

        stream.play().context("start cpal stream")?;

        Ok(Box::new(CpalRecording {
            stream,
            buf,
            sample_rate,
        }))
    }
}

struct CpalRecording {
    stream: Stream,
    buf: Arc<Mutex<Vec<f32>>>,
    sample_rate: u32,
}

impl Recording for CpalRecording {
    fn stop(self: Box<Self>) -> Result<AudioFrame> {
        let CpalRecording {
            stream,
            buf,
            sample_rate,
        } = *self;
        stream.pause().ok();
        drop(stream);
        let samples = std::mem::take(&mut *buf.lock().unwrap());
        Ok(AudioFrame {
            samples,
            sample_rate,
        })
    }
}

fn append_mono(buf: &Arc<Mutex<Vec<f32>>>, data: &[f32], channels: usize) {
    if channels <= 1 {
        buf.lock().unwrap().extend_from_slice(data);
        return;
    }
    let mut out = Vec::with_capacity(data.len() / channels);
    for frame in data.chunks_exact(channels) {
        let avg = frame.iter().sum::<f32>() / channels as f32;
        out.push(avg);
    }
    buf.lock().unwrap().extend_from_slice(&out);
}

fn i16_to_mono_f32(data: &[i16], channels: usize) -> Vec<f32> {
    let scale = 1.0 / i16::MAX as f32;
    if channels <= 1 {
        return data.iter().map(|&s| s as f32 * scale).collect();
    }
    data.chunks_exact(channels)
        .map(|frame| {
            let sum: i32 = frame.iter().map(|&s| s as i32).sum();
            (sum as f32 / channels as f32) * scale
        })
        .collect()
}

fn u16_to_mono_f32(data: &[u16], channels: usize) -> Vec<f32> {
    let scale = 1.0 / u16::MAX as f32;
    let to_f = |s: u16| (s as f32 * scale) * 2.0 - 1.0;
    if channels <= 1 {
        return data.iter().map(|&s| to_f(s)).collect();
    }
    data.chunks_exact(channels)
        .map(|frame| {
            let sum: f32 = frame.iter().map(|&s| to_f(s)).sum();
            sum / channels as f32
        })
        .collect()
}

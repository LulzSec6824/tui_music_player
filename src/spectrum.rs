use std::{fs::File, path::Path, time::Duration};

use anyhow::{Context, Result};
use rodio::{Decoder, Source};
use rustfft::{FftPlanner, num_complex::Complex};

const WINDOW_SIZE: usize = 2048;
const HOP_SIZE: usize = 1024;
const DEFAULT_FRAME_MILLIS: u64 = 33;

#[derive(Clone, Debug)]
pub struct TrackSpectrum {
    frames: Vec<Vec<u64>>,
    frame_duration: Duration,
    bins: usize,
}

impl TrackSpectrum {
    pub fn empty(bins: usize) -> Self {
        let bins = bins.max(1);
        Self {
            frames: vec![vec![0; bins]],
            frame_duration: Duration::from_millis(DEFAULT_FRAME_MILLIS),
            bins,
        }
    }

    pub fn bars_at(&self, position: Duration) -> Vec<u64> {
        if self.frames.is_empty() {
            return vec![0; self.bins];
        }

        let frame_step = self.frame_duration.as_secs_f64();
        if frame_step <= f64::EPSILON {
            return self.frames[0].clone();
        }

        let index = (position.as_secs_f64() / frame_step) as usize;
        let clamped_index = index.min(self.frames.len().saturating_sub(1));
        self.frames[clamped_index].clone()
    }
}

pub fn precompute_track_spectrum(path: &Path, bins: usize) -> Result<TrackSpectrum> {
    let bins = bins.max(1);
    let file = File::open(path)
        .with_context(|| format!("unable to open audio file for analysis: {}", path.display()))?;
    let decoder = Decoder::try_from(file).with_context(|| {
        format!(
            "unable to decode audio file for analysis: {}",
            path.display()
        )
    })?;

    let sample_rate = decoder.sample_rate().get();
    let channels = usize::from(decoder.channels().get()).max(1);
    let samples: Vec<f32> = decoder.collect();

    if samples.is_empty() {
        return Ok(TrackSpectrum::empty(bins));
    }

    let mono = downmix_to_mono(&samples, channels);
    let window = hann_window(WINDOW_SIZE);

    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(WINDOW_SIZE);

    let mut input: Vec<Complex<f32>> = vec![Complex::new(0.0, 0.0); WINDOW_SIZE];
    let mut raw_frames: Vec<Vec<f32>> = Vec::new();

    let mut start = 0usize;
    while start < mono.len() {
        for i in 0..WINDOW_SIZE {
            let sample = mono.get(start + i).copied().unwrap_or(0.0);
            input[i] = Complex::new(sample * window[i], 0.0);
        }

        fft.process(&mut input);

        let half = WINDOW_SIZE / 2;
        let magnitudes: Vec<f32> = input[..half].iter().map(|point| point.norm()).collect();
        raw_frames.push(collapse_bins(&magnitudes, bins));

        start = start.saturating_add(HOP_SIZE);
    }

    if raw_frames.is_empty() {
        return Ok(TrackSpectrum::empty(bins));
    }

    let peak = raw_frames
        .iter()
        .flat_map(|frame| frame.iter())
        .copied()
        .fold(0.0f32, f32::max);

    let frames = if peak > f32::EPSILON {
        raw_frames
            .into_iter()
            .map(|frame| {
                frame
                    .into_iter()
                    .map(|value| ((value / peak).sqrt() * 100.0).clamp(0.0, 100.0).round() as u64)
                    .collect()
            })
            .collect()
    } else {
        vec![vec![0; bins]]
    };

    let frame_duration = Duration::from_secs_f64(HOP_SIZE as f64 / sample_rate as f64);

    Ok(TrackSpectrum {
        frames,
        frame_duration,
        bins,
    })
}

fn downmix_to_mono(samples: &[f32], channels: usize) -> Vec<f32> {
    let mut mono = Vec::with_capacity(samples.len() / channels.max(1));

    for frame in samples.chunks(channels.max(1)) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum / frame.len().max(1) as f32);
    }

    mono
}

fn hann_window(size: usize) -> Vec<f32> {
    if size <= 1 {
        return vec![1.0; size];
    }

    let denominator = (size - 1) as f32;
    (0..size)
        .map(|i| {
            let phase = 2.0 * std::f32::consts::PI * i as f32 / denominator;
            0.5 - 0.5 * phase.cos()
        })
        .collect()
}

fn collapse_bins(magnitudes: &[f32], bins: usize) -> Vec<f32> {
    if magnitudes.is_empty() {
        return vec![0.0; bins.max(1)];
    }

    let bins = bins.max(1);
    let max_index = magnitudes.len().saturating_sub(1) as f32;
    let mut output = vec![0.0; bins];

    for (bin, value) in output.iter_mut().enumerate() {
        let low_ratio = bin as f32 / bins as f32;
        let high_ratio = (bin + 1) as f32 / bins as f32;

        let low = (low_ratio.powf(2.0) * max_index).floor() as usize;
        let mut high = (high_ratio.powf(2.0) * max_index).ceil() as usize;

        high = high.max(low + 1).min(magnitudes.len());

        let range = &magnitudes[low..high];
        let sum: f32 = range.iter().copied().sum();
        *value = sum / range.len().max(1) as f32;
    }

    output
}

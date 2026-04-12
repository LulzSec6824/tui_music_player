use std::{
    fs::File,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Result, anyhow};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rodio::{Decoder, Source};
use walkdir::WalkDir;

use crate::{
    audio::{AudioEngine, AudioTrack},
    spectrum::{TrackSpectrum, precompute_track_spectrum},
};

const SUPPORTED_EXTENSIONS: [&str; 8] = ["mp3", "flac", "wav", "ogg", "m4a", "aac", "opus", "aiff"];
const INITIAL_VOLUME: f32 = 0.5;
const SEEK_STEP_SECONDS: i64 = 5;
const VOLUME_STEP: f32 = 0.05;
const DEFAULT_BIN_COUNT: usize = 56;
const SMOOTH_ATTACK: f32 = 0.58;
const SMOOTH_DECAY: f32 = 0.26;
const PEAK_FALLOFF: u64 = 2;

#[derive(Clone, Debug)]
pub struct Track {
    pub path: PathBuf,
    pub title: String,
    pub duration: Option<Duration>,
}

pub struct App {
    pub tracks: Vec<Track>,
    pub current_index: usize,
    pub is_paused: bool,
    pub volume: f32,
    pub current_position: Duration,
    pub current_duration: Option<Duration>,
    pub latest_bars: Vec<u64>,
    pub visual_bars: Vec<u64>,
    pub peak_hold_bars: Vec<u64>,
    pub message: String,
    pub should_quit: bool,
    pub tick_rate: Duration,
    spectrum_cache: Vec<TrackSpectrum>,
    audio: Option<AudioEngine>,
}

impl App {
    pub fn new(directory: &Path, tick_rate: Duration) -> Result<Self> {
        let tracks = scan_tracks(directory)?;
        if tracks.is_empty() {
            let zero_bars = vec![0; DEFAULT_BIN_COUNT];
            return Ok(Self {
                tracks,
                current_index: 0,
                is_paused: true,
                volume: INITIAL_VOLUME,
                current_position: Duration::ZERO,
                current_duration: None,
                latest_bars: zero_bars.clone(),
                visual_bars: zero_bars.clone(),
                peak_hold_bars: zero_bars,
                message: format!("No supported audio files found in {}", directory.display()),
                should_quit: false,
                tick_rate,
                spectrum_cache: Vec::new(),
                audio: None,
            });
        }

        let mut spectrum_cache = Vec::with_capacity(tracks.len());
        let mut analysis_failures = 0usize;
        for track in &tracks {
            match precompute_track_spectrum(&track.path, DEFAULT_BIN_COUNT) {
                Ok(spectrum) => spectrum_cache.push(spectrum),
                Err(_) => {
                    spectrum_cache.push(TrackSpectrum::empty(DEFAULT_BIN_COUNT));
                    analysis_failures += 1;
                }
            }
        }

        let audio_tracks = tracks
            .iter()
            .map(|track| AudioTrack {
                path: track.path.clone(),
                duration: track.duration,
            })
            .collect();

        let mut audio = AudioEngine::new(audio_tracks, INITIAL_VOLUME)?;

        let mut current_index = 0usize;
        let mut started = false;
        for index in 0..tracks.len() {
            if audio.play_index(index).is_ok() {
                current_index = index;
                started = true;
                break;
            }
        }

        if !started {
            let zero_bars = vec![0; DEFAULT_BIN_COUNT];
            return Ok(Self {
                tracks,
                current_index: 0,
                is_paused: true,
                volume: INITIAL_VOLUME,
                current_position: Duration::ZERO,
                current_duration: None,
                latest_bars: zero_bars.clone(),
                visual_bars: zero_bars.clone(),
                peak_hold_bars: zero_bars,
                message: "No playable tracks found in the directory".to_string(),
                should_quit: false,
                tick_rate,
                spectrum_cache,
                audio: None,
            });
        }

        let latest_bars = spectrum_cache
            .get(current_index)
            .map(|spectrum| spectrum.bars_at(Duration::ZERO))
            .unwrap_or_else(|| vec![0; DEFAULT_BIN_COUNT]);
        let visual_bars = latest_bars.clone();
        let peak_hold_bars = latest_bars.clone();

        let mut message = format!("Loaded {} tracks", tracks.len());
        if analysis_failures > 0 {
            message.push_str(&format!(
                ", {} spectrum cache fallback(s)",
                analysis_failures
            ));
        }

        Ok(Self {
            tracks,
            current_index,
            is_paused: false,
            volume: audio.volume(),
            current_position: Duration::ZERO,
            current_duration: audio.duration(),
            latest_bars,
            visual_bars,
            peak_hold_bars,
            message,
            should_quit: false,
            tick_rate,
            spectrum_cache,
            audio: Some(audio),
        })
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            self.should_quit = true;
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.should_quit = true;
            }
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Char('n') | KeyCode::Char('N') => self.next_track(false),
            KeyCode::Char('p') | KeyCode::Char('P') => self.previous_track(),
            KeyCode::Left => self.seek(-SEEK_STEP_SECONDS),
            KeyCode::Right => self.seek(SEEK_STEP_SECONDS),
            KeyCode::Up => self.adjust_volume(VOLUME_STEP),
            KeyCode::Down => self.adjust_volume(-VOLUME_STEP),
            _ => {}
        }
    }

    pub fn tick(&mut self) {
        let should_auto_advance = self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.has_tracks() && audio.is_finished());

        if should_auto_advance {
            self.next_track(true);
        }

        if let Some(audio) = self.audio.as_ref() {
            self.current_index = audio.current_index();
            self.current_position = audio.current_position();
            self.current_duration = audio.duration().or_else(|| {
                self.tracks
                    .get(self.current_index)
                    .and_then(|track| track.duration)
            });
            self.is_paused = audio.is_paused();
            self.volume = audio.volume();

            self.refresh_spectrum();
            self.update_visual_dynamics();
        }
    }

    pub fn current_track(&self) -> Option<&Track> {
        self.tracks.get(self.current_index)
    }

    pub fn progress_ratio(&self) -> f64 {
        let Some(duration) = self.current_duration else {
            return 0.0;
        };

        if duration.is_zero() {
            return 0.0;
        }

        (self.current_position.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0)
    }

    pub fn seek_step_seconds(&self) -> i64 {
        SEEK_STEP_SECONDS
    }

    pub fn volume_step_percent(&self) -> u64 {
        (VOLUME_STEP * 100.0).round() as u64
    }

    fn toggle_pause(&mut self) {
        let Some(audio) = self.audio.as_ref() else {
            self.message = "No audio engine active".to_string();
            return;
        };

        audio.toggle_pause();
        self.is_paused = audio.is_paused();

        if self.is_paused {
            self.message = "Paused".to_string();
        } else {
            self.message = "Playing".to_string();
        }
    }

    fn seek(&mut self, delta_seconds: i64) {
        let Some(audio) = self.audio.as_ref() else {
            self.message = "No audio engine active".to_string();
            return;
        };

        if let Err(error) = audio.seek_delta_seconds(delta_seconds) {
            self.message = format!("Seek failed: {error}");
        }
    }

    fn adjust_volume(&mut self, delta: f32) {
        let Some(audio) = self.audio.as_mut() else {
            self.message = "No audio engine active".to_string();
            return;
        };

        self.volume = audio.volume_delta(delta);
        self.message = format!("Volume {:.0}%", self.volume * 100.0);
    }

    fn next_track(&mut self, auto_advanced: bool) {
        let Some(audio) = self.audio.as_mut() else {
            self.message = "No audio engine active".to_string();
            return;
        };

        match audio.next() {
            Ok(index) => {
                self.current_index = index;
                self.current_position = Duration::ZERO;
                self.current_duration = audio.duration();
                self.is_paused = false;
                self.refresh_spectrum();
                self.reset_visual_state();

                let title = self
                    .current_track()
                    .map(|track| track.title.as_str())
                    .unwrap_or("Unknown");

                if auto_advanced {
                    self.message = format!("Auto-next: {title}");
                } else {
                    self.message = format!("Next: {title}");
                }
            }
            Err(error) => {
                self.message = format!("Next track failed: {error}");
            }
        }
    }

    fn previous_track(&mut self) {
        let Some(audio) = self.audio.as_mut() else {
            self.message = "No audio engine active".to_string();
            return;
        };

        match audio.previous() {
            Ok(index) => {
                self.current_index = index;
                self.current_position = Duration::ZERO;
                self.current_duration = audio.duration();
                self.is_paused = false;
                self.refresh_spectrum();
                self.reset_visual_state();

                let title = self
                    .current_track()
                    .map(|track| track.title.as_str())
                    .unwrap_or("Unknown");
                self.message = format!("Previous: {title}");
            }
            Err(error) => {
                self.message = format!("Previous track failed: {error}");
            }
        }
    }

    fn refresh_spectrum(&mut self) {
        self.latest_bars = self
            .spectrum_cache
            .get(self.current_index)
            .map(|spectrum| spectrum.bars_at(self.current_position))
            .unwrap_or_else(|| vec![0; DEFAULT_BIN_COUNT]);
    }

    fn reset_visual_state(&mut self) {
        self.visual_bars = self.latest_bars.clone();
        self.peak_hold_bars = self.latest_bars.clone();
    }

    fn update_visual_dynamics(&mut self) {
        if self.visual_bars.len() != self.latest_bars.len()
            || self.peak_hold_bars.len() != self.latest_bars.len()
        {
            self.reset_visual_state();
            return;
        }

        for index in 0..self.latest_bars.len() {
            let raw = self.latest_bars[index] as f32;
            let previous = self.visual_bars[index] as f32;
            let smoothing = if raw >= previous {
                SMOOTH_ATTACK
            } else {
                SMOOTH_DECAY
            };

            let smoothed = previous + (raw - previous) * smoothing;
            let smoothed_value = smoothed.round().clamp(0.0, 100.0) as u64;
            self.visual_bars[index] = smoothed_value;

            let current_peak = self.peak_hold_bars[index];
            self.peak_hold_bars[index] = if smoothed_value >= current_peak {
                smoothed_value
            } else {
                current_peak
                    .saturating_sub(PEAK_FALLOFF)
                    .max(smoothed_value)
            };
        }
    }
}

pub fn scan_tracks(directory: &Path) -> Result<Vec<Track>> {
    if !directory.exists() {
        return Err(anyhow!("directory does not exist: {}", directory.display()));
    }
    if !directory.is_dir() {
        return Err(anyhow!("path is not a directory: {}", directory.display()));
    }

    let mut tracks = Vec::new();

    for entry in WalkDir::new(directory).follow_links(false) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.into_path();
        if !is_supported_audio(&path) {
            continue;
        }

        let title = build_title(&path);
        let duration = probe_duration(&path);

        tracks.push(Track {
            path,
            title,
            duration,
        });
    }

    tracks.sort_by(|left, right| {
        let left_key = left.path.to_string_lossy().to_lowercase();
        let right_key = right.path.to_string_lossy().to_lowercase();
        left_key.cmp(&right_key)
    });

    Ok(tracks)
}

fn is_supported_audio(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };

    SUPPORTED_EXTENSIONS
        .iter()
        .any(|allowed| extension.eq_ignore_ascii_case(allowed))
}

fn build_title(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("UNKNOWN TITLE");

    let normalized = stem.replace('_', " ").replace('-', " ");
    let trimmed = normalized.trim();

    if trimmed.is_empty() {
        "UNKNOWN TITLE".to_string()
    } else {
        trimmed.to_string()
    }
}

fn probe_duration(path: &Path) -> Option<Duration> {
    let file = File::open(path).ok()?;
    let decoder = Decoder::try_from(file).ok()?;
    decoder.total_duration()
}

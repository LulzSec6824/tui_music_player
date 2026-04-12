use std::{
    fs,
    fs::File,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiMode {
    Explorer,
    Player,
}

#[derive(Clone, Debug)]
pub struct ExplorerEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub is_parent: bool,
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
    ui_mode: UiMode,
    explorer_path: PathBuf,
    explorer_entries: Vec<ExplorerEntry>,
    explorer_index: usize,
    spectrum_cache: Vec<TrackSpectrum>,
    audio: Option<AudioEngine>,
}

impl App {
    pub fn new(directory: &Path, tick_rate: Duration) -> Result<Self> {
        if !directory.exists() {
            return Err(anyhow!("directory does not exist: {}", directory.display()));
        }
        if !directory.is_dir() {
            return Err(anyhow!("path is not a directory: {}", directory.display()));
        }

        let zero_bars = vec![0; DEFAULT_BIN_COUNT];
        let mut app = Self {
            tracks: Vec::new(),
            current_index: 0,
            is_paused: true,
            volume: INITIAL_VOLUME,
            current_position: Duration::ZERO,
            current_duration: None,
            latest_bars: zero_bars.clone(),
            visual_bars: zero_bars.clone(),
            peak_hold_bars: zero_bars,
            message: "Choose a song and press Enter to start playback".to_string(),
            should_quit: false,
            tick_rate,
            ui_mode: UiMode::Explorer,
            explorer_path: directory.to_path_buf(),
            explorer_entries: Vec::new(),
            explorer_index: 0,
            spectrum_cache: Vec::new(),
            audio: None,
        };

        app.refresh_explorer_entries_with_preferred(None)?;
        if app.explorer_entries.is_empty() {
            app.message = format!(
                "No folders or supported audio files found in {}",
                app.explorer_path.display()
            );
        }

        Ok(app)
    }

    pub fn ui_mode(&self) -> UiMode {
        self.ui_mode
    }

    pub fn explorer_path(&self) -> &Path {
        &self.explorer_path
    }

    pub fn explorer_entries(&self) -> &[ExplorerEntry] {
        &self.explorer_entries
    }

    pub fn explorer_index(&self) -> usize {
        self.explorer_index
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            self.should_quit = true;
            return;
        }

        if matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q')) {
            self.should_quit = true;
            return;
        }

        match self.ui_mode {
            UiMode::Explorer => self.handle_explorer_key(key.code),
            UiMode::Player => self.handle_player_key(key.code),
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

    fn handle_player_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Char('n') | KeyCode::Char('N') => self.next_track(false),
            KeyCode::Char('p') | KeyCode::Char('P') => self.previous_track(),
            KeyCode::Char('l') | KeyCode::Char('L') => self.open_explorer(),
            KeyCode::Left => self.seek(-SEEK_STEP_SECONDS),
            KeyCode::Right => self.seek(SEEK_STEP_SECONDS),
            KeyCode::Up => self.adjust_volume(VOLUME_STEP),
            KeyCode::Down => self.adjust_volume(-VOLUME_STEP),
            _ => {}
        }
    }

    fn handle_explorer_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => self.move_explorer_selection(-1),
            KeyCode::Down => self.move_explorer_selection(1),
            KeyCode::Left => self.enter_parent_directory(),
            KeyCode::Right | KeyCode::Enter => self.activate_explorer_selection(),
            KeyCode::Esc => self.cancel_explorer(),
            _ => {}
        }
    }

    fn open_explorer(&mut self) {
        let preferred = self.current_track().map(|track| track.path.clone());
        if let Some(track_directory) = preferred.as_ref().and_then(|path| path.parent()) {
            self.explorer_path = track_directory.to_path_buf();
        }

        if let Err(error) = self.refresh_explorer_entries_with_preferred(preferred.as_deref()) {
            self.message = format!("Explorer refresh failed: {error}");
            return;
        }

        self.ui_mode = UiMode::Explorer;
        self.message = "Explorer opened: choose a song or press Esc to return".to_string();
    }

    fn cancel_explorer(&mut self) {
        if self.audio.is_some() {
            self.ui_mode = UiMode::Player;
            self.message = "Returned to player".to_string();
        } else {
            self.message = "Select a song to begin playback".to_string();
        }
    }

    fn move_explorer_selection(&mut self, delta: isize) {
        if self.explorer_entries.is_empty() {
            return;
        }

        let last_index = self.explorer_entries.len().saturating_sub(1);
        if delta.is_negative() {
            self.explorer_index = self.explorer_index.saturating_sub(delta.unsigned_abs());
        } else {
            self.explorer_index = (self.explorer_index + delta as usize).min(last_index);
        }
    }

    fn enter_parent_directory(&mut self) {
        let Some(parent) = self.explorer_path.parent() else {
            return;
        };

        let previous_directory = self.explorer_path.clone();
        self.explorer_path = parent.to_path_buf();

        if let Err(error) =
            self.refresh_explorer_entries_with_preferred(Some(previous_directory.as_path()))
        {
            self.message = format!("Explorer navigation failed: {error}");
        }
    }

    fn activate_explorer_selection(&mut self) {
        let Some(entry) = self.explorer_entries.get(self.explorer_index).cloned() else {
            return;
        };

        if entry.is_dir {
            let previous_directory = self.explorer_path.clone();
            self.explorer_path = entry.path;

            let preferred = if entry.is_parent {
                Some(previous_directory.as_path())
            } else {
                None
            };

            if let Err(error) = self.refresh_explorer_entries_with_preferred(preferred) {
                self.message = format!("Explorer navigation failed: {error}");
            }
        } else {
            self.select_and_play(entry.path);
        }
    }

    fn select_and_play(&mut self, selected_path: PathBuf) {
        let Some(directory) = selected_path.parent() else {
            self.message = "Unable to determine selected file directory".to_string();
            return;
        };
        let directory = directory.to_path_buf();

        let tracks = match scan_tracks(&directory) {
            Ok(tracks) => tracks,
            Err(error) => {
                self.message = format!("Track scan failed: {error}");
                return;
            }
        };

        if tracks.is_empty() {
            self.message = format!(
                "No supported audio files found under {}",
                directory.display()
            );
            return;
        }

        let Some(selected_index) = tracks.iter().position(|track| track.path == selected_path)
        else {
            self.message = "Selected file was not found in refreshed playlist".to_string();
            return;
        };

        let (spectrum_cache, analysis_failures) = build_spectrum_cache(&tracks);

        let audio_tracks = tracks
            .iter()
            .map(|track| AudioTrack {
                path: track.path.clone(),
                duration: track.duration,
            })
            .collect();

        let mut audio = match AudioEngine::new(audio_tracks, self.volume) {
            Ok(audio) => audio,
            Err(error) => {
                self.message = format!("Audio initialization failed: {error}");
                return;
            }
        };

        if let Err(error) = audio.play_index(selected_index) {
            self.message = format!("Failed to play selected track: {error}");
            return;
        }

        let latest_bars = spectrum_cache
            .get(selected_index)
            .map(|spectrum| spectrum.bars_at(Duration::ZERO))
            .unwrap_or_else(|| vec![0; DEFAULT_BIN_COUNT]);

        self.tracks = tracks;
        self.current_index = selected_index;
        self.is_paused = false;
        self.volume = audio.volume();
        self.current_position = Duration::ZERO;
        self.current_duration = audio.duration().or_else(|| {
            self.tracks
                .get(self.current_index)
                .and_then(|track| track.duration)
        });
        self.latest_bars = latest_bars.clone();
        self.visual_bars = latest_bars.clone();
        self.peak_hold_bars = latest_bars;
        self.spectrum_cache = spectrum_cache;
        self.audio = Some(audio);
        self.ui_mode = UiMode::Player;

        self.explorer_path = directory;
        let explorer_refresh_error = self
            .refresh_explorer_entries_with_preferred(Some(selected_path.as_path()))
            .err();

        let title = self
            .current_track()
            .map(|track| track.title.as_str())
            .unwrap_or("Unknown");
        self.message = format!("Playing: {title}");

        if analysis_failures > 0 {
            self.message.push_str(&format!(
                " ({} spectrum cache fallback(s))",
                analysis_failures
            ));
        }

        if let Some(error) = explorer_refresh_error {
            self.message
                .push_str(&format!(" | Explorer refresh failed: {error}"));
        }
    }

    fn refresh_explorer_entries_with_preferred(&mut self, preferred: Option<&Path>) -> Result<()> {
        let previous_selection = self
            .explorer_entries
            .get(self.explorer_index)
            .map(|entry| entry.path.clone());

        self.explorer_entries = load_explorer_entries(&self.explorer_path)?;

        if self.explorer_entries.is_empty() {
            self.explorer_index = 0;
            return Ok(());
        }

        let target = preferred.map(Path::to_path_buf).or(previous_selection);

        if let Some(target_path) = target {
            if let Some(index) = self
                .explorer_entries
                .iter()
                .position(|entry| entry.path == target_path)
            {
                self.explorer_index = index;
                return Ok(());
            }
        }

        self.explorer_index = self
            .explorer_index
            .min(self.explorer_entries.len().saturating_sub(1));
        Ok(())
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

fn build_spectrum_cache(tracks: &[Track]) -> (Vec<TrackSpectrum>, usize) {
    let mut spectrum_cache = Vec::with_capacity(tracks.len());
    let mut analysis_failures = 0usize;

    for track in tracks {
        match precompute_track_spectrum(&track.path, DEFAULT_BIN_COUNT) {
            Ok(spectrum) => spectrum_cache.push(spectrum),
            Err(_) => {
                spectrum_cache.push(TrackSpectrum::empty(DEFAULT_BIN_COUNT));
                analysis_failures += 1;
            }
        }
    }

    (spectrum_cache, analysis_failures)
}

fn load_explorer_entries(directory: &Path) -> Result<Vec<ExplorerEntry>> {
    if !directory.exists() {
        return Err(anyhow!("directory does not exist: {}", directory.display()));
    }
    if !directory.is_dir() {
        return Err(anyhow!("path is not a directory: {}", directory.display()));
    }

    let mut entries = Vec::new();

    if let Some(parent) = directory.parent() {
        entries.push(ExplorerEntry {
            path: parent.to_path_buf(),
            name: "..".to_string(),
            is_dir: true,
            is_parent: true,
        });
    }

    let read_dir = fs::read_dir(directory)
        .with_context(|| format!("unable to read directory: {}", directory.display()))?;

    for entry_result in read_dir {
        let entry = entry_result?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().to_string();

        if file_type.is_dir() {
            entries.push(ExplorerEntry {
                path,
                name,
                is_dir: true,
                is_parent: false,
            });
        } else if file_type.is_file() && is_supported_audio(&path) {
            entries.push(ExplorerEntry {
                path,
                name,
                is_dir: false,
                is_parent: false,
            });
        }
    }

    entries.sort_by(|left, right| {
        let left_group = if left.is_parent {
            0u8
        } else if left.is_dir {
            1u8
        } else {
            2u8
        };
        let right_group = if right.is_parent {
            0u8
        } else if right.is_dir {
            1u8
        } else {
            2u8
        };

        left_group
            .cmp(&right_group)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });

    Ok(entries)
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

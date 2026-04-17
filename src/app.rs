use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    audio::{AudioEngine, AudioTrack},
    lyrics::{self, LyricsPayload, SyncedLyricLine},
    online::{DownloadedTrack, OnlineWorker, SearchRequest, WorkerEvent},
    spectrum::{TrackSpectrum, precompute_track_spectrum},
};

const INITIAL_VOLUME: f32 = 1.0;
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
    pub artist: Option<String>,
    pub source_url: Option<String>,
    pub duration: Option<Duration>,
    pub is_temporary: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiMode {
    Search,
    Player,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlayerView {
    Spectrum,
    Lyrics,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SearchJobState {
    Idle,
    Working { query: String, stage: String },
    Failed { query: String, error: String },
    Ready { query: String, title: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SearchInput {
    text: String,
    cursor: usize,
}

impl SearchInput {
    fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
        }
    }

    fn set_text(&mut self, text: String) {
        self.text = text;
        self.cursor = self.char_count();
    }

    fn char_count(&self) -> usize {
        self.text.chars().count()
    }

    fn byte_index_for_char(&self, char_index: usize) -> usize {
        if char_index == 0 {
            return 0;
        }

        self.text
            .char_indices()
            .nth(char_index)
            .map(|(byte_index, _)| byte_index)
            .unwrap_or(self.text.len())
    }

    fn insert_char(&mut self, ch: char) {
        let byte_index = self.byte_index_for_char(self.cursor);
        self.text.insert(byte_index, ch);
        self.cursor += 1;
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }

        let end = self.byte_index_for_char(self.cursor);
        let start = self.byte_index_for_char(self.cursor.saturating_sub(1));
        self.text.replace_range(start..end, "");
        self.cursor = self.cursor.saturating_sub(1);
    }

    fn delete(&mut self) {
        if self.cursor >= self.char_count() {
            return;
        }

        let start = self.byte_index_for_char(self.cursor);
        let end = self.byte_index_for_char(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.char_count());
    }

    fn move_home(&mut self) {
        self.cursor = 0;
    }

    fn move_end(&mut self) {
        self.cursor = self.char_count();
    }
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
    player_view: PlayerView,
    search_input: SearchInput,
    search_state: SearchJobState,
    active_job_id: Option<u64>,
    next_job_id: u64,
    lyrics: LyricsPayload,
    spectrum_cache: Vec<TrackSpectrum>,
    audio: Option<AudioEngine>,
    worker: Option<OnlineWorker>,
    tracked_temp_files: Vec<PathBuf>,
}

impl App {
    pub fn new(tick_rate: Duration) -> Result<Self> {
        let worker = OnlineWorker::spawn().context("failed to start online worker")?;
        let zero_bars = vec![0; DEFAULT_BIN_COUNT];

        Ok(Self {
            tracks: Vec::new(),
            current_index: 0,
            is_paused: true,
            volume: INITIAL_VOLUME,
            current_position: Duration::ZERO,
            current_duration: None,
            latest_bars: zero_bars.clone(),
            visual_bars: zero_bars.clone(),
            peak_hold_bars: zero_bars,
            message: "Type a song name and press Enter to search online".to_string(),
            should_quit: false,
            tick_rate,
            ui_mode: UiMode::Search,
            player_view: PlayerView::Spectrum,
            search_input: SearchInput::new(),
            search_state: SearchJobState::Idle,
            active_job_id: None,
            next_job_id: 1,
            lyrics: LyricsPayload::Missing,
            spectrum_cache: Vec::new(),
            audio: None,
            worker: Some(worker),
            tracked_temp_files: Vec::new(),
        })
    }

    pub fn ui_mode(&self) -> UiMode {
        self.ui_mode
    }

    pub fn player_view(&self) -> PlayerView {
        self.player_view
    }

    pub fn current_track(&self) -> Option<&Track> {
        self.tracks.get(self.current_index)
    }

    pub fn search_query(&self) -> &str {
        &self.search_input.text
    }

    pub fn search_cursor(&self) -> usize {
        self.search_input.cursor
    }

    pub fn search_status_line(&self) -> String {
        match &self.search_state {
            SearchJobState::Idle => "Idle: enter a query and press Enter".to_string(),
            SearchJobState::Working { query, stage } => {
                format!("Searching '{query}': {stage}")
            }
            SearchJobState::Failed { query, error } => {
                format!("Search failed for '{query}': {error}")
            }
            SearchJobState::Ready { query, title } => {
                format!("Ready: '{query}' -> '{title}'")
            }
        }
    }

    pub fn lyrics_payload(&self) -> &LyricsPayload {
        &self.lyrics
    }

    pub fn synced_lyrics(&self) -> Option<&[SyncedLyricLine]> {
        match &self.lyrics {
            LyricsPayload::Synced { lines, .. } => Some(lines),
            _ => None,
        }
    }

    pub fn plain_lyrics(&self) -> Option<&[String]> {
        match &self.lyrics {
            LyricsPayload::Plain { lines, .. } => Some(lines),
            _ => None,
        }
    }

    pub fn active_synced_lyric_index(&self) -> Option<usize> {
        let lines = self.synced_lyrics()?;
        lyrics::active_line_index(lines, self.current_position)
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
            UiMode::Search => self.handle_search_key(key),
            UiMode::Player => self.handle_player_key(key),
        }
    }

    pub fn tick(&mut self) {
        self.poll_worker_events();

        let finished = self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.has_tracks() && audio.is_finished());
        if finished {
            self.on_track_finished();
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

    fn handle_player_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Left => self.seek(-SEEK_STEP_SECONDS),
            KeyCode::Right => self.seek(SEEK_STEP_SECONDS),
            KeyCode::Up => self.adjust_volume(VOLUME_STEP),
            KeyCode::Down => self.adjust_volume(-VOLUME_STEP),
            KeyCode::Char('c') | KeyCode::Char('C') => self.toggle_player_view(),
            KeyCode::Char('s') | KeyCode::Char('S') | KeyCode::Char('/') => {
                self.ui_mode = UiMode::Search;
                self.message = "Search panel opened".to_string();
            }
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.submit_search(),
            KeyCode::Esc => {
                if self.audio.is_some() {
                    self.ui_mode = UiMode::Player;
                    self.message = "Returned to player".to_string();
                }
            }
            KeyCode::Backspace => self.search_input.backspace(),
            KeyCode::Delete => self.search_input.delete(),
            KeyCode::Left => self.search_input.move_left(),
            KeyCode::Right => self.search_input.move_right(),
            KeyCode::Home => self.search_input.move_home(),
            KeyCode::End => self.search_input.move_end(),
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.search_input.insert_char(character)
            }
            _ => {}
        }
    }

    fn submit_search(&mut self) {
        let query = self.search_input.text.trim().to_string();
        if query.is_empty() {
            self.message = "Search query is empty".to_string();
            return;
        }

        let Some(worker) = self.worker.as_ref() else {
            self.message = "Online worker is unavailable".to_string();
            return;
        };

        let job_id = self.next_job_id;
        self.next_job_id = self.next_job_id.saturating_add(1);

        if let Err(error) = worker.submit(SearchRequest {
            job_id,
            query: query.clone(),
        }) {
            self.search_state = SearchJobState::Failed {
                query,
                error: error.to_string(),
            };
            self.message = "Unable to queue search request".to_string();
            return;
        }

        self.active_job_id = Some(job_id);
        self.search_state = SearchJobState::Working {
            query: query.clone(),
            stage: "Queued".to_string(),
        };
        self.search_input.set_text(query.clone());
        self.ui_mode = UiMode::Search;
        self.message = format!("Searching '{query}'...");
    }

    fn poll_worker_events(&mut self) {
        let mut events = Vec::new();
        if let Some(worker) = self.worker.as_ref() {
            while let Some(event) = worker.try_recv() {
                events.push(event);
            }
        }

        for event in events {
            self.apply_worker_event(event);
        }
    }

    fn apply_worker_event(&mut self, event: WorkerEvent) {
        if let Some(next_state) =
            transition_search_state(&self.search_state, self.active_job_id, &event)
        {
            self.search_state = next_state;
        }

        match event {
            WorkerEvent::Status { job_id, stage } => {
                if Some(job_id) == self.active_job_id {
                    self.message = stage;
                }
            }
            WorkerEvent::Completed { job_id, result } => {
                if Some(job_id) != self.active_job_id {
                    return;
                }

                self.active_job_id = None;

                match result {
                    Ok(downloaded) => {
                        if let Err(error) = self.load_downloaded_track(downloaded) {
                            let query = current_query_for_state(&self.search_state);
                            let details = format!("{error:#}");
                            self.search_state = SearchJobState::Failed {
                                query,
                                error: details.clone(),
                            };
                            self.message = format!("Failed to start playback: {details}");
                        }
                    }
                    Err(error_message) => {
                        self.message = format!("Search failed: {error_message}");
                    }
                }
            }
        }
    }

    fn load_downloaded_track(&mut self, downloaded: DownloadedTrack) -> Result<()> {
        self.stop_audio_and_cleanup_current_temp();

        let track = Track {
            path: downloaded.audio_path.clone(),
            title: downloaded.title.clone(),
            artist: downloaded.artist.clone(),
            source_url: Some(downloaded.source_url.clone()),
            duration: downloaded.duration,
            is_temporary: true,
        };

        let tracks = vec![track.clone()];
        let (spectrum_cache, analysis_failures) = build_spectrum_cache(&tracks);

        let audio_tracks = tracks
            .iter()
            .map(|track| AudioTrack {
                path: track.path.clone(),
                duration: track.duration,
            })
            .collect();

        let mut audio = AudioEngine::new(audio_tracks, self.volume)
            .context("audio initialization failed for downloaded track")?;
        audio
            .play_index(0)
            .context("unable to begin playback for downloaded track")?;

        let latest_bars = spectrum_cache
            .first()
            .map(|spectrum| spectrum.bars_at(Duration::ZERO))
            .unwrap_or_else(|| vec![0; DEFAULT_BIN_COUNT]);

        self.tracks = tracks;
        self.current_index = 0;
        self.current_position = Duration::ZERO;
        self.current_duration = track.duration;
        self.is_paused = false;
        self.volume = audio.volume();
        self.latest_bars = latest_bars.clone();
        self.visual_bars = latest_bars.clone();
        self.peak_hold_bars = latest_bars;
        self.spectrum_cache = spectrum_cache;
        self.audio = Some(audio);
        self.lyrics = downloaded.lyrics;
        self.ui_mode = UiMode::Player;
        self.player_view = if matches!(self.lyrics, LyricsPayload::Plain { .. }) {
            PlayerView::Lyrics
        } else {
            PlayerView::Spectrum
        };

        self.track_temp_file(track.path.clone());

        let lyric_mode = match &self.lyrics {
            LyricsPayload::Synced { .. } => "synced lyrics",
            LyricsPayload::Plain { .. } => "plain lyrics",
            LyricsPayload::Missing => "no lyrics",
        };

        self.message = format!("Playing: {} ({lyric_mode})", track.title);
        if analysis_failures > 0 {
            self.message
                .push_str(&format!(" | spectrum fallback: {analysis_failures}"));
        }

        Ok(())
    }

    fn stop_audio_and_cleanup_current_temp(&mut self) {
        self.audio = None;

        let previous_temp_path = self
            .current_track()
            .and_then(|track| track.is_temporary.then(|| track.path.clone()));

        if let Some(path) = previous_temp_path {
            let _ = remove_tracked_temp_file(&path, &mut self.tracked_temp_files);
        }

        self.tracks.clear();
        self.spectrum_cache.clear();
        self.current_index = 0;
        self.current_position = Duration::ZERO;
        self.current_duration = None;
        self.lyrics = LyricsPayload::Missing;
        self.reset_visual_state();
    }

    fn on_track_finished(&mut self) {
        let finished_track = self.current_track().cloned();
        self.audio = None;

        self.tracks.clear();
        self.spectrum_cache.clear();
        self.current_index = 0;
        self.current_position = Duration::ZERO;
        self.current_duration = None;
        self.is_paused = true;
        self.lyrics = LyricsPayload::Missing;
        self.reset_visual_state();
        self.ui_mode = UiMode::Search;

        if let Some(track) = finished_track {
            if track.is_temporary {
                match remove_tracked_temp_file(&track.path, &mut self.tracked_temp_files) {
                    Ok(()) => {
                        self.message = format!(
                            "Playback finished. Temporary file cleaned for '{}'",
                            track.title
                        );
                    }
                    Err(error) => {
                        self.message = format!(
                            "Playback finished, but cleanup failed for '{}': {error}",
                            track.title
                        );
                    }
                }
            } else {
                self.message = format!("Playback finished: {}", track.title);
            }
        }
    }

    fn track_temp_file(&mut self, path: PathBuf) {
        if !self
            .tracked_temp_files
            .iter()
            .any(|existing| existing == &path)
        {
            self.tracked_temp_files.push(path);
        }
    }

    fn cleanup_all_temp_files(&mut self) {
        let files = self.tracked_temp_files.clone();
        for path in files {
            let _ = remove_tracked_temp_file(&path, &mut self.tracked_temp_files);
        }
    }

    fn toggle_player_view(&mut self) {
        self.player_view = match self.player_view {
            PlayerView::Spectrum => PlayerView::Lyrics,
            PlayerView::Lyrics => PlayerView::Spectrum,
        };

        self.message = match self.player_view {
            PlayerView::Spectrum => "Switched to spectrum view".to_string(),
            PlayerView::Lyrics => {
                if self.lyrics.is_missing() {
                    "Switched to lyrics view (no lyrics available)".to_string()
                } else {
                    format!("Switched to lyrics view ({})", self.lyrics.source_label())
                }
            }
        };
    }

    fn toggle_pause(&mut self) {
        let Some(audio) = self.audio.as_ref() else {
            self.message = "No active playback".to_string();
            return;
        };

        audio.toggle_pause();
        self.is_paused = audio.is_paused();

        self.message = if self.is_paused {
            "Paused".to_string()
        } else {
            "Playing".to_string()
        };
    }

    fn seek(&mut self, delta_seconds: i64) {
        let Some(audio) = self.audio.as_ref() else {
            self.message = "No active playback".to_string();
            return;
        };

        if let Err(error) = audio.seek_delta_seconds(delta_seconds) {
            self.message = format!("Seek failed: {error}");
        }
    }

    fn adjust_volume(&mut self, delta: f32) {
        let Some(audio) = self.audio.as_mut() else {
            self.message = "No active playback".to_string();
            return;
        };

        self.volume = audio.volume_delta(delta);
        self.message = format!("Volume: {:.0}%", self.volume * 100.0);
    }

    fn refresh_spectrum(&mut self) {
        self.latest_bars = self
            .spectrum_cache
            .get(self.current_index)
            .map(|spectrum| spectrum.bars_at(self.current_position))
            .unwrap_or_else(|| vec![0; DEFAULT_BIN_COUNT]);
    }

    fn reset_visual_state(&mut self) {
        self.latest_bars = vec![0; DEFAULT_BIN_COUNT];
        self.visual_bars = vec![0; DEFAULT_BIN_COUNT];
        self.peak_hold_bars = vec![0; DEFAULT_BIN_COUNT];
    }

    fn update_visual_dynamics(&mut self) {
        if self.visual_bars.len() != self.latest_bars.len()
            || self.peak_hold_bars.len() != self.latest_bars.len()
        {
            self.visual_bars = self.latest_bars.clone();
            self.peak_hold_bars = self.latest_bars.clone();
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

impl Drop for App {
    fn drop(&mut self) {
        self.audio = None;
        self.cleanup_all_temp_files();

        if let Some(worker) = self.worker.as_mut() {
            worker.shutdown();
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

fn remove_tracked_temp_file(path: &Path, tracked: &mut Vec<PathBuf>) -> Result<()> {
    tracked.retain(|tracked_path| tracked_path != path);

    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow!(
            "failed to remove temporary file {}: {error}",
            path.display()
        )),
    }
}

fn current_query_for_state(state: &SearchJobState) -> String {
    match state {
        SearchJobState::Working { query, .. }
        | SearchJobState::Failed { query, .. }
        | SearchJobState::Ready { query, .. } => query.clone(),
        SearchJobState::Idle => String::new(),
    }
}

fn transition_search_state(
    state: &SearchJobState,
    active_job_id: Option<u64>,
    event: &WorkerEvent,
) -> Option<SearchJobState> {
    match event {
        WorkerEvent::Status { job_id, stage } => {
            if Some(*job_id) != active_job_id {
                return None;
            }

            Some(SearchJobState::Working {
                query: current_query_for_state(state),
                stage: stage.clone(),
            })
        }
        WorkerEvent::Completed { job_id, result } => {
            if Some(*job_id) != active_job_id {
                return None;
            }

            match result {
                Ok(downloaded) => Some(SearchJobState::Ready {
                    query: downloaded.query.clone(),
                    title: downloaded.title.clone(),
                }),
                Err(error) => Some(SearchJobState::Failed {
                    query: current_query_for_state(state),
                    error: error.clone(),
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_temp_path(label: &str) -> PathBuf {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_nanos();
        std::env::temp_dir().join(format!("tui_music_player_{label}_{suffix}.tmp"))
    }

    #[test]
    fn state_transition_updates_to_working_for_active_status_event() {
        let current = SearchJobState::Working {
            query: "shape of you".to_string(),
            stage: "Queued".to_string(),
        };

        let event = WorkerEvent::Status {
            job_id: 4,
            stage: "Downloading".to_string(),
        };

        let next = transition_search_state(&current, Some(4), &event).expect("expected update");

        assert_eq!(
            next,
            SearchJobState::Working {
                query: "shape of you".to_string(),
                stage: "Downloading".to_string(),
            }
        );
    }

    #[test]
    fn state_transition_handles_success_and_failure() {
        let current = SearchJobState::Working {
            query: "numb".to_string(),
            stage: "Searching".to_string(),
        };

        let success = WorkerEvent::Completed {
            job_id: 2,
            result: Ok(DownloadedTrack {
                query: "numb".to_string(),
                title: "Numb".to_string(),
                artist: Some("Linkin Park".to_string()),
                source_url: "https://youtube.com/watch?v=kXYiU_JCYtU".to_string(),
                duration: Some(Duration::from_secs(185)),
                audio_path: PathBuf::from("/tmp/placeholder.m4a"),
                lyrics: LyricsPayload::Missing,
            }),
        };

        let failure = WorkerEvent::Completed {
            job_id: 2,
            result: Err("network error".to_string()),
        };

        let success_state =
            transition_search_state(&current, Some(2), &success).expect("success update");
        let failure_state =
            transition_search_state(&current, Some(2), &failure).expect("failure update");

        assert_eq!(
            success_state,
            SearchJobState::Ready {
                query: "numb".to_string(),
                title: "Numb".to_string(),
            }
        );
        assert_eq!(
            failure_state,
            SearchJobState::Failed {
                query: "numb".to_string(),
                error: "network error".to_string(),
            }
        );
    }

    #[test]
    fn state_transition_ignores_stale_job_events() {
        let current = SearchJobState::Working {
            query: "query".to_string(),
            stage: "Running".to_string(),
        };

        let event = WorkerEvent::Status {
            job_id: 99,
            stage: "Ignored".to_string(),
        };

        assert!(transition_search_state(&current, Some(1), &event).is_none());
    }

    #[test]
    fn temp_cleanup_removes_existing_file() {
        let path = unique_temp_path("cleanup_existing");
        fs::write(&path, "temp").expect("failed to create temp file");

        let mut tracked = vec![path.clone()];
        remove_tracked_temp_file(&path, &mut tracked).expect("cleanup should succeed");

        assert!(!path.exists());
        assert!(tracked.is_empty());
    }

    #[test]
    fn temp_cleanup_tolerates_missing_files() {
        let path = unique_temp_path("cleanup_missing");
        if path.exists() {
            let _ = fs::remove_file(&path);
        }

        let mut tracked = vec![path.clone()];
        remove_tracked_temp_file(&path, &mut tracked).expect("missing file should not fail");

        assert!(tracked.is_empty());
    }
}

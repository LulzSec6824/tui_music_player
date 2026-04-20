use std::{
    cmp::Ordering,
    fs,
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow};
use reqwest::Client;
use yt_dlp::{
    Downloader, VideoSelection,
    model::{format::Format, video::Video},
};

use crate::lyrics::{self, LyricsPayload, LyricsSource};

const TMP_ROOT_DIR: &str = "tmp";
const TMP_LIBS_DIR: &str = "libs";
const TMP_DOWNLOADS_DIR: &str = "downloads";
const TMP_LYRICS_DIR: &str = "lyrics";

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub job_id: u64,
    pub query: String,
}

#[derive(Clone, Debug)]
pub struct DownloadedTrack {
    pub query: String,
    pub title: String,
    pub artist: Option<String>,
    pub source_url: String,
    pub duration: Option<Duration>,
    pub audio_path: PathBuf,
    pub lyrics: LyricsPayload,
}

#[derive(Clone, Debug)]
pub enum WorkerEvent {
    Status {
        job_id: u64,
        stage: String,
    },
    Completed {
        job_id: u64,
        result: std::result::Result<DownloadedTrack, String>,
    },
}

enum WorkerCommand {
    Search(SearchRequest),
    Shutdown,
}

pub struct OnlineWorker {
    command_tx: Sender<WorkerCommand>,
    event_rx: Receiver<WorkerEvent>,
    join_handle: Option<JoinHandle<()>>,
}

impl OnlineWorker {
    pub fn spawn() -> Result<Self> {
        ensure_tmp_workspace().context("failed to prepare tmp workspace")?;

        let (command_tx, command_rx) = mpsc::channel::<WorkerCommand>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();

        let join_handle = thread::Builder::new()
            .name("online-worker".to_string())
            .spawn(move || run_worker(command_rx, event_tx))
            .context("failed to spawn online worker thread")?;

        Ok(Self {
            command_tx,
            event_rx,
            join_handle: Some(join_handle),
        })
    }

    pub fn submit(&self, request: SearchRequest) -> Result<()> {
        self.command_tx
            .send(WorkerCommand::Search(request))
            .context("failed to send search request to worker")
    }

    pub fn try_recv(&self) -> Option<WorkerEvent> {
        match self.event_rx.try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.command_tx.send(WorkerCommand::Shutdown);

        if let Some(join_handle) = self.join_handle.take() {
            let _ = join_handle.join();
        }
    }
}

impl Drop for OnlineWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker(command_rx: Receiver<WorkerCommand>, event_tx: Sender<WorkerEvent>) {
    while let Ok(command) = command_rx.recv() {
        match command {
            WorkerCommand::Shutdown => break,
            WorkerCommand::Search(request) => {
                let result = run_search_job(&request, &event_tx)
                    .map_err(|error| format!("search failed: {error:#}"));

                let _ = event_tx.send(WorkerEvent::Completed {
                    job_id: request.job_id,
                    result,
                });
            }
        }
    }
}

fn run_search_job(
    request: &SearchRequest,
    event_tx: &Sender<WorkerEvent>,
) -> Result<DownloadedTrack> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to build tokio runtime for online worker")?;

    runtime.block_on(process_search_job(request, event_tx))
}

async fn process_search_job(
    request: &SearchRequest,
    event_tx: &Sender<WorkerEvent>,
) -> Result<DownloadedTrack> {
    send_status(event_tx, request.job_id, "Preparing download workspace");
    let paths = WorkerPaths::prepare()?;

    send_status(event_tx, request.job_id, "Initializing yt-dlp dependencies");
    let downloader = Downloader::with_new_binaries(&paths.executables_dir, &paths.output_dir)
        .await
        .context("unable to install or update yt-dlp/ffmpeg binaries")?
        .build()
        .await
        .context("unable to build yt-dlp downloader")?;

    send_status(event_tx, request.job_id, "Searching YouTube");
    let playlist = downloader
        .youtube_extractor()
        .search(&request.query, 5)
        .await
        .context("youtube search failed")?;

    let entry = select_first_available_entry(&playlist).ok_or_else(|| {
        anyhow!(
            "no results found for '{}'; try another query",
            request.query
        )
    })?;

    let source_url = normalize_video_url(&entry.url);

    send_status(event_tx, request.job_id, "Resolving video metadata");
    let video = downloader
        .fetch_video_infos(&source_url)
        .await
        .with_context(|| format!("failed to resolve video metadata for {source_url}"))?;

    send_status(event_tx, request.job_id, "Selecting playable audio format");
    let selected_audio = preferred_audio_format(&video).ok_or_else(|| {
        anyhow!(
            "no downloadable audio format available for '{}'; try another query",
            video.title
        )
    })?;

    send_status(
        event_tx,
        request.job_id,
        "Downloading best compatible audio stream",
    );
    let output_name = build_output_name(
        &video.id,
        request.job_id,
        output_extension_for_format(selected_audio),
    );
    let output_name = format!("{TMP_DOWNLOADS_DIR}/{output_name}");
    let audio_path = downloader
        .download_format(selected_audio, &output_name)
        .await
        .with_context(|| format!("failed to download audio stream for {}", video.title))?;

    send_status(event_tx, request.job_id, "Resolving lyrics");
    let lyrics = match resolve_lyrics(&downloader, &video, &paths, request.job_id).await {
        Ok(payload) => payload,
        Err(_) => LyricsPayload::Missing,
    };

    let duration = video
        .duration
        .and_then(|seconds| u64::try_from(seconds).ok())
        .map(Duration::from_secs);

    let title = video.title.clone();
    let source_url = video.webpage_url.clone().unwrap_or(source_url);
    let artist = video.uploader.clone().or(video.channel.clone());

    Ok(DownloadedTrack {
        query: request.query.clone(),
        title,
        artist,
        source_url,
        duration,
        audio_path,
        lyrics,
    })
}

async fn resolve_lyrics(
    downloader: &Downloader,
    video: &Video,
    _paths: &WorkerPaths,
    job_id: u64,
) -> Result<LyricsPayload> {
    if let Some(payload) = fetch_youtube_synced_lyrics(downloader, video, job_id).await? {
        return Ok(payload);
    }

    let client = Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("tui_music_player/0.1")
        .build()
        .context("failed to create LRCLIB HTTP client")?;

    if let Some(payload) =
        lyrics::fetch_lrclib_lyrics(&client, &video.title, video.uploader.as_deref()).await?
    {
        return Ok(payload);
    }

    Ok(LyricsPayload::Missing)
}

async fn fetch_youtube_synced_lyrics(
    downloader: &Downloader,
    video: &Video,
    job_id: u64,
) -> Result<Option<LyricsPayload>> {
    let languages = downloader.list_subtitle_languages(video);
    if languages.is_empty() {
        return Ok(None);
    }

    let ordered = lyrics::preferred_language_codes(&languages);

    for language_code in ordered.into_iter().take(6) {
        let output_name = format!(
            "{TMP_LYRICS_DIR}/{}_{}_{}.vtt",
            sanitize_token(&video.id),
            sanitize_token(&language_code),
            job_id
        );

        let subtitle_path = match downloader
            .download_subtitle(video, &language_code, output_name, true)
            .await
        {
            Ok(path) => path,
            Err(_) => continue,
        };

        let subtitle_contents = match fs::read_to_string(&subtitle_path) {
            Ok(contents) => contents,
            Err(_) => {
                let _ = fs::remove_file(&subtitle_path);
                continue;
            }
        };

        let _ = fs::remove_file(&subtitle_path);

        let lines = lyrics::parse_synced_lyrics(&subtitle_contents);
        if lines.is_empty() {
            continue;
        }

        return Ok(Some(LyricsPayload::Synced {
            source: LyricsSource::YoutubeCaptions,
            lines,
        }));
    }

    Ok(None)
}

fn send_status(event_tx: &Sender<WorkerEvent>, job_id: u64, stage: &str) {
    let _ = event_tx.send(WorkerEvent::Status {
        job_id,
        stage: stage.to_string(),
    });
}

#[derive(Clone, Debug)]
struct WorkerPaths {
    output_dir: PathBuf,
    executables_dir: PathBuf,
}

impl WorkerPaths {
    fn prepare() -> Result<Self> {
        let output_dir = app_tmp_root_dir()?;
        let executables_dir = output_dir.join(TMP_LIBS_DIR);
        let download_dir = output_dir.join(TMP_DOWNLOADS_DIR);
        let lyrics_dir = output_dir.join(TMP_LYRICS_DIR);

        fs::create_dir_all(&output_dir)
            .with_context(|| format!("failed to create tmp root {}", output_dir.display()))?;

        fs::create_dir_all(&executables_dir).with_context(|| {
            format!(
                "failed to create executable directory {}",
                executables_dir.display()
            )
        })?;
        fs::create_dir_all(&download_dir).with_context(|| {
            format!(
                "failed to create download directory {}",
                download_dir.display()
            )
        })?;
        fs::create_dir_all(&lyrics_dir).with_context(|| {
            format!("failed to create lyrics directory {}", lyrics_dir.display())
        })?;

        Ok(Self {
            output_dir,
            executables_dir,
        })
    }
}

pub fn ensure_tmp_workspace() -> Result<()> {
    let _ = WorkerPaths::prepare()?;
    Ok(())
}

fn app_tmp_root_dir() -> Result<PathBuf> {
    let cwd = std::env::current_dir().context("failed to resolve current working directory")?;
    Ok(cwd.join(TMP_ROOT_DIR))
}

fn build_output_name(video_id: &str, job_id: u64, extension: Option<&str>) -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    match extension {
        Some(extension) => format!(
            "{}_{}_{}.{}",
            sanitize_token(video_id),
            job_id,
            timestamp,
            extension
        ),
        None => format!("{}_{}_{}", sanitize_token(video_id), job_id, timestamp),
    }
}

fn sanitize_token(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());

    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            output.push(ch);
        } else {
            output.push('_');
        }
    }

    output.trim_matches('_').to_string()
}

fn normalize_video_url(raw: &str) -> String {
    let trimmed = raw.trim();

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }

    format!("https://www.youtube.com/watch?v={trimmed}")
}

fn select_first_available_entry(
    playlist: &yt_dlp::model::types::playlist::Playlist,
) -> Option<&yt_dlp::model::types::playlist::PlaylistEntry> {
    playlist
        .entries
        .iter()
        .find(|entry| entry.is_available())
        .or_else(|| playlist.entries.first())
}

fn preferred_audio_format(video: &Video) -> Option<&Format> {
    video
        .formats
        .iter()
        .filter(|format| format.is_audio())
        .max_by(|left, right| compare_audio_candidates(left, right))
        .or_else(|| video.best_audio_format())
}

fn compare_audio_candidates(left: &Format, right: &Format) -> Ordering {
    let left_priority = extension_priority(left.download_info.ext.as_str());
    let right_priority = extension_priority(right.download_info.ext.as_str());

    left_priority
        .cmp(&right_priority)
        .then_with(|| left.rates_info.audio_rate.cmp(&right.rates_info.audio_rate))
        .then_with(|| left.file_info.filesize.cmp(&right.file_info.filesize))
        .then_with(|| {
            left.file_info
                .filesize_approx
                .cmp(&right.file_info.filesize_approx)
        })
}

fn extension_priority(extension: &str) -> u8 {
    match extension.to_ascii_lowercase().as_str() {
        "m4a" => 8,
        "mp3" => 7,
        "aac" => 6,
        "flac" => 5,
        "ogg" => 4,
        "wav" => 3,
        "mp4" => 2,
        "webm" => 1,
        _ => 0,
    }
}

fn output_extension_for_format(format: &Format) -> Option<&str> {
    let extension = format.download_info.ext.as_str();
    if extension.eq_ignore_ascii_case("bin") {
        infer_extension_from_codec(format.codec_info.audio_codec.as_deref())
    } else {
        Some(extension)
    }
}

fn infer_extension_from_codec(codec: Option<&str>) -> Option<&'static str> {
    let codec = codec?;
    let lower = codec.to_ascii_lowercase();

    if lower.contains("mp4a") || lower.contains("aac") {
        return Some("m4a");
    }
    if lower.contains("mp3") {
        return Some("mp3");
    }
    if lower.contains("opus") || lower.contains("vorbis") {
        return Some("ogg");
    }
    if lower.contains("flac") {
        return Some("flac");
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use yt_dlp::model::types::playlist::{Playlist, PlaylistEntry};

    fn make_entry(id: &str, availability: Option<&str>) -> PlaylistEntry {
        PlaylistEntry {
            id: id.to_string(),
            title: format!("title-{id}"),
            url: format!("https://youtube.com/watch?v={id}"),
            index: None,
            duration: None,
            thumbnail: None,
            uploader: None,
            channel_id: None,
            availability: availability.map(ToString::to_string),
        }
    }

    fn make_playlist(entries: Vec<PlaylistEntry>) -> Playlist {
        Playlist {
            id: "playlist-id".to_string(),
            title: "playlist-title".to_string(),
            description: None,
            uploader: None,
            uploader_id: None,
            uploader_url: None,
            entries,
            video_count: None,
            url: None,
        }
    }

    #[test]
    fn picks_first_available_result() {
        let playlist = make_playlist(vec![
            make_entry("private", Some("private")),
            make_entry("available", Some("public")),
            make_entry("available-2", Some("public")),
        ]);

        let selected = select_first_available_entry(&playlist).expect("expected a result");
        assert_eq!(selected.id, "available");
    }

    #[test]
    fn falls_back_to_first_result_when_none_marked_available() {
        let playlist = make_playlist(vec![
            make_entry("first", Some("private")),
            make_entry("second", Some("private")),
        ]);

        let selected = select_first_available_entry(&playlist).expect("expected a result");
        assert_eq!(selected.id, "first");
    }

    #[test]
    fn converts_bare_video_id_to_full_url() {
        assert_eq!(
            normalize_video_url("abc123"),
            "https://www.youtube.com/watch?v=abc123"
        );
        assert_eq!(
            normalize_video_url("https://example.com/video"),
            "https://example.com/video"
        );
    }

    #[test]
    fn prefers_m4a_over_webm_extensions() {
        assert!(extension_priority("m4a") > extension_priority("webm"));
        assert!(extension_priority("mp3") > extension_priority("webm"));
    }

    #[test]
    fn infers_extension_from_audio_codec() {
        assert_eq!(infer_extension_from_codec(Some("mp4a.40.2")), Some("m4a"));
        assert_eq!(infer_extension_from_codec(Some("opus")), Some("ogg"));
        assert_eq!(infer_extension_from_codec(Some("vorbis")), Some("ogg"));
        assert_eq!(infer_extension_from_codec(Some("mp3")), Some("mp3"));
        assert_eq!(infer_extension_from_codec(Some("unknown")), None);
        assert_eq!(infer_extension_from_codec(None), None);
    }
}

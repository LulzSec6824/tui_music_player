use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Client, StatusCode};
use serde::Deserialize;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncedLyricLine {
    pub timestamp: Duration,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LyricsSource {
    YoutubeCaptions,
    LrclibSynced,
    LrclibPlain,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LyricsPayload {
    Synced {
        source: LyricsSource,
        lines: Vec<SyncedLyricLine>,
    },
    Plain {
        source: LyricsSource,
        lines: Vec<String>,
    },
    Missing,
}

impl LyricsPayload {
    pub fn source_label(&self) -> &'static str {
        match self {
            Self::Synced { source, .. } | Self::Plain { source, .. } => match source {
                LyricsSource::YoutubeCaptions => "YouTube captions",
                LyricsSource::LrclibSynced => "LRCLIB synced",
                LyricsSource::LrclibPlain => "LRCLIB plain",
            },
            Self::Missing => "Missing",
        }
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

#[derive(Debug, Deserialize)]
struct LrcLibEntry {
    #[serde(rename = "trackName")]
    track_name: Option<String>,
    #[serde(rename = "artistName")]
    artist_name: Option<String>,
    #[serde(rename = "syncedLyrics")]
    synced_lyrics: Option<String>,
    #[serde(rename = "plainLyrics")]
    plain_lyrics: Option<String>,
}

pub fn parse_synced_lyrics(raw: &str) -> Vec<SyncedLyricLine> {
    let from_lrc = parse_lrc_lines(raw);
    if !from_lrc.is_empty() {
        return from_lrc;
    }

    parse_subtitle_cues(raw)
}

pub fn parse_plain_lyrics(raw: &str) -> Vec<String> {
    let mut output = Vec::new();

    for line in raw.lines() {
        let mut candidate = line.trim();
        if candidate.is_empty() {
            continue;
        }

        if candidate.eq_ignore_ascii_case("WEBVTT") || candidate.starts_with("NOTE") {
            continue;
        }
        if candidate.contains("-->") {
            continue;
        }
        if candidate.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }

        loop {
            if !candidate.starts_with('[') {
                break;
            }
            let Some(close) = candidate.find(']') else {
                break;
            };
            if parse_timestamp(&candidate[1..close]).is_none() {
                break;
            }
            candidate = candidate[close + 1..].trim_start();
        }

        let cleaned = strip_markup(candidate).trim().to_string();
        if cleaned.is_empty() {
            continue;
        }

        output.push(cleaned);
    }

    output
}

pub fn active_line_index(lines: &[SyncedLyricLine], playback: Duration) -> Option<usize> {
    if lines.is_empty() || playback < lines[0].timestamp {
        return None;
    }

    let mut low = 0usize;
    let mut high = lines.len();

    while low < high {
        let mid = (low + high) / 2;
        if lines[mid].timestamp <= playback {
            low = mid + 1;
        } else {
            high = mid;
        }
    }

    Some(low.saturating_sub(1))
}

pub fn preferred_language_codes(languages: &[String]) -> Vec<String> {
    fn push_unique(output: &mut Vec<String>, candidate: &str) {
        if output.iter().any(|existing| existing == candidate) {
            return;
        }
        output.push(candidate.to_string());
    }

    let mut ordered = Vec::new();

    for language in languages {
        if language.eq_ignore_ascii_case("en") {
            push_unique(&mut ordered, language);
        }
    }

    for language in languages {
        let lower = language.to_ascii_lowercase();
        if lower.starts_with("en-") || lower.starts_with("en_") {
            push_unique(&mut ordered, language);
        }
    }

    for language in languages {
        push_unique(&mut ordered, language);
    }

    ordered
}

pub async fn fetch_lrclib_lyrics(
    client: &Client,
    title: &str,
    artist: Option<&str>,
) -> Result<Option<LyricsPayload>> {
    if let Some(payload) = fetch_lrclib_get(client, title, artist).await? {
        return Ok(Some(payload));
    }

    let query = match artist {
        Some(artist_name) if !artist_name.trim().is_empty() => {
            format!("{} {}", title.trim(), artist_name.trim())
        }
        _ => title.trim().to_string(),
    };

    fetch_lrclib_search(client, &query).await
}

async fn fetch_lrclib_get(
    client: &Client,
    title: &str,
    artist: Option<&str>,
) -> Result<Option<LyricsPayload>> {
    let mut request = client
        .get("https://lrclib.net/api/get")
        .query(&[("track_name", title.trim())]);

    if let Some(artist_name) = artist {
        if !artist_name.trim().is_empty() {
            request = request.query(&[("artist_name", artist_name.trim())]);
        }
    }

    let response = request
        .send()
        .await
        .context("failed to call LRCLIB get endpoint")?;

    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Ok(None);
    }

    let entry: LrcLibEntry = response
        .json()
        .await
        .context("failed to decode LRCLIB get response")?;

    Ok(payload_from_lrclib_entry(entry))
}

async fn fetch_lrclib_search(client: &Client, query: &str) -> Result<Option<LyricsPayload>> {
    let response = client
        .get("https://lrclib.net/api/search")
        .query(&[("q", query.trim())])
        .send()
        .await
        .context("failed to call LRCLIB search endpoint")?;

    if !response.status().is_success() {
        return Ok(None);
    }

    let entries: Vec<LrcLibEntry> = response
        .json()
        .await
        .context("failed to decode LRCLIB search response")?;

    for entry in entries {
        if let Some(payload) = payload_from_lrclib_entry(entry) {
            return Ok(Some(payload));
        }
    }

    Ok(None)
}

fn payload_from_lrclib_entry(entry: LrcLibEntry) -> Option<LyricsPayload> {
    let _descriptor = match (&entry.track_name, &entry.artist_name) {
        (Some(track), Some(artist)) => format!("{} - {}", artist, track),
        (Some(track), None) => track.clone(),
        _ => String::new(),
    };

    if let Some(synced) = entry.synced_lyrics {
        let lines = parse_synced_lyrics(&synced);
        if !lines.is_empty() {
            return Some(LyricsPayload::Synced {
                source: LyricsSource::LrclibSynced,
                lines,
            });
        }
    }

    if let Some(plain) = entry.plain_lyrics {
        let lines = parse_plain_lyrics(&plain);
        if !lines.is_empty() {
            return Some(LyricsPayload::Plain {
                source: LyricsSource::LrclibPlain,
                lines,
            });
        }
    }

    None
}

fn parse_lrc_lines(raw: &str) -> Vec<SyncedLyricLine> {
    let mut output = Vec::new();

    for line in raw.lines() {
        let mut rest = line.trim();
        if rest.is_empty() {
            continue;
        }

        let mut timestamps = Vec::new();

        while rest.starts_with('[') {
            let Some(close) = rest.find(']') else {
                break;
            };
            let token = &rest[1..close];
            if let Some(timestamp) = parse_timestamp(token) {
                timestamps.push(timestamp);
                rest = rest[close + 1..].trim_start();
            } else {
                break;
            }
        }

        if timestamps.is_empty() {
            continue;
        }

        let text = strip_markup(rest).trim().to_string();
        if text.is_empty() {
            continue;
        }

        for timestamp in timestamps {
            output.push(SyncedLyricLine {
                timestamp,
                text: text.clone(),
            });
        }
    }

    output.sort_by_key(|line| line.timestamp);
    output
}

fn parse_subtitle_cues(raw: &str) -> Vec<SyncedLyricLine> {
    let mut output = Vec::new();
    let mut lines = raw.lines().peekable();

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("WEBVTT") {
            continue;
        }

        let Some((start, _end)) = trimmed.split_once("-->") else {
            continue;
        };

        let Some(timestamp) = parse_timestamp(start.trim()) else {
            continue;
        };

        let mut text_parts = Vec::new();
        while let Some(next) = lines.peek() {
            let content = next.trim();
            if content.is_empty() {
                lines.next();
                break;
            }
            if content.contains("-->") {
                break;
            }

            let cleaned = strip_markup(content);
            if !cleaned.trim().is_empty() {
                text_parts.push(cleaned.trim().to_string());
            }
            lines.next();
        }

        let text = text_parts.join(" ");
        if text.is_empty() {
            continue;
        }

        output.push(SyncedLyricLine { timestamp, text });
    }

    output.sort_by_key(|line| line.timestamp);
    output
}

fn parse_timestamp(token: &str) -> Option<Duration> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parts: Vec<&str> = trimmed.split(':').collect();

    match parts.as_slice() {
        [minutes, seconds] => {
            let minutes = minutes.parse::<u64>().ok()?;
            let (seconds, millis) = parse_seconds_fraction(seconds)?;
            Some(Duration::from_secs(minutes * 60 + seconds) + Duration::from_millis(millis))
        }
        [hours, minutes, seconds] => {
            let hours = hours.parse::<u64>().ok()?;
            let minutes = minutes.parse::<u64>().ok()?;
            let (seconds, millis) = parse_seconds_fraction(seconds)?;
            Some(
                Duration::from_secs(hours * 3600 + minutes * 60 + seconds)
                    + Duration::from_millis(millis),
            )
        }
        _ => None,
    }
}

fn parse_seconds_fraction(token: &str) -> Option<(u64, u64)> {
    let trimmed = token.trim();

    let (seconds_part, fraction_part) = match trimmed.split_once(['.', ',']) {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (trimmed, None),
    };

    let seconds = seconds_part.parse::<u64>().ok()?;

    let millis = match fraction_part {
        Some(fraction) => {
            let digits: String = fraction
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .take(3)
                .collect();
            if digits.is_empty() {
                0
            } else {
                let value = digits.parse::<u64>().ok()?;
                match digits.len() {
                    1 => value * 100,
                    2 => value * 10,
                    _ => value,
                }
            }
        }
        None => 0,
    };

    Some((seconds, millis))
}

fn strip_markup(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut inside_tag = false;

    for ch in raw.chars() {
        match ch {
            '<' => inside_tag = true,
            '>' => inside_tag = false,
            _ if !inside_tag => output.push(ch),
            _ => {}
        }
    }

    output
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_lines_with_centiseconds() {
        let parsed = parse_synced_lyrics("[00:01.50]Line one\n[00:10.05]Line two");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].timestamp, Duration::from_millis(1500));
        assert_eq!(parsed[0].text, "Line one");
        assert_eq!(parsed[1].timestamp, Duration::from_millis(10050));
        assert_eq!(parsed[1].text, "Line two");
    }

    #[test]
    fn parses_vtt_cues_when_no_lrc_markers_exist() {
        let raw = "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nFirst line\n\n00:00:04.500 --> 00:00:06.000\nSecond line\n";
        let parsed = parse_synced_lyrics(raw);

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].timestamp, Duration::from_millis(1000));
        assert_eq!(parsed[0].text, "First line");
        assert_eq!(parsed[1].timestamp, Duration::from_millis(4500));
        assert_eq!(parsed[1].text, "Second line");
    }

    #[test]
    fn finds_active_line_at_or_before_playback_position() {
        let lines = vec![
            SyncedLyricLine {
                timestamp: Duration::from_secs(3),
                text: "A".to_string(),
            },
            SyncedLyricLine {
                timestamp: Duration::from_secs(8),
                text: "B".to_string(),
            },
            SyncedLyricLine {
                timestamp: Duration::from_secs(12),
                text: "C".to_string(),
            },
        ];

        assert_eq!(active_line_index(&lines, Duration::from_secs(2)), None);
        assert_eq!(active_line_index(&lines, Duration::from_secs(3)), Some(0));
        assert_eq!(active_line_index(&lines, Duration::from_secs(10)), Some(1));
        assert_eq!(active_line_index(&lines, Duration::from_secs(30)), Some(2));
    }
}

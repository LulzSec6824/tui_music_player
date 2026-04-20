use std::{fs::File, path::PathBuf, time::Duration};

use anyhow::{Context, Result, anyhow};
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};

#[derive(Clone, Debug)]
pub struct AudioTrack {
    pub path: PathBuf,
    pub duration: Option<Duration>,
}

pub struct AudioEngine {
    _stream: MixerDeviceSink,
    player: Player,
    tracks: Vec<AudioTrack>,
    current_index: usize,
    current_duration: Option<Duration>,
    volume: f32,
}

impl AudioEngine {
    pub fn new(tracks: Vec<AudioTrack>, initial_volume: f32) -> Result<Self> {
        let mut stream = DeviceSinkBuilder::open_default_sink()
            .context("unable to open default audio output stream")?;
        stream.log_on_drop(false);
        let player = Player::connect_new(stream.mixer());
        let volume = clamp_volume(initial_volume);
        player.set_volume(volume);

        Ok(Self {
            _stream: stream,
            player,
            current_index: 0,
            current_duration: tracks.first().and_then(|track| track.duration),
            tracks,
            volume,
        })
    }

    pub fn has_tracks(&self) -> bool {
        !self.tracks.is_empty()
    }

    pub fn play_index(&mut self, index: usize) -> Result<usize> {
        if self.tracks.is_empty() {
            return Err(anyhow!("cannot play from an empty playlist"));
        }
        if index >= self.tracks.len() {
            return Err(anyhow!(
                "track index out of bounds: {index} >= {}",
                self.tracks.len()
            ));
        }

        let track = &self.tracks[index];
        let file = File::open(&track.path)
            .with_context(|| format!("unable to open audio file: {}", track.path.display()))?;
        let decoder = Decoder::try_from(file).with_context(|| {
            format!(
                "unsupported or unreadable audio file: {}",
                track.path.display()
            )
        })?;

        self.player.stop();
        self.player.append(decoder);
        self.player.play();
        self.player.set_volume(self.volume);

        self.current_index = index;
        self.current_duration = track.duration;

        Ok(index)
    }

    pub fn toggle_pause(&self) {
        if self.player.is_paused() {
            self.player.play();
        } else {
            self.player.pause();
        }
    }

    #[allow(dead_code)]
    pub fn next(&mut self) -> Result<usize> {
        if self.tracks.is_empty() {
            return Err(anyhow!("cannot advance an empty playlist"));
        }

        let index = (self.current_index + 1) % self.tracks.len();
        self.play_index(index)
    }

    #[allow(dead_code)]
    pub fn previous(&mut self) -> Result<usize> {
        if self.tracks.is_empty() {
            return Err(anyhow!("cannot rewind an empty playlist"));
        }

        let index = if self.current_index == 0 {
            self.tracks.len() - 1
        } else {
            self.current_index - 1
        };

        self.play_index(index)
    }

    pub fn seek_delta_seconds(&self, delta_seconds: i64) -> Result<()> {
        let magnitude = Duration::from_secs(delta_seconds.unsigned_abs());
        let current = self.player.get_pos();

        let mut target = if delta_seconds.is_positive() {
            current.checked_add(magnitude).unwrap_or(Duration::MAX)
        } else {
            current.saturating_sub(magnitude)
        };

        if let Some(duration) = self.current_duration {
            target = target.min(duration);
        }

        self.player
            .try_seek(target)
            .context("seek operation failed")?;
        Ok(())
    }

    pub fn volume_delta(&mut self, delta: f32) -> f32 {
        self.volume = clamp_volume(self.volume + delta);
        self.player.set_volume(self.volume);
        self.volume
    }

    pub fn current_position(&self) -> Duration {
        self.player.get_pos()
    }

    pub fn duration(&self) -> Option<Duration> {
        self.current_duration
    }

    pub fn is_paused(&self) -> bool {
        self.player.is_paused()
    }

    pub fn current_index(&self) -> usize {
        self.current_index
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn is_finished(&self) -> bool {
        !self.player.is_paused() && self.player.empty()
    }
}

fn clamp_volume(value: f32) -> f32 {
    value.clamp(0.0, 2.0)
}

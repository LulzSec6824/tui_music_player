use std::time::Duration;

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    widgets::{BarChart, Block, Borders, Gauge, Paragraph, Wrap},
};

use crate::app::App;

pub fn render(frame: &mut Frame, app: &App) {
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(10),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(2),
        ])
        .split(frame.area());

    let spectrum_data: Vec<(&str, u64)> = app
        .latest_bars
        .iter()
        .copied()
        .map(|value| ("", value))
        .collect();

    let spectrum = BarChart::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Frequency Spectrum "),
        )
        .bar_width(1)
        .bar_gap(0)
        .max(100)
        .bar_style(Style::default().fg(Color::Cyan))
        .value_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .data(spectrum_data.as_slice());
    frame.render_widget(spectrum, sections[0]);

    let title = app
        .current_track()
        .map(|track| track.title.to_uppercase())
        .unwrap_or_else(|| "NO TRACK LOADED".to_string());

    let title_widget = Paragraph::new(title)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Now Playing "),
        )
        .alignment(Alignment::Center)
        .style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_widget(title_widget, sections[1]);

    let elapsed = format_duration(Some(app.current_position));
    let total = format_duration(app.current_duration);
    let progress = Gauge::default()
        .block(Block::default().borders(Borders::ALL).title(" Playback "))
        .ratio(app.progress_ratio())
        .label(format!("{elapsed} / {total}"));
    frame.render_widget(progress, sections[2]);

    let status = if app.is_paused { "PAUSED" } else { "PLAYING" };
    let track_number = if app.tracks.is_empty() {
        0
    } else {
        app.current_index.saturating_add(1)
    };

    let status_line = format!(
        "Status: {status} | Track: {track_number}/{} | Volume: {:.0}%",
        app.tracks.len(),
        app.volume * 100.0
    );

    let status_widget = Paragraph::new(status_line)
        .block(Block::default().borders(Borders::ALL).title(" Status "))
        .alignment(Alignment::Left);
    frame.render_widget(status_widget, sections[3]);

    let message_widget = Paragraph::new(app.message.as_str())
        .block(Block::default().borders(Borders::ALL).title(" Message "))
        .alignment(Alignment::Left)
        .wrap(Wrap { trim: true });
    frame.render_widget(message_widget, sections[4]);

    let controls = format!(
        "Left/Right: seek -/+{}s | Up/Down: volume +/-{}% | Space: play/pause | n: next | p: previous | q or Ctrl+C: quit",
        app.seek_step_seconds(),
        app.volume_step_percent()
    );

    let help_widget = Paragraph::new(controls)
        .block(Block::default().borders(Borders::ALL).title(" Controls "))
        .alignment(Alignment::Left)
        .wrap(Wrap { trim: true })
        .style(Style::default().fg(Color::Gray));
    frame.render_widget(help_widget, sections[5]);
}

fn format_duration(duration: Option<Duration>) -> String {
    let Some(duration) = duration else {
        return "--:--".to_string();
    };

    let total_seconds = duration.as_secs();
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}

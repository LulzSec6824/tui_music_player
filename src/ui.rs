use std::time::Duration;

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{BarChart, Block, Borders, Gauge, Paragraph},
};

use crate::app::App;

const SPECTRUM_PERCENT: u16 = 65;
const SPECTRUM_MIN_HEIGHT: u16 = 8;
const FOOTER_ROWS: usize = 5;
const FOOTER_ROW_HEIGHT: u16 = 3;

pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }

    let (spectrum_section, footer_sections) = split_layout(area);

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
    frame.render_widget(spectrum, spectrum_section);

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
    frame.render_widget(title_widget, footer_sections[0]);

    let elapsed = format_duration(Some(app.current_position));
    let total = format_duration(app.current_duration);
    let progress = Gauge::default()
        .block(Block::default().borders(Borders::ALL).title(" Playback "))
        .ratio(app.progress_ratio())
        .label(format!("{elapsed} / {total}"));
    frame.render_widget(progress, footer_sections[1]);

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
    frame.render_widget(status_widget, footer_sections[2]);

    let message_widget = Paragraph::new(app.message.as_str())
        .block(Block::default().borders(Borders::ALL).title(" Message "))
        .alignment(Alignment::Left);
    frame.render_widget(message_widget, footer_sections[3]);

    let controls = format!(
        "Left/Right: seek -/+{}s | Up/Down: volume +/-{}% | Space: play/pause | n: next | p: previous | q or Ctrl+C: quit",
        app.seek_step_seconds(),
        app.volume_step_percent()
    );

    let help_widget = Paragraph::new(controls)
        .block(Block::default().borders(Borders::ALL).title(" Controls "))
        .alignment(Alignment::Left)
        .style(Style::default().fg(Color::Gray));
    frame.render_widget(help_widget, footer_sections[4]);
}

fn split_layout(area: Rect) -> (Rect, Vec<Rect>) {
    let minimum_footer_height = (FOOTER_ROW_HEIGHT * FOOTER_ROWS as u16).min(area.height);
    let maximum_footer_height = minimum_footer_height;

    let desired_spectrum = ((u32::from(area.height) * u32::from(SPECTRUM_PERCENT)) / 100) as u16;
    let minimum_spectrum =
        SPECTRUM_MIN_HEIGHT.min(area.height.saturating_sub(minimum_footer_height));

    let mut spectrum_height = desired_spectrum.max(minimum_spectrum);
    if spectrum_height >= area.height {
        spectrum_height = area.height.saturating_sub(minimum_footer_height);
    }

    let mut footer_height = area.height.saturating_sub(spectrum_height);
    footer_height = footer_height.clamp(
        minimum_footer_height.min(area.height),
        maximum_footer_height,
    );
    spectrum_height = area.height.saturating_sub(footer_height);

    let main_sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(spectrum_height),
            Constraint::Length(footer_height),
        ])
        .split(area);

    let footer_sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints(footer_row_constraints(footer_height))
        .split(main_sections[1]);

    (main_sections[0], footer_sections.to_vec())
}

fn footer_row_constraints(footer_height: u16) -> Vec<Constraint> {
    let mut heights = [1u16; FOOTER_ROWS];
    let mut remaining = footer_height.saturating_sub(FOOTER_ROWS as u16);

    for height in &mut heights {
        if remaining == 0 {
            break;
        }

        let add = remaining.min(FOOTER_ROW_HEIGHT.saturating_sub(1));
        *height += add;
        remaining = remaining.saturating_sub(add);
    }

    heights.into_iter().map(Constraint::Length).collect()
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

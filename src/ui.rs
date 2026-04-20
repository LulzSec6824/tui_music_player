use std::time::Duration;

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    symbols::Marker,
    widgets::{
        Axis, Block, Borders, Chart, Dataset, Gauge, GraphType, List, ListItem, ListState,
        Paragraph,
    },
};

use crate::{
    app::{App, PlayerView, UiMode},
    lyrics::LyricsPayload,
};

const SPECTRUM_PERCENT: u16 = 65;
const SPECTRUM_MIN_HEIGHT: u16 = 8;
const FOOTER_ROWS: usize = 4;
const FOOTER_ROW_HEIGHT: u16 = 3;
const SPECTRUM_OVERLAY_DELTA: u64 = 6;
const SPECTRUM_OVERLAY_THRESHOLD: u64 = 72;
const COMPACT_REFERENCE_LEVELS: [u64; 1] = [50];
const FULL_REFERENCE_LEVELS: [u64; 3] = [25, 50, 75];
const SPECTRUM_PALETTE: [Color; 6] = [
    Color::Rgb(255, 99, 71),
    Color::Rgb(255, 196, 61),
    Color::Rgb(105, 187, 107),
    Color::Rgb(72, 149, 239),
    Color::Rgb(66, 194, 193),
    Color::Rgb(255, 140, 66),
];

struct SpectrumChartData {
    main_segments: Vec<(Color, Vec<(f64, f64)>)>,
    overlay_points: Vec<(f64, f64)>,
    reference_lines: Vec<Vec<(f64, f64)>>,
    x_bounds: [f64; 2],
    y_bounds: [f64; 2],
}

pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }

    match app.ui_mode() {
        UiMode::Search => render_search(frame, app),
        UiMode::Player => render_player(frame, app),
    }
}

fn render_search(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(area);

    let input_widget = Paragraph::new(app.search_query().to_string())
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Search Query "),
        )
        .alignment(Alignment::Left)
        .style(Style::default().fg(Color::Yellow));
    frame.render_widget(input_widget, sections[0]);

    let cursor_x = sections[0]
        .x
        .saturating_add(1)
        .saturating_add(app.search_cursor() as u16)
        .min(
            sections[0]
                .x
                .saturating_add(sections[0].width.saturating_sub(2)),
        );
    let cursor_y = sections[0].y.saturating_add(1);
    frame.set_cursor_position((cursor_x, cursor_y));

    let status_widget = Paragraph::new(app.search_status_line())
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Search Status "),
        )
        .alignment(Alignment::Left)
        .style(Style::default().fg(Color::Cyan));
    frame.render_widget(status_widget, sections[1]);

    let now_playing = app
        .current_track()
        .map(|track| {
            let artist = track.artist.as_deref().unwrap_or("Unknown artist");
            let source = track
                .source_url
                .as_deref()
                .unwrap_or("(source unavailable)");
            format!(
                "Current track: {} - {}\nSource: {source}",
                track.title, artist
            )
        })
        .unwrap_or_else(|| "Current track: none".to_string());

    let details = format!("{now_playing}\n\nMessage: {}", app.message);
    let details_widget = Paragraph::new(details)
        .block(Block::default().borders(Borders::ALL).title(" Details "))
        .alignment(Alignment::Left)
        .style(Style::default().fg(Color::White));
    frame.render_widget(details_widget, sections[2]);

    let controls = "Type query | Enter: search | Left/Right/Home/End: cursor | Backspace/Delete: edit | Esc: return to player | q or Ctrl+C: quit";
    let controls_widget = Paragraph::new(controls)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Search Controls "),
        )
        .alignment(Alignment::Left)
        .style(Style::default().fg(Color::Gray));
    frame.render_widget(controls_widget, sections[3]);
}

fn render_player(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let (top_section, footer_sections) = split_layout(area);

    match app.player_view() {
        PlayerView::Spectrum => render_spectrum_panel(frame, app, top_section),
        PlayerView::Lyrics => render_lyrics_panel(frame, app, top_section),
    }

    let title = app
        .current_track()
        .map(|track| {
            let artist = track.artist.as_deref().unwrap_or("Unknown artist");
            format!("{} - {}", track.title, artist)
        })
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

    let playback_state = if app.is_paused { "PAUSED" } else { "PLAYING" };
    let view_label = match app.player_view() {
        PlayerView::Spectrum => "Spectrum",
        PlayerView::Lyrics => "Lyrics",
    };

    let lyric_source = app.lyrics_payload().source_label();
    let status_line = format!(
        "Status: {playback_state} | Volume: {:.0}% | View: {view_label} | Lyrics: {lyric_source}",
        app.volume * 100.0
    );

    let status_widget = Paragraph::new(status_line)
        .block(Block::default().borders(Borders::ALL).title(" Status "))
        .alignment(Alignment::Left);
    frame.render_widget(status_widget, footer_sections[2]);

    let controls = format!(
        "Left/Right: seek -/+{}s | Up/Down: volume +/-{}% | Space: play/pause | c/C: toggle spectrum/lyrics | s or /: search panel | q or Ctrl+C: quit",
        app.seek_step_seconds(),
        app.volume_step_percent()
    );

    let controls_widget = Paragraph::new(controls)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Player Controls "),
        )
        .alignment(Alignment::Left)
        .style(Style::default().fg(Color::Gray));
    frame.render_widget(controls_widget, footer_sections[3]);
}

fn render_spectrum_panel(frame: &mut Frame, app: &App, area: Rect) {
    let spectrum_data = build_spectrum_chart_data(app, area);
    let spectrum = spectrum_chart_widget(&spectrum_data);
    frame.render_widget(spectrum, area);
}

fn render_lyrics_panel(frame: &mut Frame, app: &App, area: Rect) {
    match app.lyrics_payload() {
        LyricsPayload::Synced { lines, .. } => {
            if lines.is_empty() {
                let empty = Paragraph::new("No synced lyrics found")
                    .block(Block::default().borders(Borders::ALL).title(" Lyrics "))
                    .alignment(Alignment::Center);
                frame.render_widget(empty, area);
                return;
            }

            let items: Vec<ListItem> = lines
                .iter()
                .map(|line| {
                    let ts = format_duration(Some(line.timestamp));
                    ListItem::new(format!("[{ts}] {}", line.text))
                })
                .collect();

            let list = List::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Lyrics (Synced) "),
                )
                .highlight_style(
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol(">> ");

            let mut state = ListState::default();
            state.select(app.active_synced_lyric_index());
            frame.render_stateful_widget(list, area, &mut state);
        }
        LyricsPayload::Plain { .. } => {
            let lines = app.plain_lyrics().unwrap_or(&[]);
            let content = if lines.is_empty() {
                "No plain lyrics found".to_string()
            } else {
                lines.join("\n")
            };

            let plain = Paragraph::new(content)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Lyrics (Plain) "),
                )
                .alignment(Alignment::Left);
            frame.render_widget(plain, area);
        }
        LyricsPayload::Missing => {
            let missing = Paragraph::new("Lyrics unavailable for this track")
                .block(Block::default().borders(Borders::ALL).title(" Lyrics "))
                .alignment(Alignment::Center)
                .style(Style::default().fg(Color::DarkGray));
            frame.render_widget(missing, area);
        }
    }
}

fn spectrum_chart_widget<'a>(chart_data: &'a SpectrumChartData) -> Chart<'a> {
    let mut datasets: Vec<Dataset<'a>> = Vec::new();

    for line in &chart_data.reference_lines {
        datasets.push(
            Dataset::default()
                .graph_type(GraphType::Line)
                .marker(Marker::Braille)
                .style(Style::default().fg(Color::DarkGray))
                .data(line.as_slice()),
        );
    }

    for (color, points) in &chart_data.main_segments {
        datasets.push(
            Dataset::default()
                .graph_type(GraphType::Line)
                .marker(Marker::Braille)
                .style(Style::default().fg(*color).add_modifier(Modifier::BOLD))
                .data(points.as_slice()),
        );
    }

    if !chart_data.overlay_points.is_empty() {
        datasets.push(
            Dataset::default()
                .graph_type(GraphType::Scatter)
                .marker(Marker::Dot)
                .style(
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )
                .data(chart_data.overlay_points.as_slice()),
        );
    }

    Chart::new(datasets)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Frequency Spectrum "),
        )
        .x_axis(
            Axis::default()
                .bounds(chart_data.x_bounds)
                .style(Style::default().fg(Color::Gray)),
        )
        .y_axis(
            Axis::default()
                .bounds(chart_data.y_bounds)
                .style(Style::default().fg(Color::Gray)),
        )
}

fn build_spectrum_chart_data(app: &App, area: Rect) -> SpectrumChartData {
    let source_bins = app.visual_bars.len().max(1);
    let target_bins = chart_bin_count(source_bins, area.width);

    let smoothed = if app.visual_bars.is_empty() {
        vec![0]
    } else {
        downsample_bins(&app.visual_bars, target_bins)
    };

    let peak_source = if app.peak_hold_bars.len() == app.visual_bars.len() {
        app.peak_hold_bars.as_slice()
    } else {
        app.visual_bars.as_slice()
    };

    let peaks = if peak_source.is_empty() {
        vec![0]
    } else {
        downsample_bins(peak_source, smoothed.len().max(1))
    };

    let points = bins_to_points(&smoothed);
    let (x_bounds, y_bounds) = chart_bounds(points.len());
    let reference_lines = build_reference_lines(reference_levels(area.width), x_bounds);

    SpectrumChartData {
        main_segments: build_main_segments(&points),
        overlay_points: build_overlay_points(&smoothed, &peaks),
        reference_lines,
        x_bounds,
        y_bounds,
    }
}

fn palette(index: usize) -> Color {
    SPECTRUM_PALETTE[index % SPECTRUM_PALETTE.len()]
}

fn chart_bin_count(bin_count: usize, width: u16) -> usize {
    let plotting_width = width.saturating_sub(6).max(1);
    usize::from(plotting_width).min(bin_count.max(1))
}

fn downsample_bins(values: &[u64], target_len: usize) -> Vec<u64> {
    let target_len = target_len.max(1);
    if values.len() <= target_len {
        return values.to_vec();
    }

    let mut output = Vec::with_capacity(target_len);
    for bucket in 0..target_len {
        let start = bucket * values.len() / target_len;
        let mut end = (bucket + 1) * values.len() / target_len;
        end = end.max(start + 1).min(values.len());

        let bucket_max = values[start..end].iter().copied().max().unwrap_or(0);
        output.push(bucket_max);
    }

    output
}

fn bins_to_points(values: &[u64]) -> Vec<(f64, f64)> {
    if values.is_empty() {
        return vec![(0.0, 0.0)];
    }

    values
        .iter()
        .enumerate()
        .map(|(index, value)| (index as f64, (*value).min(100) as f64))
        .collect()
}

fn chart_bounds(bin_count: usize) -> ([f64; 2], [f64; 2]) {
    let x_max = bin_count.saturating_sub(1) as f64;
    ([0.0, x_max.max(1.0)], [0.0, 100.0])
}

fn build_main_segments(points: &[(f64, f64)]) -> Vec<(Color, Vec<(f64, f64)>)> {
    if points.is_empty() {
        return vec![(palette(0), vec![(0.0, 0.0)])];
    }

    let desired_groups = (SPECTRUM_PALETTE.len() * 2).max(1);
    let group_width = (points.len() / desired_groups).max(2);

    let mut output = Vec::new();
    let mut start = 0usize;
    let mut group_index = 0usize;

    while start < points.len() {
        let end = (start + group_width).min(points.len());
        let mut segment = Vec::with_capacity(end.saturating_sub(start) + usize::from(start > 0));

        if start > 0 {
            segment.push(points[start - 1]);
        }
        segment.extend_from_slice(&points[start..end]);

        output.push((palette(group_index), segment));
        start = end;
        group_index += 1;
    }

    output
}

fn build_overlay_points(smoothed: &[u64], peaks: &[u64]) -> Vec<(f64, f64)> {
    let len = smoothed.len().min(peaks.len());
    let mut points = Vec::new();

    for index in 0..len {
        let value = smoothed[index].min(100);
        let peak = peaks[index].min(100);
        let is_transient = peak >= value.saturating_add(SPECTRUM_OVERLAY_DELTA);
        let is_high_energy = value >= SPECTRUM_OVERLAY_THRESHOLD;
        let is_sparse_skip = len > 48 && index % 2 != 0;

        if (is_transient || is_high_energy) && !is_sparse_skip {
            points.push((index as f64, peak as f64));
        }
    }

    points
}

fn reference_levels(width: u16) -> &'static [u64] {
    if width < 34 {
        &[]
    } else if width < 52 {
        &COMPACT_REFERENCE_LEVELS
    } else {
        &FULL_REFERENCE_LEVELS
    }
}

fn build_reference_lines(levels: &[u64], x_bounds: [f64; 2]) -> Vec<Vec<(f64, f64)>> {
    levels
        .iter()
        .map(|level| {
            let y = (*level).min(100) as f64;
            vec![(x_bounds[0], y), (x_bounds[1], y)]
        })
        .collect()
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
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;

    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

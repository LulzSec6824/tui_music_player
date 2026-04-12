mod app;
mod audio;
mod spectrum;
mod ui;

use std::{
    env, io,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use crossterm::{
    event::{self, Event, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};

use crate::app::App;

const TICK_RATE: Duration = Duration::from_millis(33);

type AppTerminal = Terminal<CrosstermBackend<io::Stdout>>;

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let music_dir = parse_music_directory()?;
    let mut app = App::new(&music_dir, TICK_RATE)
        .with_context(|| format!("failed to initialize app from {}", music_dir.display()))?;

    let mut terminal = init_terminal().context("failed to initialize terminal")?;

    let run_result = run_loop(&mut terminal, &mut app);
    let restore_result = restore_terminal(&mut terminal);

    run_result.and(restore_result)
}

fn parse_music_directory() -> Result<PathBuf> {
    let directory = match env::args_os().nth(1) {
        Some(path) => PathBuf::from(path),
        None => env::current_dir().context(
            "failed to resolve current directory; pass one explicitly: cargo run -- <music_directory>",
        )?,
    };

    if !directory.exists() {
        return Err(anyhow!("directory does not exist: {}", directory.display()));
    }
    if !directory.is_dir() {
        return Err(anyhow!("path is not a directory: {}", directory.display()));
    }

    Ok(directory)
}

fn init_terminal() -> Result<AppTerminal> {
    enable_raw_mode().context("failed to enable raw mode")?;

    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).context("failed to enter alternate screen")?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("failed to create terminal backend")?;
    terminal.clear().context("failed to clear terminal")?;

    Ok(terminal)
}

fn restore_terminal(terminal: &mut AppTerminal) -> Result<()> {
    disable_raw_mode().context("failed to disable raw mode")?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)
        .context("failed to leave alternate screen")?;
    terminal.show_cursor().context("failed to show cursor")?;

    Ok(())
}

fn run_loop(terminal: &mut AppTerminal, app: &mut App) -> Result<()> {
    let mut last_tick = Instant::now();

    while !app.should_quit {
        terminal
            .draw(|frame| ui::render(frame, app))
            .context("failed to draw frame")?;

        let timeout = app.tick_rate.saturating_sub(last_tick.elapsed());
        if event::poll(timeout).context("failed while polling input events")? {
            if let Event::Key(key_event) = event::read().context("failed while reading event")? {
                if key_event.kind == KeyEventKind::Press {
                    app.handle_key(key_event);
                }
            }
        }

        if last_tick.elapsed() >= app.tick_rate {
            app.tick();
            last_tick = Instant::now();
        }
    }

    Ok(())
}

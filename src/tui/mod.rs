//! ratatui terminal UI: ncdu-style drill-down, one folder level at a time.

pub mod app;
pub mod svg;
pub mod ui;

use std::panic;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event};

use app::App;

/// How long to wait for a key before redrawing; also sets the spinner and progress refresh rate.
const POLL: Duration = Duration::from_millis(50);

/// Command line settings for [`run`].
pub struct Settings {
    /// Folders that scans and rescans read at the same time.
    pub threads: usize,
    /// Largest items kept in an HTML report.
    pub max_nodes: usize,
    /// Scans do not enter folders on another file system.
    pub one_file_system: bool,
}

/// Run the TUI: scan `root` (made absolute by the caller), let the user browse.
/// Exports (`s`, `e`) go to `out_dir`.
///
/// Returns a message to print on stderr after the terminal is restored, if any
/// (for example "Scan cancelled."). A first scan that fails is an error.
pub fn run(root: PathBuf, out_dir: PathBuf, settings: Settings) -> std::io::Result<Option<String>> {
    let mut app = App::new(root, out_dir);
    app.threads = settings.threads;
    app.max_nodes = settings.max_nodes;
    app.one_file_system = settings.one_file_system;
    // try_init also installs a panic hook that restores the terminal before the panic message.
    let mut terminal = match ratatui::try_init() {
        Ok(t) => t,
        Err(e) => {
            // Raw mode may already be on when entering the alternate screen fails.
            ratatui::restore();
            return Err(e);
        }
    };
    ignore_worker_panics();
    app.start_scan();
    let outcome = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    // Stops a scan that is still running; harmless when it is done.
    app.request_quit();
    // Without a message the prompt looks dead, and Ctrl+C would cut the delete short.
    if let Some(text) = app.pending_work() {
        eprintln!("{text}");
    }
    for problem in app.finish() {
        eprintln!("rdirstat: {problem}");
    }
    outcome?;
    match app.take_exit_error() {
        Some(e) => Err(std::io::Error::other(e)),
        None => Ok(app.take_exit_message()),
    }
}

/// Run the panic hook only for panics on this thread, the UI thread.
///
/// The app catches worker panics, shows them as errors and keeps running. The hook from
/// `try_init` would still run first: it leaves the alternate screen and raw mode, and the panic
/// text lands on top of the UI.
fn ignore_worker_panics() {
    let ui = thread::current().id();
    let hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if thread::current().id() == ui {
            hook(info);
        }
    }));
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> std::io::Result<()> {
    loop {
        app.pump();
        if app.should_quit() {
            return Ok(());
        }
        terminal.draw(|f| ui::draw(f, app))?;
        if event::poll(POLL)? {
            // Resize needs nothing: the next draw uses the new size.
            if let Event::Key(key) = event::read()? {
                app.handle_key(key);
            }
        }
    }
}

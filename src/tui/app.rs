//! Browser state and key handling.
//!
//! Nothing here touches the real terminal, so tests drive [`App`] with key events and an
//! injected scan result. Background work (scan, HTML export) runs on threads that report back
//! through a channel; [`App::pump`] applies those messages on the UI thread.

use std::cell::Cell;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

use super::{svg, ui};
use crate::delete::{self, Mode};
use crate::export_html::{self, DEFAULT_MAX_NODES};
use crate::model::{Metric, NodeId, Tree};
use crate::open;
use crate::scanner::{self, Progress, ScanError, ScanOptions, ScanResult};

/// Width of the bar column in cells.
pub const BAR_WIDTH: usize = 20;
const PARTIAL: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];

const TOAST_TIME: Duration = Duration::from_secs(5);
const HELP_TIME: Duration = Duration::from_secs(12);

pub const HELP: &str = "\
Enter / →   open folder
Backspace / ←   go up
m   cycle: size on disk → apparent size → file count
s   save SVG screenshot
e   export HTML report
Del   move to Recycle Bin (asks first)
Shift+Del   delete permanently (asks first)
r   rescan
q   quit";

/// Block-character bar `width` cells wide, with 1/8 cell resolution.
pub fn bar(fraction: f64, width: usize) -> String {
    // `clamp` keeps NaN, and NaN casts to 0, so a 0/0 share draws an empty bar.
    let eighths = (fraction.clamp(0.0, 1.0) * (width * 8) as f64).round() as usize;
    let (full, part) = (eighths / 8, eighths % 8);
    let mut s = "█".repeat(full);
    if part > 0 {
        s.push(PARTIAL[part]);
    }
    let pad = width.saturating_sub(full + usize::from(part > 0));
    s.extend(std::iter::repeat_n(' ', pad));
    s
}

/// Local time stamp for export file names.
fn stamp() -> String {
    jiff::ZonedDateTime::now()
        .strftime("%Y%m%d-%H%M%S")
        .to_string()
}

/// Scans `root`. Same shape as [`scanner::scan`], so tests can swap in a fake.
pub type ScanFn =
    Arc<dyn Fn(&Path, ScanOptions<'_>) -> Result<ScanResult, ScanError> + Send + Sync>;
/// Writes the HTML report. Same shape as [`export_html::export_html`].
pub type ExportFn = Arc<dyn Fn(&ScanResult, &Path, usize) -> io::Result<PathBuf> + Send + Sync>;
/// Opens a file in the default app. Same shape as [`open::open_file`].
pub type OpenFn = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;
/// Deletes a file or folder. Same shape as [`delete::delete_path`].
pub type DeleteFn = Arc<dyn Fn(&Path, Mode) -> io::Result<()> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// Short-lived message in the corner of the screen.
#[derive(Debug, Clone)]
pub struct Toast {
    pub title: Option<String>,
    pub text: String,
    pub level: Level,
    pub until: Instant,
}

/// What the scan modal shows.
#[derive(Debug, Clone)]
pub struct ScanView {
    pub root: String,
    pub progress: Option<Progress>,
    pub started: Instant,
    pub cancelling: bool,
}

/// The row under the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selected {
    Up,
    Node(NodeId),
}

/// A delete waiting for the user to confirm it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirm {
    pub id: NodeId,
    /// Already mapped to what this system can do (see [`Mode::effective`]).
    pub mode: Mode,
}

/// Messages from worker threads. Scan messages carry the scan generation, so a late message
/// from an older, cancelled scan cannot overwrite a newer one.
enum Msg {
    Progress(u64, Progress),
    ScanDone(u64, Result<ScanResult, ScanError>),
    Notify(Level, String),
    /// A delete finished. Carries the scan generation its node id belongs to.
    Deleted(u64, NodeId, Mode, io::Result<()>),
}

pub struct App {
    pub root: PathBuf,
    pub out_dir: PathBuf,
    pub metric: Metric,
    pub scanner: ScanFn,
    pub exporter: ExportFn,
    pub opener: OpenFn,
    pub deleter: DeleteFn,
    /// Folders the scanner reads at the same time; passed to every scan and rescan.
    pub threads: usize,

    result: Option<Arc<ScanResult>>,
    current: NodeId,
    /// Children of `current`, sorted by `metric`. The ".." row is not in here.
    rows: Vec<NodeId>,
    /// Index into the displayed rows, ".." included.
    cursor: usize,
    /// First displayed row; the renderer moves it to keep the cursor visible.
    pub(crate) offset: Cell<usize>,
    /// Table rows that fit on screen, for PgUp/PgDn. Set by the renderer.
    pub(crate) page: Cell<usize>,
    /// Last drawn screen size; the SVG screenshot renders at this size.
    pub(crate) screen: Cell<Rect>,

    pub(crate) scan: Option<ScanView>,
    scan_gen: u64,
    cancel: Arc<AtomicBool>,
    /// Folder names from the root down to the folder shown before a rescan.
    restore: Vec<String>,

    confirm: Option<Confirm>,
    /// The node being deleted. One delete at a time keeps the tree update simple.
    deleting: Option<NodeId>,

    toasts: Vec<Toast>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    /// Export and delete threads. Quitting waits for them, so a file is never left
    /// half-written or a folder half-deleted.
    exports: Vec<JoinHandle<()>>,

    quit: bool,
    exit_message: Option<String>,
}

impl App {
    /// New browser for `root` with the real scanner, exporter and opener. No scan runs until
    /// [`App::start_scan`].
    pub fn new(root: PathBuf, out_dir: PathBuf) -> App {
        let (tx, rx) = mpsc::channel();
        App {
            root,
            out_dir,
            metric: Metric::Disk,
            scanner: Arc::new(scanner::scan),
            exporter: Arc::new(export_html::export_html),
            opener: Arc::new(open::open_file),
            deleter: Arc::new(delete::delete_path),
            threads: scanner::default_threads(),
            result: None,
            current: Tree::ROOT,
            rows: Vec::new(),
            cursor: 0,
            offset: Cell::new(0),
            page: Cell::new(10),
            screen: Cell::new(Rect::new(0, 0, 120, 30)),
            scan: None,
            scan_gen: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            restore: Vec::new(),
            confirm: None,
            deleting: None,
            toasts: Vec::new(),
            tx,
            rx,
            exports: Vec::new(),
            quit: false,
            exit_message: None,
        }
    }

    // ---- read access for the renderer -------------------------------------

    pub fn result(&self) -> Option<&ScanResult> {
        self.result.as_deref()
    }

    pub fn current(&self) -> NodeId {
        self.current
    }

    pub fn rows(&self) -> &[NodeId] {
        &self.rows
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn scan_view(&self) -> Option<&ScanView> {
        self.scan.as_ref()
    }

    pub fn confirm(&self) -> Option<Confirm> {
        self.confirm
    }

    pub fn toasts(&self) -> &[Toast] {
        &self.toasts
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Message to print after the terminal is restored.
    pub fn take_exit_message(&mut self) -> Option<String> {
        self.exit_message.take()
    }

    /// True when a ".." row leads to the parent.
    pub fn has_up_row(&self) -> bool {
        self.result.is_some() && self.current != Tree::ROOT
    }

    /// Displayed rows, ".." included.
    pub fn row_count(&self) -> usize {
        self.rows.len() + usize::from(self.has_up_row())
    }

    pub fn selected(&self) -> Option<Selected> {
        if self.row_count() == 0 {
            return None;
        }
        if self.has_up_row() {
            if self.cursor == 0 {
                return Some(Selected::Up);
            }
            return Some(Selected::Node(self.rows[self.cursor - 1]));
        }
        Some(Selected::Node(self.rows[self.cursor]))
    }

    // ---- scan results -----------------------------------------------------

    /// Show `result`, in the folder saved by the last rescan if it still exists.
    pub fn set_result(&mut self, result: ScanResult) {
        self.current = find(&result.tree, &self.restore);
        self.result = Some(Arc::new(result));
        self.refresh(None);
    }

    /// Rebuild the rows for the current folder; put the cursor on `select` if it is listed.
    fn refresh(&mut self, select: Option<NodeId>) {
        let Some(result) = &self.result else { return };
        self.rows = result.tree.sorted_children(self.current, self.metric);
        let up = usize::from(self.has_up_row());
        self.cursor = match select.and_then(|s| self.rows.iter().position(|&c| c == s)) {
            Some(i) => i + up,
            None if !self.rows.is_empty() => up,
            None => 0,
        };
        self.offset.set(0);
    }

    // ---- keys -------------------------------------------------------------

    pub fn handle_key(&mut self, key: KeyEvent) {
        // Windows reports key releases too; acting on them would double every key press.
        if key.kind != KeyEventKind::Press {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.request_quit();
            return;
        }
        if self.scan.is_some() {
            match key.code {
                KeyCode::Esc => self.cancel_scan(),
                KeyCode::Char('q') => self.request_quit(),
                _ => {}
            }
            return;
        }
        if let Some(confirm) = self.confirm.take() {
            // Permanent delete needs Shift+Y, so a stray 'y' cannot destroy anything.
            let yes = match confirm.mode {
                Mode::Recycle => matches!(key.code, KeyCode::Char('y' | 'Y')),
                Mode::Permanent => key.code == KeyCode::Char('Y'),
            };
            if yes {
                self.start_delete(confirm);
            }
            return;
        }
        let page = self.page.get().max(1) as isize;
        match key.code {
            KeyCode::Up => self.move_cursor(-1),
            KeyCode::Down => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-page),
            KeyCode::PageDown => self.move_cursor(page),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.row_count().saturating_sub(1),
            KeyCode::Enter | KeyCode::Right => self.open_selected(),
            KeyCode::Backspace | KeyCode::Left => self.go_up(),
            KeyCode::Char('m') => self.cycle_metric(),
            KeyCode::Char('s') => self.screenshot(),
            KeyCode::Char('e') => self.export(),
            KeyCode::Char('r') => self.rescan(),
            KeyCode::Delete if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.ask_delete(Mode::Permanent)
            }
            KeyCode::Delete => self.ask_delete(Mode::Recycle),
            KeyCode::Char('?') => self.help(),
            KeyCode::Char('q') => self.request_quit(),
            _ => {}
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let last = self.row_count().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    fn open_selected(&mut self) {
        let Some(result) = &self.result else { return };
        match self.selected() {
            Some(Selected::Up) => self.go_up(),
            Some(Selected::Node(id)) if result.tree.get(id).is_dir => {
                self.current = id;
                self.refresh(None);
            }
            _ => {}
        }
    }

    fn go_up(&mut self) {
        let Some(result) = &self.result else { return };
        if let Some(parent) = result.tree.get(self.current).parent {
            let came_from = self.current;
            self.current = parent;
            self.refresh(Some(came_from));
        }
    }

    fn cycle_metric(&mut self) {
        let keep = match self.selected() {
            Some(Selected::Node(id)) => Some(id),
            _ => None,
        };
        self.metric = self.metric.next();
        self.refresh(keep);
    }

    fn help(&mut self) {
        self.toasts.push(Toast {
            title: Some("Keys".into()),
            text: HELP.into(),
            level: Level::Info,
            until: Instant::now() + HELP_TIME,
        });
    }

    pub fn notify(&mut self, level: Level, text: impl Into<String>) {
        self.toasts.push(Toast {
            title: None,
            text: text.into(),
            level,
            until: Instant::now() + TOAST_TIME,
        });
    }

    /// Quit, and stop any running scan.
    pub fn request_quit(&mut self) {
        if self.result.is_none() && self.scan.is_some() && self.exit_message.is_none() {
            self.exit_message = Some("Scan cancelled.".into());
        }
        self.quit = true;
        self.cancel.store(true, Ordering::Relaxed);
    }

    // ---- delete -----------------------------------------------------------

    /// Show the confirm dialog for the row under the cursor.
    fn ask_delete(&mut self, mode: Mode) {
        let Some(Selected::Node(id)) = self.selected() else {
            return;
        };
        if self.deleting.is_some() {
            self.notify(Level::Warning, "A delete is still running.");
            return;
        }
        self.confirm = Some(Confirm {
            id,
            mode: mode.effective(),
        });
    }

    /// Delete on a thread: a large folder can take minutes, and the Recycle Bin may show a
    /// Windows dialog.
    fn start_delete(&mut self, confirm: Confirm) {
        let Some(result) = &self.result else { return };
        let path = result.tree.path(confirm.id);
        let verb = match confirm.mode {
            Mode::Recycle => "Moving to Recycle Bin",
            Mode::Permanent => "Deleting",
        };
        self.notify(Level::Info, format!("{verb}: {}…", path.display()));
        self.deleting = Some(confirm.id);
        let (deleter, tx, generation) = (Arc::clone(&self.deleter), self.tx.clone(), self.scan_gen);
        self.exports.push(thread::spawn(move || {
            let res = panic::catch_unwind(AssertUnwindSafe(|| deleter(&path, confirm.mode)))
                .unwrap_or_else(|_| Err(io::Error::other("the delete crashed")));
            let _ = tx.send(Msg::Deleted(generation, confirm.id, confirm.mode, res));
        }));
    }

    /// Apply a finished delete: take the node out of the tree, so no rescan is needed.
    fn delete_done(&mut self, generation: u64, id: NodeId, mode: Mode, res: io::Result<()>) {
        self.deleting = None;
        let Some(result) = &self.result else { return };
        // A rescan finished after the delete started: the ids belong to an older tree, and
        // the new scan already shows the disk as it is.
        let current_tree = generation == self.scan_gen && self.scan.is_none();
        let (path, is_dir) = if current_tree {
            let tree = &result.tree;
            (tree.path(id).display().to_string(), tree.get(id).is_dir)
        } else {
            ("item".to_string(), false)
        };
        if let Err(e) = res {
            let mut text = format!("Cannot delete {path}: {e}");
            if is_dir && mode == Mode::Permanent {
                text.push_str("\nPart of the folder may be gone. Press r to rescan.");
            }
            self.notify(Level::Error, text);
            return;
        }
        let done = match mode {
            Mode::Recycle => "Moved to Recycle Bin",
            Mode::Permanent => "Deleted",
        };
        self.notify(Level::Info, format!("{done}: {path}"));
        if !current_tree {
            return;
        }

        let selected = match self.selected() {
            Some(Selected::Node(s)) if s != id => Some(s),
            _ => None,
        };
        let old_cursor = self.cursor;
        // Arc::make_mut copies the tree only if an export thread still holds it.
        let Some(result) = &mut self.result else {
            return;
        };
        let tree = &mut Arc::make_mut(result).tree;
        let inside = tree.is_within(self.current, id);
        let parent = tree.get(id).parent;
        tree.remove(id);
        if inside {
            // The folder on screen is gone; show the folder that held the deleted item.
            self.current = parent.unwrap_or(Tree::ROOT);
            self.refresh(None);
        } else if selected.is_some() {
            self.refresh(selected);
        } else {
            // The deleted row was under the cursor: keep the cursor at the same place.
            self.refresh(None);
            self.cursor = old_cursor.min(self.row_count().saturating_sub(1));
        }
    }

    // ---- exports ----------------------------------------------------------

    /// Save the screen as SVG. Draws again into an off-screen buffer at the last screen size,
    /// so the key handler needs no access to the real terminal.
    fn screenshot(&mut self) {
        let area = self.screen.get();
        let svg = match Terminal::new(TestBackend::new(area.width, area.height)) {
            Ok(mut term) => {
                let _ = term.draw(|f| ui::draw(f, self));
                svg::buffer_to_svg(term.backend().buffer())
            }
            Err(never) => match never {},
        };
        let path = self.out_dir.join(format!("rdirstat-{}.svg", stamp()));
        match std::fs::write(&path, svg) {
            Ok(()) => self.notify(Level::Info, format!("Saved {}", path.display())),
            Err(e) => self.notify(Level::Error, format!("Cannot save {}: {e}", path.display())),
        }
    }

    /// Write the HTML report of the whole scan on a thread (it can take seconds for a drive),
    /// then open it.
    fn export(&mut self) {
        let Some(result) = self.result.clone() else {
            return;
        };
        let out = self.out_dir.join(format!("rdirstat-{}.html", stamp()));
        self.notify(Level::Info, "Writing HTML report…");
        let (exporter, opener, tx) = (
            Arc::clone(&self.exporter),
            Arc::clone(&self.opener),
            self.tx.clone(),
        );
        self.exports.push(thread::spawn(move || {
            let path = match exporter(&result, &out, DEFAULT_MAX_NODES) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(Msg::Notify(Level::Error, format!("Export failed: {e}")));
                    return;
                }
            };
            let _ = tx.send(Msg::Notify(
                Level::Info,
                format!("Saved {}", path.display()),
            ));
            if let Err(e) = opener(&path) {
                let _ = tx.send(Msg::Notify(
                    Level::Warning,
                    format!("Cannot open report: {e}"),
                ));
            }
        }));
    }

    /// Wait for running exports, so quitting never leaves a half-written report.
    pub fn wait_exports(&mut self) {
        for h in self.exports.drain(..) {
            let _ = h.join();
        }
    }

    // ---- scanning ---------------------------------------------------------

    /// Scan `root` on a thread and show the progress modal.
    pub fn start_scan(&mut self) {
        self.scan_gen += 1;
        let generation = self.scan_gen;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.scan = Some(ScanView {
            root: self.root.display().to_string(),
            progress: None,
            started: Instant::now(),
            cancelling: false,
        });
        let (cancel, scanner, root, tx, threads) = (
            Arc::clone(&self.cancel),
            Arc::clone(&self.scanner),
            self.root.clone(),
            self.tx.clone(),
            self.threads,
        );
        thread::spawn(move || {
            let progress_tx = tx.clone();
            let run = || {
                let opts = ScanOptions {
                    on_progress: Some(Box::new(move |p: &Progress| {
                        let _ = progress_tx.send(Msg::Progress(generation, p.clone()));
                    })),
                    cancel: Some(&cancel),
                    threads,
                    ..ScanOptions::default()
                };
                scanner(&root, opts)
            };
            // Without this, a scanner panic would leave the modal up forever.
            let result = panic::catch_unwind(AssertUnwindSafe(run))
                .unwrap_or_else(|_| Err(ScanError::Io(io::Error::other("the scanner crashed"))));
            let _ = tx.send(Msg::ScanDone(generation, result));
        });
    }

    fn cancel_scan(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(view) = &mut self.scan {
            view.cancelling = true;
        }
    }

    fn rescan(&mut self) {
        let Some(result) = &self.result else { return };
        let tree = &result.tree;
        let mut names = Vec::new();
        let mut id = self.current;
        while let Some(parent) = tree.get(id).parent {
            names.push(tree.get(id).name.to_string());
            id = parent;
        }
        names.reverse();
        self.restore = names;
        self.start_scan();
    }

    /// Apply messages from worker threads and drop expired toasts. Call once per frame.
    pub fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Progress(g, p) if g == self.scan_gen => {
                    if let Some(view) = &mut self.scan {
                        view.progress = Some(p);
                    }
                }
                Msg::Progress(..) => {}
                Msg::ScanDone(g, result) if g == self.scan_gen => self.scan_done(result),
                Msg::ScanDone(..) => {}
                Msg::Notify(level, text) => self.notify(level, text),
                Msg::Deleted(g, id, mode, res) => self.delete_done(g, id, mode, res),
            }
        }
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
    }

    fn scan_done(&mut self, result: Result<ScanResult, ScanError>) {
        self.scan = None;
        match result {
            Ok(r) => self.set_result(r),
            Err(ScanError::Cancelled) if self.result.is_none() => {
                self.exit_message = Some("Scan cancelled.".into());
                self.quit = true;
            }
            Err(ScanError::Cancelled) => {
                self.notify(Level::Info, "Rescan cancelled; showing previous results.");
            }
            Err(e) => {
                self.exit_message = Some(format!("Cannot scan {}: {e}", self.root.display()));
                self.quit = true;
            }
        }
    }
}

/// Walk `names` down from the root; stop at the deepest folder that still exists.
fn find(tree: &Tree, names: &[String]) -> NodeId {
    let mut id = Tree::ROOT;
    for name in names {
        match tree.find_child_dir(id, name) {
            Some(next) => id = next,
            None => break,
        }
    }
    id
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::model::Node;
    use crate::testutil::sample_tree;

    // Going through `impl Fn` bounds lets closures infer the higher-ranked signatures that
    // `Arc::new(closure)` alone cannot.
    fn scan_fn(
        f: impl Fn(&Path, ScanOptions<'_>) -> Result<ScanResult, ScanError> + Send + Sync + 'static,
    ) -> ScanFn {
        Arc::new(f)
    }

    fn export_fn(
        f: impl Fn(&ScanResult, &Path, usize) -> io::Result<PathBuf> + Send + Sync + 'static,
    ) -> ExportFn {
        Arc::new(f)
    }

    fn open_fn(f: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static) -> OpenFn {
        Arc::new(f)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::from(code));
    }

    fn app_with(result: ScanResult, out_dir: &Path) -> App {
        let mut app = App::new(PathBuf::from("/data/root"), out_dir.to_path_buf());
        // Fail loudly if a test ever reaches the real scanner, exporter or opener.
        app.scanner = scan_fn(|_, _| panic!("real scanner called in a test"));
        app.exporter = export_fn(|_, _, _| panic!("real exporter called in a test"));
        app.opener = open_fn(|_| panic!("real opener called in a test"));
        app.deleter = Arc::new(|_: &Path, _| panic!("real deleter called in a test"));
        app.set_result(result);
        app
    }

    fn name(app: &App, id: NodeId) -> String {
        app.result().unwrap().tree.get(id).name.to_string()
    }

    fn selected_name(app: &App) -> String {
        match app.selected() {
            Some(Selected::Node(id)) => name(app, id),
            other => panic!("expected a node row, got {other:?}"),
        }
    }

    /// Pump until no scan is running, or fail after a few seconds.
    fn wait_scan(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.pump();
            if app.scan_view().is_none() {
                return;
            }
            assert!(Instant::now() < deadline, "scan did not finish");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn toast_texts(app: &App) -> Vec<String> {
        app.toasts().iter().map(|t| t.text.clone()).collect()
    }

    /// Records each delete call and answers with `fail` (an error message) or success.
    fn recording_deleter(
        app: &mut App,
        fail: Option<&'static str>,
    ) -> Arc<Mutex<Vec<(PathBuf, Mode)>>> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let rec = Arc::clone(&calls);
        app.deleter = Arc::new(move |p: &Path, m| {
            rec.lock().unwrap().push((p.to_path_buf(), m));
            match fail {
                Some(msg) => Err(io::Error::other(msg)),
                None => Ok(()),
            }
        });
        calls
    }

    fn wait_delete(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.deleting.is_some() {
            app.pump();
            assert!(Instant::now() < deadline, "delete did not finish");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn shift(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    #[test]
    fn delete_asks_and_cancel_does_nothing() {
        let mut app = app_with(sample_tree(), Path::new("."));
        let calls = recording_deleter(&mut app, None);
        press(&mut app, KeyCode::Delete);
        let c = app.confirm().expect("confirm dialog");
        assert_eq!(c.mode, Mode::Recycle.effective());
        press(&mut app, KeyCode::Char('n'));
        assert!(app.confirm().is_none());
        // Navigation keys are swallowed by the dialog too.
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Down);
        assert!(app.confirm().is_none());
        assert_eq!(app.cursor(), 0);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn delete_file_updates_tree_without_rescan() {
        let mut app = app_with(sample_tree(), Path::new("."));
        let calls = recording_deleter(&mut app, None);
        // Root rows by disk size: many, big, top.dat, empty.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(selected_name(&app), "top.dat");
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Char('y'));
        wait_delete(&mut app);

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].0.ends_with("top.dat"));
        assert_eq!(calls[0].1, Mode::Recycle.effective());
        let tree = &app.result().unwrap().tree;
        assert_eq!(tree.get(Tree::ROOT).files, 12);
        assert_eq!(app.row_count(), 3);
        // The cursor stays at the same place, now on the next row.
        assert_eq!(app.cursor(), 2);
        assert_eq!(selected_name(&app), "empty");
        assert!(toast_texts(&app).iter().any(|t| t.contains("top.dat")));
    }

    #[test]
    fn permanent_delete_needs_shift_y() {
        let mut app = app_with(sample_tree(), Path::new("."));
        let calls = recording_deleter(&mut app, None);
        app.handle_key(shift(KeyCode::Delete));
        assert_eq!(app.confirm().unwrap().mode, Mode::Permanent);
        press(&mut app, KeyCode::Char('y'));
        assert!(app.confirm().is_none());
        assert!(calls.lock().unwrap().is_empty());

        app.handle_key(shift(KeyCode::Delete));
        app.handle_key(shift(KeyCode::Char('Y')));
        wait_delete(&mut app);
        assert_eq!(calls.lock().unwrap()[0].1, Mode::Permanent);
        assert!(
            app.result()
                .unwrap()
                .tree
                .find_child_dir(Tree::ROOT, "many")
                .is_none()
        );
    }

    #[test]
    fn failed_delete_keeps_tree() {
        let mut app = app_with(sample_tree(), Path::new("."));
        recording_deleter(&mut app, Some("access denied"));
        app.handle_key(shift(KeyCode::Delete));
        app.handle_key(shift(KeyCode::Char('Y')));
        wait_delete(&mut app);
        assert_eq!(app.result().unwrap().tree.get(Tree::ROOT).files, 13);
        assert_eq!(app.row_count(), 4);
        let texts = toast_texts(&app);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("access denied") && t.contains("rescan")),
            "{texts:?}"
        );
    }

    #[test]
    fn delete_of_open_folder_moves_up() {
        let mut app = app_with(sample_tree(), Path::new("."));
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let g = Arc::clone(&gate);
        // Block the delete until the test has opened the folder being deleted.
        app.deleter = Arc::new(move |_: &Path, _| {
            drop(g.lock().unwrap());
            Ok(())
        });
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Char('y'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(name(&app, app.current()), "many");
        drop(held);
        wait_delete(&mut app);
        assert_eq!(app.current(), Tree::ROOT);
        assert_eq!(app.row_count(), 3);
    }

    #[test]
    fn delete_ignores_dotdot_row() {
        let mut app = app_with(sample_tree(), Path::new("."));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Delete);
        assert!(app.confirm().is_none());
    }

    #[test]
    fn bar_resolution() {
        assert_eq!(bar(0.0, 4), "    ");
        assert_eq!(bar(1.0, 4), "████");
        assert_eq!(bar(2.0, 4), "████");
        assert_eq!(bar(-1.0, 4), "    ");
        assert_eq!(bar(f64::NAN, 4), "    ");
        // 1/32 of 4 cells = one eighth of a cell.
        assert_eq!(bar(1.0 / 32.0, 4), "▏   ");
        // 5/8 of a cell after one full cell.
        assert_eq!(bar(13.0 / 32.0, 4), "█▋  ");
        assert_eq!(bar(0.5, BAR_WIDTH).chars().count(), BAR_WIDTH);
    }

    #[test]
    fn navigate_and_toggle() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        assert_eq!(app.current(), Tree::ROOT);
        assert_eq!(app.row_count(), 4);
        assert!(!app.has_up_row());

        // Count mode: 'many' (10 files) must be first.
        while app.metric != Metric::Count {
            press(&mut app, KeyCode::Char('m'));
        }
        assert_eq!(name(&app, app.rows()[0]), "many");

        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter);
        assert_eq!(name(&app, app.current()), "many");
        assert_eq!(app.row_count(), 11); // '..' + 10 files
        assert_eq!(app.cursor(), 1, "cursor starts on the first item, not '..'");

        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.current(), Tree::ROOT);
        assert_eq!(selected_name(&app), "many");
    }

    #[test]
    fn dotdot_and_arrows() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        // Disk order: many, big, top.dat, empty.
        press(&mut app, KeyCode::Down);
        assert_eq!(selected_name(&app), "big");
        press(&mut app, KeyCode::Right);
        assert_eq!(name(&app, app.current()), "big");
        press(&mut app, KeyCode::Home);
        assert_eq!(app.selected(), Some(Selected::Up));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.current(), Tree::ROOT);
        assert_eq!(selected_name(&app), "big");

        // Files do not open; the cursor stays put.
        press(&mut app, KeyCode::Down);
        assert_eq!(selected_name(&app), "top.dat");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.current(), Tree::ROOT);

        press(&mut app, KeyCode::End);
        assert_eq!(selected_name(&app), "empty");
        press(&mut app, KeyCode::Down);
        assert_eq!(selected_name(&app), "empty");
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.cursor(), 0);

        // An empty folder shows only '..'.
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.row_count(), 1);
        assert_eq!(app.selected(), Some(Selected::Up));
        press(&mut app, KeyCode::Left);
        assert_eq!(selected_name(&app), "empty");
        // Left at the root does nothing.
        press(&mut app, KeyCode::Left);
        assert_eq!(app.current(), Tree::ROOT);
    }

    #[test]
    fn metric_keeps_selection() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Up);
        let before = selected_name(&app);
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('m'));
            assert_eq!(selected_name(&app), before);
        }
        assert_eq!(app.metric, Metric::Disk);
    }

    #[test]
    fn key_release_is_ignored() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        let mut key = KeyEvent::from(KeyCode::Down);
        key.kind = KeyEventKind::Release;
        app.handle_key(key);
        assert_eq!(app.cursor(), 0);
    }

    /// root/a/b/c.txt, used to check that a rescan returns to the same folder.
    fn deep_tree(with_b: bool) -> ScanResult {
        let mut t = Tree::new("/data/root");
        let dir = |n: &str| Node {
            name: n.into(),
            is_dir: true,
            ..Node::default()
        };
        let a = t.add_child(Tree::ROOT, dir("a"));
        if with_b {
            let b = t.add_child(a, dir("b"));
            t.add_child(
                b,
                Node {
                    name: "c.txt".into(),
                    size: 5,
                    files: 1,
                    ..Node::default()
                },
            );
        }
        t.rollup();
        ScanResult {
            tree: t,
            errors: 0,
            elapsed: Duration::from_millis(10),
        }
    }

    #[test]
    fn rescan_returns_to_deepest_existing_folder() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(deep_tree(true), out.path());
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(name(&app, app.current()), "b");

        // Same tree again: back in a/b.
        app.scanner = scan_fn(|_, _| Ok(deep_tree(true)));
        press(&mut app, KeyCode::Char('r'));
        assert!(app.scan_view().is_some());
        wait_scan(&mut app);
        assert_eq!(name(&app, app.current()), "b");
        assert!(app.has_up_row());

        // 'b' is gone: stop in 'a'.
        app.scanner = scan_fn(|_, _| Ok(deep_tree(false)));
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert_eq!(name(&app, app.current()), "a");
    }

    #[test]
    fn scan_progress_reaches_the_modal() {
        let out = tempfile::tempdir().unwrap();
        let mut app = App::new(PathBuf::from("/data/root"), out.path().to_path_buf());
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        app.scanner = scan_fn(move |_, mut opts| {
            let p = Progress {
                files: 7,
                dirs: 2,
                bytes: 100,
                errors: 1,
                current: "/data/root/x".into(),
            };
            (opts.on_progress.as_mut().unwrap())(&p);
            // Hold the scan open until the test has seen the progress.
            let _ = go_rx.lock().unwrap().recv();
            Ok(sample_tree())
        });
        app.start_scan();
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.scan_view().unwrap().progress.is_none() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
            app.pump();
        }
        assert_eq!(app.scan_view().unwrap().progress.as_ref().unwrap().files, 7);
        go_tx.send(()).unwrap();
        wait_scan(&mut app);
        assert_eq!(app.row_count(), 4);
        assert!(!app.should_quit());
    }

    #[test]
    fn scan_and_rescan_pass_thread_count() {
        let out = tempfile::tempdir().unwrap();
        let mut app = App::new(PathBuf::from("/data/root"), out.path().to_path_buf());
        app.threads = 3;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        app.scanner = scan_fn(move |_, opts| {
            log.lock().unwrap().push(opts.threads);
            Ok(sample_tree())
        });
        app.start_scan();
        wait_scan(&mut app);
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert_eq!(*seen.lock().unwrap(), [3, 3]);
    }

    #[test]
    fn cancelled_first_scan_quits() {
        let out = tempfile::tempdir().unwrap();
        let mut app = App::new(PathBuf::from("/data/root"), out.path().to_path_buf());
        app.scanner = scan_fn(|_, opts| {
            // Wait for Esc, the way the real scanner checks between folders.
            let cancel = opts.cancel.unwrap();
            while !cancel.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(1));
            }
            Err(ScanError::Cancelled)
        });
        app.start_scan();
        press(&mut app, KeyCode::Down); // ignored while scanning
        press(&mut app, KeyCode::Esc);
        assert!(app.scan_view().unwrap().cancelling);
        wait_scan(&mut app);
        assert!(app.should_quit());
        assert_eq!(app.take_exit_message().as_deref(), Some("Scan cancelled."));
    }

    #[test]
    fn cancelled_rescan_keeps_results() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        app.scanner = scan_fn(|_, _| Err(ScanError::Cancelled));
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert!(!app.should_quit());
        assert_eq!(app.row_count(), 4);
        assert_eq!(
            toast_texts(&app),
            ["Rescan cancelled; showing previous results."]
        );
    }

    #[test]
    fn scan_error_quits_with_message() {
        let out = tempfile::tempdir().unwrap();
        let mut app = App::new(PathBuf::from("/data/root"), out.path().to_path_buf());
        app.scanner = scan_fn(|_, _| Err(ScanError::Io(io::Error::other("boom"))));
        app.start_scan();
        wait_scan(&mut app);
        assert!(app.should_quit());
        let msg = app.take_exit_message().unwrap();
        assert!(msg.starts_with("Cannot scan "), "{msg}");
        assert!(msg.ends_with(": boom"), "{msg}");
    }

    #[test]
    fn quit_sets_cancel_flag() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        let flag = Arc::clone(&app.cancel);
        press(&mut app, KeyCode::Char('q'));
        assert!(app.should_quit());
        assert!(flag.load(Ordering::Relaxed));
        assert_eq!(app.take_exit_message(), None);
    }

    #[test]
    fn exports_write_files_and_open_report() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        let opened = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let seen = Arc::clone(&opened);
        app.exporter = export_fn(|result, path, max_nodes| {
            assert_eq!(max_nodes, DEFAULT_MAX_NODES);
            // The whole scan, not just the current folder.
            assert_eq!(result.tree.len(), sample_tree().tree.len());
            std::fs::write(path, "<html></html>")?;
            Ok(path.to_path_buf())
        });
        app.opener = open_fn(move |p| {
            seen.lock().unwrap().push(p.to_path_buf());
            Ok(())
        });
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('e'));
        app.wait_exports();
        app.pump();

        let files = |ext: &str| -> Vec<PathBuf> {
            std::fs::read_dir(out.path())
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    let n = p.file_name().unwrap().to_string_lossy();
                    n.starts_with("rdirstat-") && n.ends_with(ext)
                })
                .collect()
        };
        let svgs = files(".svg");
        let htmls = files(".html");
        assert_eq!(svgs.len(), 1);
        assert_eq!(htmls.len(), 1);
        assert_eq!(*opened.lock().unwrap(), htmls);
        let svg = std::fs::read_to_string(&svgs[0]).unwrap();
        assert!(svg.contains("rdirstat") && svg.contains("many/"));
        let texts = toast_texts(&app);
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with("Saved ") && t.ends_with(".svg"))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.starts_with("Saved ") && t.ends_with(".html"))
        );
    }

    #[test]
    fn export_and_open_failures_notify() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        app.exporter = export_fn(|_, _, _| Err(io::Error::other("disk full")));
        press(&mut app, KeyCode::Char('e'));
        app.wait_exports();
        app.pump();
        let err = app
            .toasts()
            .iter()
            .find(|t| t.level == Level::Error)
            .unwrap();
        assert_eq!(err.text, "Export failed: disk full");

        app.exporter = export_fn(|_, p, _| Ok(p.to_path_buf()));
        app.opener = open_fn(|_| Err(io::Error::other("no app")));
        press(&mut app, KeyCode::Char('e'));
        app.wait_exports();
        app.pump();
        let warn = app
            .toasts()
            .iter()
            .find(|t| t.level == Level::Warning)
            .unwrap();
        assert_eq!(warn.text, "Cannot open report: no app");
    }

    #[test]
    fn help_shows_keys() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(sample_tree(), out.path());
        press(&mut app, KeyCode::Char('?'));
        let t = &app.toasts()[0];
        assert_eq!(t.title.as_deref(), Some("Keys"));
        assert!(t.until > Instant::now() + Duration::from_secs(10));
    }
}

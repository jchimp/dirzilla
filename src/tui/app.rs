//! Browser state and key handling.
//!
//! Nothing here touches the real terminal, so tests drive [`App`] with key events and an
//! injected scan result. Background work (scan, HTML export) runs on threads that report back
//! through a channel; [`App::pump`] applies those messages on the UI thread.

use std::any::Any;
use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::OsString;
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
Space   select / unselect
v   show the selection
s   save SVG screenshot
e   export HTML report
Del   move to Recycle Bin (the selection, if any; asks first)
Shift+Del   delete permanently (the selection, if any; asks first)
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

/// Error for a worker that panicked. Keeps the panic text, because the panic hook prints
/// nothing for workers while the UI is up.
fn crashed(what: &str, payload: Box<dyn Any + Send>) -> io::Error {
    let text = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("no details");
    io::Error::other(format!("{what} crashed: {text}"))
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    /// Items to delete. None lies inside another.
    pub targets: Vec<NodeId>,
    /// Already mapped to what this system can do (see [`Mode::effective`]).
    pub mode: Mode,
}

/// Messages from worker threads. Scan messages carry the scan generation, so a late message
/// from an older, cancelled scan cannot overwrite a newer one.
enum Msg {
    Progress(u64, Progress),
    ScanDone(u64, Result<ScanResult, ScanError>),
    Notify(Level, String),
    /// A delete finished: one result per target. Carries the scan generation the node ids
    /// belong to.
    Deleted(u64, Mode, Vec<(NodeId, io::Result<()>)>),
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
    /// Largest items kept in an HTML report.
    pub max_nodes: usize,
    /// Scans do not enter folders on another file system; passed to every scan and rescan.
    pub one_file_system: bool,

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
    /// Real folder names from the root down to the folder shown before a rescan.
    restore: Vec<OsString>,

    confirm: Option<Confirm>,
    /// True while a delete runs. One delete at a time keeps the tree update simple.
    deleting: bool,

    /// Items the user selected with Space. May hold items inside other selected folders;
    /// [`App::selection_items`] leaves those out.
    selection: HashSet<NodeId>,
    /// Cursor in the selection list while it is open.
    sel_view: Option<usize>,
    /// First displayed row of the selection list. Set by the renderer.
    pub(crate) sel_offset: Cell<usize>,
    /// Selection rows that fit on screen, for PgUp/PgDn. Set by the renderer.
    pub(crate) sel_page: Cell<usize>,
    /// Selection saved by a rescan, as real names from the root; mapped onto the new tree.
    restore_sel: Vec<Vec<OsString>>,

    toasts: Vec<Toast>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    /// Export and delete threads. Quitting waits for them, so a file is never left
    /// half-written or a folder half-deleted.
    exports: Vec<JoinHandle<()>>,

    quit: bool,
    exit_message: Option<String>,
    /// Why the app had to quit. Set only when there is nothing to show.
    exit_error: Option<String>,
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
            max_nodes: DEFAULT_MAX_NODES,
            one_file_system: false,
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
            deleting: false,
            selection: HashSet::new(),
            sel_view: None,
            sel_offset: Cell::new(0),
            sel_page: Cell::new(10),
            restore_sel: Vec::new(),
            toasts: Vec::new(),
            tx,
            rx,
            exports: Vec::new(),
            quit: false,
            exit_message: None,
            exit_error: None,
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

    pub fn confirm(&self) -> Option<&Confirm> {
        self.confirm.as_ref()
    }

    pub fn is_selected(&self, id: NodeId) -> bool {
        self.selection.contains(&id)
    }

    /// Cursor in the selection list, when it is open.
    pub fn selection_view(&self) -> Option<usize> {
        self.sel_view
    }

    /// Selected items, leaving out those inside another selected folder, largest first under
    /// the current metric.
    pub fn selection_items(&self) -> Vec<NodeId> {
        let Some(result) = &self.result else {
            return Vec::new();
        };
        let tree = &result.tree;
        let mut items: Vec<NodeId> = self
            .selection
            .iter()
            .copied()
            .filter(|&id| {
                let mut cur = tree.get(id).parent;
                while let Some(p) = cur {
                    if self.selection.contains(&p) {
                        return false;
                    }
                    cur = tree.get(p).parent;
                }
                true
            })
            .collect();
        items.sort_by_cached_key(|&c| {
            let n = tree.get(c);
            (std::cmp::Reverse(self.metric.value(n)), tree.path(c))
        });
        items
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

    /// The failure that made the app quit, if any.
    pub fn take_exit_error(&mut self) -> Option<String> {
        self.exit_error.take()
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
        // Node ids change with every scan, so the selection is carried over by path.
        let saved = std::mem::take(&mut self.restore_sel);
        self.selection = saved
            .iter()
            .filter_map(|names| result.tree.find_names(names))
            .collect();
        let lost = saved.len() - self.selection.len();
        if lost > 0 {
            self.notify(
                Level::Warning,
                format!("{lost} selected item(s) no longer exist and were unselected."),
            );
        }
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
        if self.sel_view.is_some() {
            self.selection_key(key);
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
            KeyCode::Char(' ') => self.toggle_select(),
            KeyCode::Char('v') => self.open_selection(),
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

    // ---- selection --------------------------------------------------------

    /// Select or unselect the row under the cursor, then move down, so Space held down
    /// selects a run of rows.
    fn toggle_select(&mut self) {
        let Some(Selected::Node(id)) = self.selected() else {
            return;
        };
        if !self.selection.remove(&id) {
            self.selection.insert(id);
        }
        self.move_cursor(1);
    }

    fn open_selection(&mut self) {
        if self.selection.is_empty() {
            self.notify(
                Level::Info,
                "Nothing selected. Space selects the row under the cursor.",
            );
            return;
        }
        self.sel_view = Some(0);
        self.sel_offset.set(0);
    }

    /// Keys while the selection list is open.
    fn selection_key(&mut self, key: KeyEvent) {
        let items = self.selection_items();
        let last = items.len().saturating_sub(1);
        let cursor = self.sel_view.unwrap_or(0).min(last);
        let page = self.sel_page.get().max(1);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        self.sel_view = Some(match key.code {
            KeyCode::Up => cursor.saturating_sub(1),
            KeyCode::Down => (cursor + 1).min(last),
            KeyCode::PageUp => cursor.saturating_sub(page),
            KeyCode::PageDown => (cursor + page).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::Char(' ') => {
                // Unselect the item and anything selected inside it; otherwise those would
                // pop up in its place.
                if let (Some(&id), Some(result)) = (items.get(cursor), &self.result) {
                    let tree = &result.tree;
                    self.selection.retain(|&s| !tree.is_within(s, id));
                }
                if self.selection.is_empty() {
                    self.sel_view = None;
                    return;
                }
                cursor.min(last.saturating_sub(1))
            }
            KeyCode::Char('c') => {
                self.selection.clear();
                self.sel_view = None;
                return;
            }
            KeyCode::Delete => {
                self.sel_view = None;
                self.ask_delete(if shift {
                    Mode::Permanent
                } else {
                    Mode::Recycle
                });
                return;
            }
            KeyCode::Esc | KeyCode::Char('v') => {
                self.sel_view = None;
                return;
            }
            _ => cursor,
        });
    }

    // ---- delete -----------------------------------------------------------

    /// Show the confirm dialog for the selection, or for the row under the cursor when
    /// nothing is selected (the usual file manager rule).
    fn ask_delete(&mut self, mode: Mode) {
        if self.deleting {
            self.notify(Level::Warning, "A delete is still running.");
            return;
        }
        let targets = if self.selection.is_empty() {
            match self.selected() {
                Some(Selected::Node(id)) => vec![id],
                _ => return,
            }
        } else {
            self.selection_items()
        };
        // Refuse the whole batch before the dialog, so nothing is half done.
        let mode = mode.effective();
        let Some(result) = &self.result else { return };
        let refused = targets
            .iter()
            .map(|&id| result.tree.path(id))
            .find_map(|p| delete::check_path(&p, mode).err().map(|e| (p, e)));
        if let Some((path, e)) = refused {
            let mut text = format!("Cannot delete {}:\n{e}.", path.display());
            if targets.len() > 1 {
                text.push_str("\nNothing was deleted. Press v to unselect this item first.");
            }
            self.notify(Level::Error, text);
            return;
        }
        // Such a folder shows 0 bytes, but the delete would go into it and empty the other disk.
        let unscanned = targets.iter().find_map(|&id| {
            let hit = result.tree.find_other_fs(id)?;
            Some((result.tree.path(id), result.tree.path(hit)))
        });
        if let Some((path, mount)) = unscanned {
            let what = if path == mount {
                "it is".to_string()
            } else {
                format!("it holds {}, which is", mount.display())
            };
            self.notify(
                Level::Error,
                format!(
                    "Cannot delete {}:\n{what} on another file system and was not scanned.\n\
                     Start dirzilla without -x to delete it.",
                    path.display()
                ),
            );
            return;
        }
        self.confirm = Some(Confirm { targets, mode });
    }

    /// Delete on a thread: a large folder can take minutes, and the Recycle Bin may show a
    /// Windows dialog.
    fn start_delete(&mut self, confirm: Confirm) {
        let Some(result) = &self.result else { return };
        let jobs: Vec<(NodeId, PathBuf)> = confirm
            .targets
            .iter()
            .map(|&id| (id, result.tree.path(id)))
            .collect();
        let verb = match confirm.mode {
            Mode::Recycle => "Moving to Recycle Bin",
            Mode::Permanent => "Deleting",
        };
        let what = match jobs.as_slice() {
            [(_, path)] => path.display().to_string(),
            _ => format!("{} items", jobs.len()),
        };
        self.notify(Level::Info, format!("{verb}: {what}…"));
        self.deleting = true;
        let (deleter, tx, generation, mode) = (
            Arc::clone(&self.deleter),
            self.tx.clone(),
            self.scan_gen,
            confirm.mode,
        );
        self.exports.push(thread::spawn(move || {
            let results = jobs
                .into_iter()
                .map(|(id, path)| {
                    let res = panic::catch_unwind(AssertUnwindSafe(|| deleter(&path, mode)))
                        .unwrap_or_else(|p| Err(crashed("the delete", p)));
                    (id, res)
                })
                .collect();
            let _ = tx.send(Msg::Deleted(generation, mode, results));
        }));
    }

    /// Apply a finished delete: take the deleted nodes out of the tree, so no rescan is
    /// needed. Failed items stay in the tree and in the selection.
    fn delete_done(&mut self, generation: u64, mode: Mode, results: Vec<(NodeId, io::Result<()>)>) {
        self.deleting = false;
        let Some(result) = &self.result else { return };
        // `rescan` is refused during a delete, so the ids always match. Checked all the same:
        // ids from another tree would take out the wrong nodes.
        let current_tree = generation == self.scan_gen && self.scan.is_none();
        let tree = &result.tree;
        let label = |id: NodeId| {
            if current_tree {
                tree.path(id).display().to_string()
            } else {
                "item".to_string()
            }
        };

        let mut errors = Vec::new();
        let mut done = Vec::new();
        for (id, res) in results {
            match res {
                Ok(()) => done.push(id),
                Err(e) => {
                    let mut text = format!("Cannot delete {}: {e}", label(id));
                    if current_tree && tree.get(id).is_dir && mode == Mode::Permanent {
                        text.push_str("\nPart of the folder may be gone.");
                        if !self.quit {
                            text.push_str(" Press r to rescan.");
                        }
                    }
                    errors.push(text);
                }
            }
        }
        let verb = match mode {
            Mode::Recycle => "Moved to Recycle Bin",
            Mode::Permanent => "Deleted",
        };
        let summary = match done.as_slice() {
            [] => None,
            [id] => Some(format!("{verb}: {}", label(*id))),
            _ => Some(format!("{verb}: {} items", done.len())),
        };
        // A long batch could fail on every item; a toast per failure would fill the screen.
        const SHOWN_ERRORS: usize = 3;
        let more = errors.len().saturating_sub(SHOWN_ERRORS);
        for text in errors.into_iter().take(SHOWN_ERRORS) {
            self.notify(Level::Error, text);
        }
        if more > 0 {
            self.notify(
                Level::Error,
                format!("{more} more item(s) could not be deleted."),
            );
        }
        if let Some(text) = summary {
            self.notify(Level::Info, text);
        }
        if !current_tree || done.is_empty() {
            return;
        }

        let keep = match self.selected() {
            Some(Selected::Node(s)) if !done.contains(&s) => Some(s),
            _ => None,
        };
        let old_cursor = self.cursor;
        // Arc::make_mut copies the tree only if an export thread still holds it.
        let Some(result) = &mut self.result else {
            return;
        };
        let tree = &mut Arc::make_mut(result).tree;
        // Targets never nest, so at most one holds the folder on screen.
        let holder = done.iter().find(|&&id| tree.is_within(self.current, id));
        let new_current = holder.and_then(|&id| tree.get(id).parent);
        self.selection
            .retain(|&s| !done.iter().any(|&id| tree.is_within(s, id)));
        for &id in &done {
            tree.remove(id);
        }
        if let Some(parent) = new_current {
            // The folder on screen is gone; show the folder that held the deleted item.
            self.current = parent;
            self.refresh(None);
        } else if keep.is_some() {
            self.refresh(keep);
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
        let path = self.out_dir.join(format!("dirzilla-{}.svg", stamp()));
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
        let out = self.out_dir.join(format!("dirzilla-{}.html", stamp()));
        self.notify(Level::Info, "Writing HTML report…");
        let (exporter, opener, tx, max_nodes) = (
            Arc::clone(&self.exporter),
            Arc::clone(&self.opener),
            self.tx.clone(),
            self.max_nodes,
        );
        self.exports.push(thread::spawn(move || {
            let write = || exporter(&result, &out, max_nodes);
            let written = panic::catch_unwind(AssertUnwindSafe(write))
                .unwrap_or_else(|p| Err(crashed("the export", p)));
            let path = match written {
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

    /// What quitting has to wait for, as a line to print once the terminal is restored.
    pub fn pending_work(&self) -> Option<&'static str> {
        if self.exports.iter().all(|h| h.is_finished()) {
            None
        } else if self.deleting {
            Some(
                "Waiting for the delete to finish. Stopping it now can leave a folder half deleted.",
            )
        } else {
            Some("Waiting for the HTML report to be written.")
        }
    }

    /// Wait for background work after the last frame, and return the problems it reported.
    /// Nobody would see them otherwise: the screen that shows toasts is gone.
    pub fn finish(&mut self) -> Vec<String> {
        // These were on screen already.
        self.toasts.clear();
        self.wait_exports();
        self.pump();
        self.toasts
            .drain(..)
            .filter(|t| t.level != Level::Info)
            .map(|t| t.text)
            .collect()
    }

    /// Wait for running exports and deletes, so quitting never leaves a half-written report or
    /// a half-deleted folder.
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
        let one_file_system = self.one_file_system;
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
                    one_file_system,
                    ..ScanOptions::default()
                };
                scanner(&root, opts)
            };
            // Without this, a scanner panic would leave the modal up forever.
            let result = panic::catch_unwind(AssertUnwindSafe(run))
                .unwrap_or_else(|p| Err(ScanError::Io(crashed("the scanner", p))));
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
        // The scan could read a folder before the delete reaches it. The new tree would then
        // show items that are gone, and `delete_done` could not match its ids to take them out.
        if self.deleting {
            self.notify(Level::Warning, "A delete is still running.");
            return;
        }
        let Some(result) = &self.result else { return };
        let tree = &result.tree;
        self.restore = tree.os_names(self.current);
        self.restore_sel = self.selection.iter().map(|&id| tree.os_names(id)).collect();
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
                Msg::Deleted(g, mode, results) => self.delete_done(g, mode, results),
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
            Err(e) if self.result.is_none() => {
                self.exit_error = Some(format!("cannot scan {}: {e}", self.root.display()));
                self.quit = true;
            }
            // For example, the disk was unplugged. The old results are still worth reading.
            Err(e) => {
                self.notify(
                    Level::Error,
                    format!("Rescan failed: {e}\nShowing previous results."),
                );
            }
        }
    }
}

/// Walk `names` down from the root; stop at the deepest folder that still exists.
fn find(tree: &Tree, names: &[OsString]) -> NodeId {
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

    /// Press the key the open confirm dialog asks for. It differs by system: off Windows every
    /// delete is permanent, so a plain `y` cancels.
    fn confirm_yes(app: &mut App) {
        match app.confirm().expect("confirm dialog").mode {
            Mode::Recycle => press(app, KeyCode::Char('y')),
            Mode::Permanent => app.handle_key(shift(KeyCode::Char('Y'))),
        }
    }

    fn wait_delete(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.deleting {
            app.pump();
            assert!(Instant::now() < deadline, "delete did not finish");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn shift(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    fn selected_names(app: &App) -> Vec<String> {
        let mut v: Vec<String> = app.selection.iter().map(|&id| name(app, id)).collect();
        v.sort();
        v
    }

    #[test]
    fn space_selects_and_moves_down() {
        let mut app = app_with(sample_tree(), Path::new("."));
        // Root rows by disk size: many, big, top.dat, empty.
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(selected_names(&app), ["big", "many"]);
        assert_eq!(selected_name(&app), "top.dat");
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(selected_names(&app), ["many"]);
        // '..' cannot be selected.
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(selected_names(&app), ["many"]);
    }

    #[test]
    fn selection_items_skip_nested() {
        let mut app = app_with(sample_tree(), Path::new("."));
        press(&mut app, KeyCode::Enter); // into 'many'
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // f0.txt
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter); // back to root
        press(&mut app, KeyCode::Char(' ')); // many
        assert_eq!(app.selection.len(), 2);
        let items: Vec<String> = app
            .selection_items()
            .iter()
            .map(|&id| name(&app, id))
            .collect();
        assert_eq!(items, ["many"]);
    }

    #[test]
    fn delete_acts_on_selection() {
        let mut app = app_with(sample_tree(), Path::new("."));
        let calls = recording_deleter(&mut app, None);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // big
        press(&mut app, KeyCode::Char(' ')); // top.dat
        // The cursor is on 'empty', which is not selected: Del still takes the selection.
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.confirm().unwrap().targets.len(), 2);
        confirm_yes(&mut app);
        wait_delete(&mut app);
        assert_eq!(calls.lock().unwrap().len(), 2);
        let tree = &app.result().unwrap().tree;
        assert_eq!(tree.get(Tree::ROOT).files, 10);
        assert!(app.selection.is_empty());
        assert_eq!(app.row_count(), 2);
        assert_eq!(selected_name(&app), "empty");
        assert!(toast_texts(&app).iter().any(|t| t.contains("2 items")));
    }

    // Windows only: elsewhere there is no Recycle Bin, so nothing is refused.
    #[cfg(windows)]
    #[test]
    fn recycle_refuses_the_whole_selection_for_one_odd_name() {
        let mut res = sample_tree();
        let top = res.tree.find_names(&["top.dat"]).unwrap();
        res.tree.get_mut(top).name = "top.".into();
        // `app_with` sets a deleter that panics, so a delete that starts fails the test.
        let mut app = app_with(res, Path::new("."));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // big
        press(&mut app, KeyCode::Char(' ')); // the odd name
        press(&mut app, KeyCode::Delete);
        assert!(app.confirm().is_none());
        assert_eq!(app.selection.len(), 2);
        let texts = toast_texts(&app);
        assert!(
            texts.iter().any(|t| t.contains("Nothing was deleted")),
            "{texts:?}"
        );
        // A permanent delete can take it.
        app.handle_key(shift(KeyCode::Delete));
        let confirm = app.confirm().expect("confirm dialog");
        assert_eq!((confirm.targets.len(), confirm.mode), (2, Mode::Permanent));
    }

    #[test]
    fn rescan_finds_the_selection_by_real_name() {
        // Two items that look the same on screen; only the second is selected.
        let two = || {
            let mut res = sample_tree();
            for real in ["real-1", "real-2"] {
                let id = res.tree.add_child(
                    Tree::ROOT,
                    Node {
                        name: "odd\u{fffd}".into(),
                        ..Node::default()
                    },
                );
                res.tree.set_raw_name(id, real.into());
            }
            res
        };
        let mut app = app_with(two(), Path::new("."));
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char(' '));
        let real = |app: &App| -> Vec<OsString> {
            let tree = &app.result().unwrap().tree;
            app.selection
                .iter()
                .map(|&id| tree.os_name(id).to_owned())
                .collect()
        };
        let before = real(&app);
        assert_eq!(before.len(), 1);
        app.scanner = scan_fn(move |_, _| Ok(two()));
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert_eq!(real(&app), before);
    }

    #[test]
    fn unscanned_mount_cannot_be_deleted() {
        let mut res = sample_tree();
        let big = res.tree.find_child_dir(Tree::ROOT, "big").unwrap();
        res.tree.add_child(
            big,
            Node {
                name: "mnt".into(),
                is_dir: true,
                other_fs: true,
                ..Node::default()
            },
        );
        // `app_with` sets a deleter that panics, so a delete that starts fails the test.
        let mut app = app_with(res, Path::new("."));
        press(&mut app, KeyCode::Down);
        assert_eq!(selected_name(&app), "big");
        app.handle_key(shift(KeyCode::Delete));
        assert!(app.confirm().is_none());
        let texts = toast_texts(&app);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("it holds") && t.contains("mnt")),
            "{texts:?}"
        );
        // The mount itself, and a folder without one.
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::End);
        assert_eq!(selected_name(&app), "mnt");
        press(&mut app, KeyCode::Delete);
        assert!(app.confirm().is_none());
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Home);
        assert_eq!(selected_name(&app), "many");
        press(&mut app, KeyCode::Delete);
        assert!(app.confirm().is_some());
    }

    #[test]
    fn failed_items_stay_selected() {
        let mut app = app_with(sample_tree(), Path::new("."));
        app.deleter = Arc::new(|p: &Path, _| {
            if p.ends_with("big") {
                Err(io::Error::other("in use"))
            } else {
                Ok(())
            }
        });
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // big
        press(&mut app, KeyCode::Char(' ')); // top.dat
        press(&mut app, KeyCode::Delete);
        confirm_yes(&mut app);
        wait_delete(&mut app);
        assert_eq!(selected_names(&app), ["big"]);
        assert_eq!(app.row_count(), 3);
        let texts = toast_texts(&app);
        assert!(texts.iter().any(|t| t.contains("in use")), "{texts:?}");
    }

    #[test]
    fn deleting_a_folder_unselects_items_inside() {
        let mut app = app_with(sample_tree(), Path::new("."));
        recording_deleter(&mut app, None);
        press(&mut app, KeyCode::Enter); // into 'many'
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // f0.txt
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char(' ')); // many
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.confirm().unwrap().targets.len(), 1);
        confirm_yes(&mut app);
        wait_delete(&mut app);
        assert!(app.selection.is_empty());
    }

    #[test]
    fn selection_view_keys() {
        let mut app = app_with(sample_tree(), Path::new("."));
        let calls = recording_deleter(&mut app, None);
        press(&mut app, KeyCode::Char('v'));
        assert!(app.selection_view().is_none());
        assert!(
            toast_texts(&app)
                .iter()
                .any(|t| t.contains("Nothing selected"))
        );

        for _ in 0..3 {
            press(&mut app, KeyCode::Char(' ')); // many, big, top.dat
        }
        press(&mut app, KeyCode::Char('v'));
        assert_eq!(app.selection_view(), Some(0));
        press(&mut app, KeyCode::End);
        assert_eq!(app.selection_view(), Some(2));
        // Space unselects the item under the cursor (top.dat, the smallest).
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(selected_names(&app), ["big", "many"]);
        assert_eq!(app.selection_view(), Some(1));
        // Keys of the main view do nothing here.
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.metric, Metric::Disk);
        press(&mut app, KeyCode::Esc);
        assert!(app.selection_view().is_none());

        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Delete);
        assert!(app.selection_view().is_none());
        assert_eq!(app.confirm().unwrap().targets.len(), 2);
        press(&mut app, KeyCode::Char('n'));
        assert!(calls.lock().unwrap().is_empty());

        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('c'));
        assert!(app.selection.is_empty());
        assert!(app.selection_view().is_none());
    }

    #[test]
    fn rescan_keeps_selection_by_path() {
        let out = tempfile::tempdir().unwrap();
        let mut app = app_with(deep_tree(true), out.path());
        press(&mut app, KeyCode::Char(' ')); // a
        press(&mut app, KeyCode::Enter); // into a; the cursor lands on b
        press(&mut app, KeyCode::Char(' ')); // a/b
        app.scanner = scan_fn(|_, _| Ok(deep_tree(true)));
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert_eq!(selected_names(&app), ["a", "b"]);

        // 'b' is gone after this scan: it drops out of the selection with a warning.
        app.scanner = scan_fn(|_, _| Ok(deep_tree(false)));
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert_eq!(selected_names(&app), ["a"]);
        assert!(
            toast_texts(&app)
                .iter()
                .any(|t| t.contains("1 selected item(s)"))
        );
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
        confirm_yes(&mut app);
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
        confirm_yes(&mut app);
        press(&mut app, KeyCode::Enter);
        assert_eq!(name(&app, app.current()), "many");
        drop(held);
        wait_delete(&mut app);
        assert_eq!(app.current(), Tree::ROOT);
        assert_eq!(app.row_count(), 3);
    }

    #[test]
    fn rescan_is_refused_while_deleting() {
        // `app_with` sets a scanner that panics; no scan may start before the delete ends.
        let mut app = app_with(sample_tree(), Path::new("."));
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let g = Arc::clone(&gate);
        app.deleter = Arc::new(move |_: &Path, _| {
            drop(g.lock().unwrap());
            Ok(())
        });
        press(&mut app, KeyCode::Delete); // many
        confirm_yes(&mut app);
        press(&mut app, KeyCode::Char('r'));
        assert!(app.scan_view().is_none());
        assert!(
            toast_texts(&app)
                .iter()
                .any(|t| t.contains("still running"))
        );
        drop(held);
        wait_delete(&mut app);
        assert_eq!(app.row_count(), 3);
        assert_eq!(app.result().unwrap().tree.get(Tree::ROOT).files, 3);

        // Rescan works again.
        app.scanner = scan_fn(|_, _| Ok(sample_tree()));
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert_eq!(app.row_count(), 4);
    }

    #[test]
    fn quit_waits_for_delete_and_reports_errors() {
        let mut app = app_with(sample_tree(), Path::new("."));
        assert_eq!(app.pending_work(), None);
        let (open_gate, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        app.deleter = Arc::new(move |_: &Path, _| {
            let _ = gate.lock().unwrap().recv();
            Err(io::Error::other("access denied"))
        });
        app.handle_key(shift(KeyCode::Delete)); // many
        confirm_yes(&mut app);
        app.notify(Level::Error, "already on screen");
        press(&mut app, KeyCode::Char('q'));
        assert!(app.should_quit());
        assert!(app.pending_work().unwrap().contains("delete"));

        open_gate.send(()).unwrap();
        let problems = app.finish();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("access denied"));
        assert!(problems[0].contains("Part of the folder may be gone"));
        // There is no app left to press it in.
        assert!(!problems[0].contains("Press r"));
        assert_eq!(app.pending_work(), None);
    }

    #[test]
    fn quit_after_good_delete_reports_nothing() {
        let mut app = app_with(sample_tree(), Path::new("."));
        recording_deleter(&mut app, None);
        press(&mut app, KeyCode::Delete);
        confirm_yes(&mut app);
        press(&mut app, KeyCode::Char('q'));
        assert!(app.finish().is_empty());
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
        // An error, not a message: the exit code depends on it.
        assert_eq!(app.take_exit_message(), None);
        let msg = app.take_exit_error().unwrap();
        assert!(msg.starts_with("cannot scan "), "{msg}");
        assert!(msg.ends_with(": boom"), "{msg}");
    }

    #[test]
    fn worker_panics_become_errors() {
        let mut app = app_with(sample_tree(), Path::new("."));
        app.scanner = scan_fn(|_, _| panic!("bad scan"));
        app.exporter = export_fn(|_, _, _| panic!("bad export {}", 7));
        app.deleter = Arc::new(|_: &Path, _| panic!("bad delete"));

        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Delete);
        confirm_yes(&mut app);
        app.wait_exports();
        app.pump();

        assert!(!app.should_quit());
        assert_eq!(app.row_count(), 4);
        let texts = toast_texts(&app);
        for want in [
            "the scanner crashed: bad scan",
            "the export crashed: bad export 7",
            "the delete crashed: bad delete",
        ] {
            assert!(texts.iter().any(|t| t.contains(want)), "{want}: {texts:?}");
        }
    }

    #[test]
    fn failed_rescan_keeps_results() {
        let mut app = app_with(sample_tree(), Path::new("."));
        press(&mut app, KeyCode::Char(' ')); // many
        app.scanner = scan_fn(|p, _| Err(ScanError::NotADirectory(p.to_path_buf())));
        press(&mut app, KeyCode::Char('r'));
        wait_scan(&mut app);
        assert!(!app.should_quit());
        assert_eq!(app.take_exit_error(), None);
        assert_eq!(app.row_count(), 4);
        assert_eq!(selected_names(&app), ["many"]);
        let texts = toast_texts(&app);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Rescan failed: not a folder")),
            "{texts:?}"
        );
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
        app.max_nodes = 1234;
        let opened = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let seen = Arc::clone(&opened);
        app.exporter = export_fn(|result, path, max_nodes| {
            assert_eq!(max_nodes, 1234);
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
                    n.starts_with("dirzilla-") && n.ends_with(ext)
                })
                .collect()
        };
        let svgs = files(".svg");
        let htmls = files(".html");
        assert_eq!(svgs.len(), 1);
        assert_eq!(htmls.len(), 1);
        assert_eq!(*opened.lock().unwrap(), htmls);
        let svg = std::fs::read_to_string(&svgs[0]).unwrap();
        assert!(svg.contains("dirzilla") && svg.contains("many/"));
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

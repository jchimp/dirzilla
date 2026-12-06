//! Self-contained HTML report: tree table + treemap, no network needed to view.
//!
//! Compact node encoding shared with `assets/report_template.html`:
//! `[name, disk, apparent, files, dirs, kind, children?]`.

use std::path::{Path, PathBuf};

use crate::scanner::ScanResult;

pub const DEFAULT_MAX_NODES: usize = 50_000;

pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_DIR_ERROR: u8 = 2;
pub const KIND_FOLDED: u8 = 3;

const TEMPLATE: &str = include_str!("../assets/report_template.html");

/// Build the full report as an HTML string. Only the `max_nodes` largest items (by size on
/// disk) are kept; the rest of each folder folds into one `<N smaller items>` entry.
pub fn render_html(result: &ScanResult, max_nodes: usize) -> String {
    let _ = (result, max_nodes, TEMPLATE);
    todo!("agent B: export")
}

/// Write the report to `out` and return the absolute path written.
pub fn export_html(result: &ScanResult, out: &Path, max_nodes: usize) -> std::io::Result<PathBuf> {
    let _ = (result, out, max_nodes);
    todo!("agent B: export")
}

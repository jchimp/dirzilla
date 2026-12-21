//! dirzilla: terminal disk usage browser.

pub mod delete;
pub mod disksize;
pub mod export_html;
pub mod model;
pub mod open;
pub mod paths;
pub mod scanner;
pub mod tui;

#[cfg(test)]
pub mod testutil;

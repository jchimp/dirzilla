//! Command line entry point.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;

use rdirstat::export_html::{DEFAULT_MAX_NODES, export_html};
use rdirstat::model::{Tree, format_count, format_size};
use rdirstat::scanner::{Progress, ScanOptions, default_threads, scan};

/// Browse disk usage by size on disk, apparent size, or file count.
#[derive(Parser)]
#[command(name = "rdirstat", version)]
struct Args {
    /// Folder or drive to scan.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Scan without the TUI and write an HTML report.
    #[arg(long, value_name = "FILE.html")]
    export: Option<PathBuf>,

    /// Largest items kept in the HTML report; the rest fold together.
    #[arg(long, default_value_t = DEFAULT_MAX_NODES, value_parser = parse_max_nodes)]
    max_nodes: usize,

    /// Where the TUI writes SVG/HTML exports (default: current folder).
    #[arg(long)]
    out_dir: Option<PathBuf>,

    /// Folders read at the same time (default: CPU count, at most 8). Use 1 on a spinning disk.
    #[arg(long, value_name = "N", value_parser = parse_threads)]
    threads: Option<usize>,

    /// Stay on one file system: do not scan mounted disks or /proc (Linux and macOS).
    #[arg(short = 'x', long)]
    one_file_system: bool,
}

fn parse_max_nodes(s: &str) -> Result<usize, String> {
    match s.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err("must be a whole number of at least 1".into()),
    }
}

fn parse_threads(s: &str) -> Result<usize, String> {
    match s.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err("must be a whole number of at least 1".into()),
    }
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("rdirstat: {msg}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args = Args::parse();
    if !args.path.is_dir() {
        return fail(format_args!("not a folder: {}", args.path.display()));
    }
    let threads = args.threads.unwrap_or_else(default_threads);
    let root = match std::path::absolute(&args.path) {
        Ok(p) => p,
        Err(e) => return fail(format_args!("{}: {e}", args.path.display())),
    };

    if let Some(out) = args.export {
        // Before the scan: on a full drive it would be a long wait for a mistyped path.
        if let Err(msg) = check_export_path(&out) {
            return fail(msg);
        }
        let opts = ScanOptions {
            threads,
            one_file_system: args.one_file_system,
            ..ScanOptions::default()
        };
        return headless_export(&root, &out, args.max_nodes, opts);
    }

    let out_dir = match args.out_dir {
        Some(d) => match std::path::absolute(&d) {
            Ok(p) if p.is_dir() => p,
            _ => return fail(format_args!("--out-dir is not a folder: {}", d.display())),
        },
        None => match std::env::current_dir() {
            Ok(p) => p,
            Err(e) => return fail(format_args!("cannot read the current folder: {e}")),
        },
    };
    let settings = rdirstat::tui::Settings {
        threads,
        max_nodes: args.max_nodes,
        one_file_system: args.one_file_system,
    };
    match rdirstat::tui::run(root, out_dir, settings) {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(msg)) => {
            eprintln!("{msg}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("rdirstat: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Catch an `--export` path that cannot work: a missing folder, or a folder as the file.
fn check_export_path(out: &Path) -> Result<(), String> {
    let full = std::path::absolute(out).map_err(|e| format!("{}: {e}", out.display()))?;
    if full.is_dir() {
        return Err(format!(
            "--export needs a file, not a folder: {}",
            full.display()
        ));
    }
    match full.parent() {
        Some(dir) if dir.is_dir() => Ok(()),
        _ => Err(format!(
            "the folder for --export does not exist: {}",
            full.display()
        )),
    }
}

fn headless_export(root: &Path, out: &Path, max_nodes: usize, opts: ScanOptions) -> ExitCode {
    let opts = ScanOptions {
        on_progress: Some(Box::new(|p: &Progress| {
            eprint!(
                "\r{} files, {} ...",
                format_count(p.files),
                format_size(p.bytes)
            );
            let _ = std::io::stderr().flush();
        })),
        progress_interval: Duration::from_millis(500),
        ..opts
    };
    let result = match scan(root, opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!();
            eprintln!("rdirstat: cannot scan {}: {e}", root.display());
            return ExitCode::FAILURE;
        }
    };
    eprintln!();
    let written = match export_html(&result, out, max_nodes) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rdirstat: cannot write {}: {e}", out.display());
            return ExitCode::FAILURE;
        }
    };
    let r = result.tree.get(Tree::ROOT);
    println!(
        "{}: {} on disk, {} apparent, {} files, {} folders, {} unreadable, {:.1}s",
        r.name,
        format_size(r.disk_size),
        format_size(r.size),
        format_count(r.files),
        format_count(r.dirs),
        format_count(result.errors),
        result.elapsed.as_secs_f64()
    );
    println!("Wrote {}", written.display());
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_path_is_checked() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(check_export_path(&tmp.path().join("r.html")).is_ok());
        // A plain file name goes to the current folder.
        assert!(check_export_path(Path::new("rdirstat-test-r.html")).is_ok());
        let err = check_export_path(&tmp.path().join("nope").join("r.html")).unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        let err = check_export_path(tmp.path()).unwrap_err();
        assert!(err.contains("not a folder"), "{err}");
    }

    #[test]
    fn threads_option() {
        let args = Args::try_parse_from(["rdirstat", "--threads", "3"]).unwrap();
        assert_eq!(args.threads, Some(3));
        assert_eq!(Args::try_parse_from(["rdirstat"]).unwrap().threads, None);
        for bad in ["0", "-1", "two"] {
            // The `=` form, so clap does not read "-1" as a flag.
            let err = Args::try_parse_from(["rdirstat".to_owned(), format!("--threads={bad}")])
                .err()
                .unwrap_or_else(|| panic!("--threads {bad} was accepted"));
            assert_eq!(err.kind(), clap::error::ErrorKind::ValueValidation, "{bad}");
        }
    }
}

//! Draw the [`App`] state. Pure rendering: reads the state, writes a frame.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Cell, Clear, Padding, Paragraph, Row, Table, TableState,
};

use super::app::{App, BAR_WIDTH, Confirm, Level, bar};
use crate::delete::Mode;
use crate::model::{Metric, format_count, format_size};

// One fixed dark palette, painted over the whole screen: the screen then looks the same on
// light and dark terminals, and the SVG screenshot matches what was on screen.
const BG: Color = Color::Rgb(0x1e, 0x1e, 0x1e);
const FG: Color = Color::Rgb(0xd4, 0xd4, 0xd4);
const MUTED: Color = Color::Rgb(0x8a, 0x8a, 0x8a);
const RAISED: Color = Color::Rgb(0x2d, 0x2d, 0x30);
const STRIPE: Color = Color::Rgb(0x25, 0x25, 0x26);
const CURSOR: Color = Color::Rgb(0x26, 0x4f, 0x78);
const TITLE_BG: Color = Color::Rgb(0x1f, 0x3a, 0x57);
const ACCENT: Color = Color::Rgb(0x4f, 0xc1, 0xff);
const PANEL: Color = Color::Rgb(0x25, 0x25, 0x2b);

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const FOOTER_KEYS: [(&str, &str); 10] = [
    ("↑↓", "Move"),
    ("Enter", "Open"),
    ("Bksp", "Up"),
    ("m", "Metric"),
    ("s", "SVG"),
    ("e", "HTML"),
    ("r", "Rescan"),
    ("Del", "Delete"),
    ("?", "Help"),
    ("q", "Quit"),
];

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    app.screen.set(area);
    frame
        .buffer_mut()
        .set_style(area, Style::new().fg(FG).bg(BG));

    let [title, crumbs, totals, table, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);

    frame.render_widget(
        Paragraph::new("rdirstat")
            .centered()
            .style(Style::new().bg(TITLE_BG).fg(Color::White)),
        title,
    );
    draw_header(frame, app, crumbs, totals);
    draw_table(frame, app, table);
    draw_footer(frame, footer);
    if let Some(view) = app.scan_view() {
        draw_scan_modal(frame, view, area);
    }
    if let Some(confirm) = app.confirm() {
        draw_confirm_modal(frame, app, confirm, area);
    }
    draw_toasts(
        frame,
        app,
        Rect {
            height: footer.y,
            ..area
        },
    );
}

fn draw_header(frame: &mut Frame, app: &App, crumbs: Rect, totals: Rect) {
    let raised = Style::new().bg(RAISED);
    let Some(result) = app.result() else {
        frame.render_widget(Paragraph::new("").style(raised), crumbs);
        return;
    };
    let tree = &result.tree;
    let node = tree.get(app.current());
    let path = tree.path(app.current()).display().to_string();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled(path, Style::new().add_modifier(Modifier::BOLD)),
        ]))
        .style(raised),
        crumbs,
    );

    let muted = Style::new().fg(MUTED);
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(
            app.metric.label(),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "  │  Disk {} · Apparent {} · {} files · {} folders  │  scan {:.1}s · {} unreadable",
            format_size(node.disk_size),
            format_size(node.size),
            format_count(node.files),
            format_count(node.dirs),
            result.elapsed.as_secs_f64(),
            format_count(result.errors),
        )),
    ];
    if let Some(err) = &node.error {
        spans.push(Span::raw("  │  "));
        spans.push(Span::styled(
            format!("this folder: {err}"),
            Style::new().fg(Color::Red),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(muted), totals);
}

/// Keep the cursor inside the `visible` rows starting at the returned offset, moving the
/// previous offset as little as possible (like a list view does).
fn scroll_offset(prev: usize, cursor: usize, visible: usize, count: usize) -> usize {
    let visible = visible.max(1);
    let mut offset = prev.min(count.saturating_sub(visible));
    if cursor < offset {
        offset = cursor;
    } else if cursor >= offset + visible {
        offset = cursor + 1 - visible;
    }
    offset
}

fn right(text: String) -> Cell<'static> {
    Cell::from(Line::from(text).right_aligned())
}

fn draw_table(frame: &mut Frame, app: &App, area: Rect) {
    let Some(result) = app.result() else { return };
    let tree = &result.tree;
    let current = tree.get(app.current());
    let size_metric = if app.metric == Metric::Apparent {
        Metric::Apparent
    } else {
        Metric::Disk
    };
    let size_header = size_metric.label();

    // Only the rows on screen are built, so a folder with a million files costs the same per
    // frame as one with ten. That needs widths that do not depend on every row: a child never
    // has more files or folders than its parent, and a formatted size is at most 9 wide.
    let files_w = format_count(current.files).len().max("Files".len());
    let dirs_w = format_count(current.dirs).len().max("Folders".len());
    let size_w = size_header.len().max("1023.9 KB".len());
    let widths = [
        Constraint::Fill(1),
        Constraint::Length(6),
        Constraint::Length(BAR_WIDTH as u16),
        Constraint::Length(size_w as u16),
        Constraint::Length(files_w as u16),
        Constraint::Length(dirs_w as u16),
    ];

    let count = app.row_count();
    let visible = usize::from(area.height.saturating_sub(1));
    app.page.set(visible.max(1));
    let offset = scroll_offset(app.offset.get(), app.cursor(), visible, count);
    app.offset.set(offset);

    let up = usize::from(app.has_up_row());
    let total = app.metric.value(current).max(1) as f64;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let rows = (offset..count.min(offset + visible)).map(|i| {
        let row = if i < up {
            Row::new([Cell::from(Span::styled("..", bold))])
        } else {
            let child = tree.get(app.rows()[i - up]);
            let frac = app.metric.value(child) as f64 / total;
            let (name, dirs) = if child.is_dir {
                let (suffix, style) = match child.error {
                    Some(_) => ("/ !", bold.fg(Color::Red)),
                    None => ("/", bold),
                };
                (
                    Cell::from(Span::styled(format!("{}{suffix}", child.name), style)),
                    right(format_count(child.dirs)),
                )
            } else {
                (Cell::from(child.name.to_string()), Cell::from(""))
            };
            Row::new([
                name,
                right(format!("{:.1}", frac * 100.0)),
                Cell::from(Span::styled(
                    bar(frac, BAR_WIDTH),
                    Style::new().fg(Color::Cyan),
                )),
                right(format_size(size_metric.value(child))),
                right(format_count(child.files)),
                dirs,
            ])
        };
        if i % 2 == 1 {
            row.style(Style::new().bg(STRIPE))
        } else {
            row
        }
    });

    let header = Row::new([
        Cell::from("Name"),
        right("%".into()),
        Cell::from(""),
        right(size_header.into()),
        right("Files".into()),
        right("Folders".into()),
    ])
    .style(bold.fg(ACCENT));
    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::new().bg(CURSOR));
    let mut state = TableState::default();
    if count > 0 {
        state.select(Some(app.cursor() - offset));
    }
    frame.render_stateful_widget(table, area, &mut state);
}

fn draw_footer(frame: &mut Frame, area: Rect) {
    let key = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    for (k, label) in FOOTER_KEYS {
        spans.push(Span::styled(format!(" {k}"), key));
        spans.push(Span::raw(format!(" {label} ")));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::new().bg(RAISED)),
        area,
    );
}

/// `s` cut to `width` characters, with "…" marking the cut.
fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Rectangle `width` x `height` centred in `area`, clipped to it.
fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let (width, height) = (width.min(area.width), height.min(area.height));
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

fn draw_confirm_modal(frame: &mut Frame, app: &App, confirm: Confirm, area: Rect) {
    let Some(result) = app.result() else { return };
    let tree = &result.tree;
    let node = tree.get(confirm.id);
    let width = (area.width * 4 / 5).min(100).max(area.width.min(30));
    let rect = centered(area, width, 10);
    let (title, color, key, action) = match confirm.mode {
        Mode::Recycle => (" Move to Recycle Bin? ", ACCENT, "y", "move to Recycle Bin"),
        Mode::Permanent => (" Delete permanently? ", Color::Red, "Shift+Y", "delete"),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Span::styled(
            title,
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        ))
        .padding(Padding::new(2, 2, 1, 1))
        .style(Style::new().bg(PANEL).fg(FG));
    let inner = usize::from(block.inner(rect).width);

    let muted = Style::new().fg(MUTED);
    let name = if node.is_dir {
        format!("{}/", node.name)
    } else {
        node.name.to_string()
    };
    let mut stats = format!(
        "{} on disk · {} apparent",
        format_size(node.disk_size),
        format_size(node.size)
    );
    if node.is_dir {
        stats.push_str(&format!(
            " · {} files · {} folders",
            format_count(node.files),
            format_count(node.dirs)
        ));
    }
    let warning = match confirm.mode {
        Mode::Recycle => Line::styled("You can restore it from the Recycle Bin.", muted),
        Mode::Permanent => Line::styled(
            "This cannot be undone.",
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
    };
    let key_style = Style::new().fg(color).add_modifier(Modifier::BOLD);
    let text = Text::from(vec![
        Line::styled(
            truncate(&name, inner),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            truncate(&tree.path(confirm.id).display().to_string(), inner),
            muted,
        ),
        Line::from(stats),
        warning,
        Line::from(vec![
            Span::styled(key, key_style),
            Span::raw(format!(" {action}    ")),
            Span::styled("any other key", key_style),
            Span::raw(" cancel"),
        ]),
    ]);
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(text).block(block), rect);
}

fn draw_scan_modal(frame: &mut Frame, view: &super::app::ScanView, area: Rect) {
    let width = (area.width * 4 / 5).min(100).max(area.width.min(30));
    let height = 9.min(area.height);
    let rect = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .padding(Padding::new(2, 2, 1, 1))
        .style(Style::new().bg(PANEL).fg(FG));
    let inner = usize::from(block.inner(rect).width);

    let frame_no = (view.started.elapsed().as_millis() / 100) as usize % SPINNER.len();
    let activity = if view.cancelling {
        "cancelling…"
    } else {
        "reading folders…"
    };
    let (stats, current) = match &view.progress {
        Some(p) => (
            format!(
                "{} files · {} folders · {} · {} unreadable",
                format_count(p.files),
                format_count(p.dirs),
                format_size(p.bytes),
                format_count(p.errors),
            ),
            p.current.as_str(),
        ),
        None => ("0 files · 0 folders · 0 B · 0 unreadable".to_string(), ""),
    };
    let muted = Style::new().fg(MUTED);
    let text = Text::from(vec![
        Line::from(vec![
            Span::raw("Scanning "),
            Span::styled(
                view.root.as_str(),
                Style::new().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(SPINNER[frame_no].to_string(), Style::new().fg(ACCENT)),
            Span::styled(format!(" {activity}"), muted),
        ]),
        Line::from(stats),
        Line::styled(truncate(current, inner), muted),
        Line::styled("Esc to cancel", muted.add_modifier(Modifier::DIM)),
    ]);
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(text).block(block), rect);
}

/// Stack the toasts upward from the bottom-right corner of `area`, newest at the bottom.
fn draw_toasts(frame: &mut Frame, app: &App, area: Rect) {
    let mut bottom = area.bottom();
    for toast in app.toasts().iter().rev() {
        let color = match toast.level {
            Level::Info => ACCENT,
            Level::Warning => Color::Yellow,
            Level::Error => Color::Red,
        };
        let lines: Vec<Line> = toast.text.lines().map(Line::from).collect();
        let text_w = lines.iter().map(Line::width).max().unwrap_or(0);
        let title_w = toast.title.as_ref().map_or(0, |t| t.chars().count() + 2);
        // Border plus one space of padding on each side.
        let width = (text_w.max(title_w) as u16 + 4).min(area.width);
        let height = lines.len() as u16 + 2;
        if width < 5 || bottom < area.y + height {
            break;
        }
        let rect = Rect {
            x: area.right() - width,
            y: bottom - height,
            width,
            height,
        };
        bottom -= height;
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(color))
            .padding(Padding::horizontal(1))
            .style(Style::new().bg(PANEL).fg(FG));
        if let Some(title) = &toast.title {
            block = block.title(Span::styled(
                format!(" {title} "),
                Style::new().fg(color).add_modifier(Modifier::BOLD),
            ));
        }
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(lines).block(block), rect);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    use super::*;
    use crate::scanner::Progress;
    use crate::testutil::sample_tree;
    use crate::tui::app::ScanView;

    fn app() -> App {
        let mut app = App::new(PathBuf::from("/data/root"), std::env::temp_dir());
        app.set_result(sample_tree());
        app
    }

    fn render(app: &App, w: u16, h: u16) -> Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        term.backend().buffer().clone()
    }

    fn lines(buf: &Buffer) -> Vec<String> {
        let w = usize::from(buf.area.width);
        buf.content
            .chunks(w)
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::from(code));
    }

    #[test]
    fn layout_at_root() {
        let app = app();
        let text = lines(&render(&app, 110, 16));
        assert!(text[0].trim() == "rdirstat");
        assert!(text[1].contains("root"));
        assert!(text[2].contains("Size on disk  │  Disk 52.0 KB · Apparent 3.6 KB · 13 files"));
        assert!(text[2].contains("scan 1.0s · 0 unreadable"));
        assert!(text[3].contains("Name") && text[3].contains("Size on disk"));
        assert!(text[4].trim_start().starts_with("many/"));
        assert!(text[4].contains("76.9"), "{}", text[4]);
        assert!(!text.iter().any(|l| l.trim_start().starts_with("..")));
        assert!(text[15].contains("Quit"));
    }

    #[test]
    fn metric_label_and_bars() {
        let mut app = app();
        press(&mut app, KeyCode::Char('m'));
        let text = lines(&render(&app, 110, 16));
        assert!(text[2].trim_start().starts_with("Apparent size  │"));
        assert!(text[3].contains("Apparent size"));
        // big/ holds 3100 of 3700 bytes: 16 full cells plus a partial one.
        let big = text.iter().find(|l| l.contains("big/")).unwrap();
        assert!(big.contains(&"█".repeat(16)), "{big}");
        assert!(big.contains("83.8"), "{big}");

        press(&mut app, KeyCode::Char('m'));
        let text = lines(&render(&app, 110, 16));
        assert!(text[2].trim_start().starts_with("File count  │"));
        // Count mode still shows a byte size column.
        assert!(text[3].contains("Size on disk"));
    }

    #[test]
    fn dotdot_row_inside_folder() {
        let mut app = app();
        press(&mut app, KeyCode::Enter); // 'many'
        let buf = render(&app, 110, 20);
        let text = lines(&buf);
        assert!(text[1].contains("many"));
        assert!(text[4].trim_start().starts_with(".."));
        assert!(text[5].trim_start().starts_with("f0.txt"));
        // Cursor row is on f0.txt, below '..'.
        assert_eq!(buf[(0, 5)].bg, CURSOR);
        assert_ne!(buf[(0, 4)].bg, CURSOR);
    }

    #[test]
    fn cursor_scrolls_into_view() {
        let mut app = app();
        press(&mut app, KeyCode::Enter); // 'many': '..' + 10 files
        // 7 lines: 4 fixed lines, the table header, 2 rows.
        render(&app, 110, 7);
        press(&mut app, KeyCode::End);
        let text = lines(&render(&app, 110, 7));
        assert!(text[4].trim_start().starts_with("f8.txt"), "{text:?}");
        assert!(text[5].trim_start().starts_with("f9.txt"), "{text:?}");
        // PgUp moves by the visible row count (2).
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.cursor(), 8);
    }

    #[test]
    fn scan_modal() {
        let mut app = App::new(PathBuf::from("/data/root"), std::env::temp_dir());
        app.scan = Some(ScanView {
            root: "/data/root".into(),
            progress: Some(Progress {
                files: 1234,
                dirs: 5,
                bytes: 2048,
                errors: 0,
                current: format!("/data/root/{}", "x".repeat(200)),
            }),
            started: Instant::now(),
            cancelling: false,
        });
        let text = lines(&render(&app, 120, 20)).join("\n");
        assert!(text.contains("Scanning /data/root"));
        assert!(text.contains("1,234 files · 5 folders · 2.0 KB · 0 unreadable"));
        assert!(text.contains("x…"));
        assert!(text.contains("Esc to cancel"));
        assert!(text.contains('╭'));
    }

    #[test]
    fn toasts_and_help() {
        let mut app = app();
        press(&mut app, KeyCode::Char('?'));
        app.notify(Level::Error, "Export failed: nope");
        let text = lines(&render(&app, 110, 30)).join("\n");
        assert!(text.contains("Keys"));
        assert!(text.contains("open folder"));
        assert!(text.contains("Export failed: nope"));
    }

    #[test]
    fn confirm_modal() {
        let mut app = app();
        press(&mut app, KeyCode::Delete); // 'many'
        let text = lines(&render(&app, 110, 30)).join("\n");
        assert!(text.contains("many/"));
        assert!(text.contains("40.0 KB on disk · 100 B apparent · 10 files · 0 folders"));
        assert!(text.contains("any other key cancel"));
        if cfg!(windows) {
            assert!(text.contains("Move to Recycle Bin?"));
        } else {
            assert!(text.contains("Delete permanently?") && text.contains("Shift+Y"));
        }
        press(&mut app, KeyCode::Esc);
        app.handle_key(KeyEvent::new(
            KeyCode::Delete,
            ratatui::crossterm::event::KeyModifiers::SHIFT,
        ));
        let text = lines(&render(&app, 110, 30)).join("\n");
        assert!(text.contains("Delete permanently?") && text.contains("cannot be undone"));
    }

    #[test]
    fn scroll_offset_rules() {
        assert_eq!(scroll_offset(0, 0, 5, 20), 0);
        assert_eq!(scroll_offset(0, 7, 5, 20), 3);
        assert_eq!(scroll_offset(10, 4, 5, 20), 4);
        // Shrinking list pulls the offset back.
        assert_eq!(scroll_offset(10, 2, 5, 3), 0);
    }

    #[test]
    fn truncates_with_ellipsis() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 4), "abc…");
    }
}

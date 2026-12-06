//! Turn a rendered ratatui [`Buffer`] into a standalone SVG screenshot.
//!
//! Every cell sits on a fixed grid, and each text run carries `textLength`, so the columns line
//! up even when the viewer falls back to a font with a different advance width.

use std::fmt::Write;

use ratatui::buffer::{Buffer, Cell, CellDiffOption};
use ratatui::style::{Color, Modifier};

/// Cell size in SVG pixels; 0.6 em is the usual monospace advance at 15 px.
pub const CELL_W: u32 = 9;
pub const CELL_H: u32 = 18;
const FONT_SIZE: u32 = 15;
/// Baseline offset inside a cell.
const BASELINE: u32 = 14;

/// Colours for `Color::Reset`, i.e. "whatever the terminal uses".
pub const DEFAULT_FG: &str = "#d4d4d4";
pub const DEFAULT_BG: &str = "#1e1e1e";

/// Windows Terminal "Campbell" scheme, so named colours look like they did on screen for most
/// Windows users. Order matches ANSI 0-15.
const ANSI: [&str; 16] = [
    "#0c0c0c", "#c50f1f", "#13a10e", "#c19c00", "#0037da", "#881798", "#3a96dd", "#cccccc",
    "#767676", "#e74856", "#16c60c", "#f9f1a5", "#3b78ff", "#b4009e", "#61d6d6", "#f2f2f2",
];

/// Hex colour for `color`, or `None` for `Color::Reset`.
pub fn color_hex(color: Color) -> Option<String> {
    let ansi = |i: usize| Some(ANSI[i].to_string());
    match color {
        Color::Reset => None,
        Color::Black => ansi(0),
        Color::Red => ansi(1),
        Color::Green => ansi(2),
        Color::Yellow => ansi(3),
        Color::Blue => ansi(4),
        Color::Magenta => ansi(5),
        Color::Cyan => ansi(6),
        Color::Gray => ansi(7),
        Color::DarkGray => ansi(8),
        Color::LightRed => ansi(9),
        Color::LightGreen => ansi(10),
        Color::LightYellow => ansi(11),
        Color::LightBlue => ansi(12),
        Color::LightMagenta => ansi(13),
        Color::LightCyan => ansi(14),
        Color::White => ansi(15),
        Color::Indexed(i) => Some(indexed_hex(i)),
        Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

/// xterm 256-colour palette: 16 ANSI, a 6x6x6 cube, then a 24-step gray ramp.
fn indexed_hex(i: u8) -> String {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match i {
        0..=15 => ANSI[i as usize].to_string(),
        16..=231 => {
            let n = i - 16;
            let (r, g, b) = (n / 36, (n / 6) % 6, n % 6);
            format!(
                "#{:02x}{:02x}{:02x}",
                LEVELS[r as usize], LEVELS[g as usize], LEVELS[b as usize]
            )
        }
        _ => {
            let v = 8 + 10 * (i - 232);
            format!("#{v:02x}{v:02x}{v:02x}")
        }
    }
}

/// Escape text for XML. Control characters are not allowed in XML 1.0 at all, and a file name
/// can contain them, so they become U+FFFD instead of breaking the whole file.
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' => out.push(' '),
            c if (c as u32) < 0x20 || c == '\u{7f}' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// Final (fg, bg) hex colours of a cell, with reverse video applied.
fn cell_colors(cell: &Cell) -> (String, String) {
    let fg = color_hex(cell.fg).unwrap_or_else(|| DEFAULT_FG.into());
    let bg = color_hex(cell.bg).unwrap_or_else(|| DEFAULT_BG.into());
    if cell.modifier.contains(Modifier::REVERSED) {
        (bg, fg)
    } else {
        (fg, bg)
    }
}

/// Everything that decides how a text run looks; adjacent cells with equal keys share a run.
#[derive(PartialEq)]
struct TextStyle {
    fill: String,
    modifier: Modifier,
}

impl TextStyle {
    fn of(cell: &Cell) -> TextStyle {
        // REVERSED is already folded into the colours, and the rest do not change the text.
        let keep = Modifier::BOLD
            | Modifier::DIM
            | Modifier::ITALIC
            | Modifier::UNDERLINED
            | Modifier::CROSSED_OUT;
        TextStyle {
            fill: cell_colors(cell).0,
            modifier: cell.modifier & keep,
        }
    }

    fn attrs(&self) -> String {
        let mut a = format!(r#" fill="{}""#, self.fill);
        let m = self.modifier;
        if m.contains(Modifier::BOLD) {
            a.push_str(r#" font-weight="bold""#);
        }
        if m.contains(Modifier::ITALIC) {
            a.push_str(r#" font-style="italic""#);
        }
        if m.contains(Modifier::DIM) {
            a.push_str(r#" opacity="0.6""#);
        }
        match (
            m.contains(Modifier::UNDERLINED),
            m.contains(Modifier::CROSSED_OUT),
        ) {
            (true, true) => a.push_str(r#" text-decoration="underline line-through""#),
            (true, false) => a.push_str(r#" text-decoration="underline""#),
            (false, true) => a.push_str(r#" text-decoration="line-through""#),
            (false, false) => {}
        }
        a
    }

    /// Spaces still matter when they draw a line through or under themselves.
    fn shows_blank(&self) -> bool {
        self.modifier
            .intersects(Modifier::UNDERLINED | Modifier::CROSSED_OUT)
    }
}

/// Render `buf` as an SVG document.
pub fn buffer_to_svg(buf: &Buffer) -> String {
    let w = u32::from(buf.area.width);
    let h = u32::from(buf.area.height);
    let (px_w, px_h) = (w * CELL_W, h * CELL_H);
    let mut svg = String::new();
    let _ = write!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{px_w}" height="{px_h}" viewBox="0 0 {px_w} {px_h}">"#
    );
    let _ = write!(
        svg,
        "\n<style>text{{font-family:\"Cascadia Mono\",Consolas,\"DejaVu Sans Mono\",Menlo,monospace;font-size:{FONT_SIZE}px}}</style>\n"
    );
    let _ = writeln!(
        svg,
        r#"<rect width="{px_w}" height="{px_h}" fill="{DEFAULT_BG}"/>"#
    );

    let row = |y: u32| -> &[Cell] {
        let start = (y * w) as usize;
        &buf.content[start..start + w as usize]
    };

    // Backgrounds first, so text always draws on top. Runs of the same colour merge into one
    // rect, which keeps the file small (most rows are one or two colours).
    for y in 0..h {
        let cells = row(y);
        let mut x = 0;
        while x < cells.len() {
            let bg = cell_colors(&cells[x]).1;
            let start = x;
            while x < cells.len() && cell_colors(&cells[x]).1 == bg {
                x += 1;
            }
            if bg != DEFAULT_BG {
                let _ = writeln!(
                    svg,
                    r#"<rect x="{}" y="{}" width="{}" height="{CELL_H}" fill="{bg}"/>"#,
                    start as u32 * CELL_W,
                    y * CELL_H,
                    (x - start) as u32 * CELL_W,
                );
            }
        }
    }

    // Browsers ignore xml:space and collapse runs of spaces; textLength then stretches the
    // remaining glyphs over the whole run. So text is written one word at a time, each pinned
    // to its own grid column, with no spaces left to collapse. white-space:pre is a fallback.
    svg.push_str("<g style=\"white-space:pre\">\n");
    for y in 0..h {
        let cells = row(y);
        let mut x = 0;
        while x < cells.len() {
            let style = TextStyle::of(&cells[x]);
            let run_end = cells[x..]
                .iter()
                .position(|c| TextStyle::of(c) != style)
                .map_or(cells.len(), |n| x + n);
            if style.shows_blank() {
                // The underline or strike must cover the spaces too, so keep the run whole,
                // with no-break spaces that a browser cannot collapse.
                let text = run_text(&cells[x..run_end]).replace(' ', "\u{a0}");
                push_text(&mut svg, x, run_end, y, &style, &text);
                x = run_end;
                continue;
            }
            while x < run_end {
                if cells[x].symbol() == " " {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < run_end && cells[x].symbol() != " " {
                    x += 1;
                }
                push_text(&mut svg, start, x, y, &style, &run_text(&cells[start..x]));
            }
        }
    }
    svg.push_str("</g>\n</svg>\n");
    svg
}

/// Text of a run of cells. Cells hidden behind a wide character still take up grid space.
fn run_text(cells: &[Cell]) -> String {
    cells
        .iter()
        .filter(|c| c.diff_option != CellDiffOption::Skip)
        .map(Cell::symbol)
        .collect()
}

/// One `<text>` covering cells `start..end` of row `y`. `textLength` pins it to the grid even
/// when a glyph comes from a fallback font with a different width.
fn push_text(svg: &mut String, start: usize, end: usize, y: u32, style: &TextStyle, text: &str) {
    let _ = writeln!(
        svg,
        r#"<text x="{}" y="{}" textLength="{}" lengthAdjust="spacingAndGlyphs"{}>{}</text>"#,
        start as u32 * CELL_W,
        y * CELL_H + BASELINE,
        (end - start) as u32 * CELL_W,
        style.attrs(),
        escape_xml(text),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    #[test]
    fn escapes_markup() {
        assert_eq!(escape_xml("a<b>&\"c'"), "a&lt;b&gt;&amp;&quot;c&apos;");
        assert_eq!(escape_xml("x\u{1}y"), "x\u{fffd}y");
    }

    #[test]
    fn maps_colors() {
        assert_eq!(color_hex(Color::Reset), None);
        assert_eq!(color_hex(Color::Rgb(1, 2, 255)).unwrap(), "#0102ff");
        assert_eq!(color_hex(Color::Red).unwrap(), "#c50f1f");
        assert_eq!(color_hex(Color::Indexed(1)).unwrap(), "#c50f1f");
        assert_eq!(color_hex(Color::Indexed(16)).unwrap(), "#000000");
        assert_eq!(color_hex(Color::Indexed(196)).unwrap(), "#ff0000");
        assert_eq!(color_hex(Color::Indexed(231)).unwrap(), "#ffffff");
        assert_eq!(color_hex(Color::Indexed(232)).unwrap(), "#080808");
        assert_eq!(color_hex(Color::Indexed(255)).unwrap(), "#eeeeee");
    }

    #[test]
    fn size_and_content() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        buf.set_string(0, 0, "<a&b>", Style::new().fg(Color::Cyan).bold());
        buf.set_string(0, 1, "  ", Style::new().bg(Color::Rgb(9, 9, 9)));
        let svg = buffer_to_svg(&buf);
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains(r#"width="90" height="54""#));
        assert!(svg.contains("&lt;a&amp;b&gt;"));
        assert!(svg.contains(r##"fill="#3a96dd" font-weight="bold""##));
        assert!(svg.contains(r##"y="18" width="18" height="18" fill="#090909""##));
        // Blank default cells produce no text elements.
        assert_eq!(svg.matches("<text").count(), 1);
    }

    #[test]
    fn words_are_pinned_to_their_columns() {
        // Browsers collapse runs of spaces, which smeared whole rows; no text element may
        // contain a space, and each word must start at its own column.
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        buf.set_string(0, 0, "ab    cd · █▍", Style::new().fg(Color::Cyan));
        let svg = buffer_to_svg(&buf);
        for (text, x) in [("ab", 0), ("cd", 54), ("·", 81), ("█▍", 99)] {
            assert!(
                svg.contains(&format!(
                    r#"x="{x}" y="14" textLength="{}""#,
                    text.chars().count() * 9
                )),
                "{text} at {x}"
            );
            assert!(svg.contains(&format!(">{text}</text>")));
        }
        assert_eq!(svg.matches("<text").count(), 4);
    }

    #[test]
    fn underline_keeps_spaces_as_no_break() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 5, 1));
        buf.set_string(0, 0, "a  b", Style::new().underlined());
        let svg = buffer_to_svg(&buf);
        assert!(svg.contains(">a\u{a0}\u{a0}b</text>"));
    }

    #[test]
    fn reversed_swaps_colors() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 1));
        buf.set_string(0, 0, "x", Style::new().reversed());
        let svg = buffer_to_svg(&buf);
        assert!(svg.contains(&format!(r#"width="9" height="18" fill="{DEFAULT_FG}""#)));
        assert!(svg.contains(&format!(r#"fill="{DEFAULT_BG}">x<"#)));
    }
}
